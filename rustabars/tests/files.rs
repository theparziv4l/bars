mod common;

use common::{db, seed_host, seed_project, tmp};
use rusqlite::{Connection, params};
use rustabars::db::Paths;
use rustabars::files::{self, Fetch};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

// Serializes tests that exec a freshly written stub (avoids ETXTBSY from concurrent forks).
static STUB_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------- guards

#[test]
fn rejects_dotdot_nul_backslash() {
    for bad in ["a/../b", "..", "a\\..\\b", "/abs/../../..", "a\0b", "docs\\..\\..\\.."] {
        assert!(files::path_parts(bad, "remote path").is_err(), "{bad:?} must be rejected");
    }
    assert_eq!(files::path_parts("/a//./b\\c/", "x").unwrap(), ["a", "b", "c"]);
    assert!(files::path_parts("", "x").unwrap().is_empty());
    assert!(files::path_parts("./.", "x").unwrap().is_empty());
    let err = files::path_parts("..", "share name").unwrap_err().to_string();
    assert!(err.contains("Invalid share name"), "{err}");
}

#[test]
fn smb_arg_rejects_quote_semicolon_newline() {
    for bad in ["a\"b", "a;b", "a\nb", "a\rb", "a\0b", "a\"; !id"] {
        assert!(files::smb_arg(bad).is_err(), "{bad:?} must be rejected");
    }
    assert_eq!(files::smb_arg("a b").unwrap(), "\"a b\"");
    // Shell metacharacters are harmless (no shell is involved) and stay literal.
    assert_eq!(files::smb_arg("$(touch PWNED)`x`").unwrap(), "\"$(touch PWNED)`x`\"");
}

#[test]
fn smb_command_argv_keeps_metachars_literal() {
    let argv = files::smb_command(
        Path::new("/t/auth"),
        "10.0.0.1",
        "$(touch PWNED)",
        "`touch PWNED`\\x y\\a.txt",
        Path::new("/p/files/10.0.0.1/s/a.txt"),
    )
    .unwrap();
    assert_eq!(
        argv,
        [
            "smbclient",
            "//10.0.0.1/$(touch PWNED)",
            "-A",
            "/t/auth",
            "-c",
            "get \"`touch PWNED`\\x y\\a.txt\" \"/p/files/10.0.0.1/s/a.txt\"",
        ]
    );
    // A bad name is refused while building the command.
    assert!(files::smb_command(Path::new("/t/a"), "h", "s", "a\";x", Path::new("/l")).is_err());
    assert!(files::smb_command(Path::new("/t/a"), "h", "s", "a", Path::new("/l\n")).is_err());
}

// ---------------------------------------------------------------- fetch

struct Env {
    c: Connection,
    paths: Paths,
    project_dir: PathBuf,
    host_id: i64,
    root: PathBuf,
}

fn env() -> Env {
    let root = tmp("files");
    let paths = Paths::under(&root);
    let c = db();
    let pid = seed_project(&c, "Proj");
    let project_dir = root.join("proj");
    c.execute(
        "UPDATE projects SET extra_data = json_object('project_path', ?1) WHERE id = ?2",
        params![project_dir.to_string_lossy(), pid],
    )
    .unwrap();
    let host_id = seed_host(&c, pid, "10.0.0.1");
    Env { c, paths, project_dir, host_id, root }
}

fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn fetch<'a>(e: &Env, share: &'a str, dir: &'a str, name: &'a str) -> Fetch<'a> {
    Fetch { host_id: e.host_id, share, dir, name, user: "alice", password: "s3cr3t", domain: Some("CORP"), timeout: Duration::from_secs(30) }
}

/// Stub smbclient that records argv, the authfile content and its mode, then succeeds.
fn recording_stub(e: &Env) -> (PathBuf, PathBuf) {
    let log = e.root.join("log");
    std::fs::create_dir_all(&log).unwrap();
    let l = log.display();
    let body = format!(
        "printf '%s\\n' \"$@\" > {l}/argv\ncp \"$3\" {l}/auth\nstat -c %a \"$3\" > {l}/mode\nprintf '%s' \"$3\" > {l}/authpath"
    );
    (stub(&e.root, "smbclient-ok", &body), log)
}

fn leftover_authfiles(paths: &Paths) -> Vec<PathBuf> {
    match std::fs::read_dir(paths.tmp_dir()) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
        Err(_) => vec![],
    }
}

#[test]
fn authfile_mode_0600_and_removed() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    let out = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "SHARE", "docs", "a.txt")).unwrap();
    assert_eq!(out, e.project_dir.join("files/10.0.0.1/SHARE/docs/a.txt"));

    let read = |n: &str| std::fs::read_to_string(log.join(n)).unwrap();
    assert_eq!(read("mode").trim(), "600");
    assert_eq!(read("auth"), "username = alice\npassword = s3cr3t\ndomain = CORP\n");
    let argv = read("argv");
    assert!(!argv.contains("s3cr3t"), "password must not reach argv: {argv}");
    let lines: Vec<&str> = argv.lines().collect();
    assert_eq!(lines[0], "//10.0.0.1/SHARE");
    assert_eq!(lines[1], "-A");
    assert_eq!(lines[3], "-c");
    assert_eq!(lines[4], format!("get \"docs\\a.txt\" \"{}\"", out.display()));
    // Authfile is gone after the run, the local dir exists.
    assert!(!Path::new(&read("authpath")).exists());
    assert!(leftover_authfiles(&e.paths).is_empty());
    assert!(out.parent().unwrap().is_dir());
}

#[test]
fn authfile_removed_and_stderr_reported_on_failure() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let prog = stub(&e.root, "smbclient-fail", "echo NT_STATUS_ACCESS_DENIED >&2\nexit 1");
    let err = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "S", "", "a.txt")).unwrap_err().to_string();
    assert!(err.contains("Download failed"), "{err}");
    assert!(err.contains("NT_STATUS_ACCESS_DENIED"), "{err}");
    assert!(!err.contains("s3cr3t"));
    assert!(leftover_authfiles(&e.paths).is_empty());
}

#[test]
fn no_domain_omits_domain_line() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    let mut f = fetch(&e, "S", "d", "a.txt");
    f.domain = None;
    files::fetch_with(&prog, &e.c, &e.paths, &f).unwrap();
    assert_eq!(std::fs::read_to_string(log.join("auth")).unwrap(), "username = alice\npassword = s3cr3t\n");
}

#[test]
fn fetch_rejects_bad_input_and_spawns_nothing() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    let cases = [
        ("S", "../../../../etc", "passwd"),
        ("S", "docs", "../../x"),
        ("..", "docs", "x"),
        ("S", "/abs/../../..", "x"),
        ("S", "docs\\..\\..\\..", "x"),
        ("S", "docs", "a/b.txt"),
        ("S/x", "docs", "a.txt"),
        ("S", "docs", ""),
        ("S", "docs", "."),
        ("S", "docs", "a\0b"),
        ("S", "docs", "a\"; !id.txt"),
        ("S", "docs", "a;b.txt"),
        ("S", "docs", "a\nb.txt"),
        ("S", "do\"cs", "a.txt"),
    ];
    for (share, dir, name) in cases {
        let r = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, share, dir, name));
        assert!(r.is_err(), "({share:?}, {dir:?}, {name:?}) must be refused");
    }
    // Hostile credentials never reach the authfile.
    for (u, p, d) in [("a\nb", "p", None), ("a", "p\nusername = root", None), ("a", "p", Some("D\rX")), ("", "p", None)] {
        let mut f = fetch(&e, "S", "d", "a.txt");
        f.user = u;
        f.password = p;
        f.domain = d;
        assert!(files::fetch_with(&prog, &e.c, &e.paths, &f).is_err(), "{u:?} {p:?} {d:?}");
    }
    assert!(!log.join("argv").exists(), "smbclient must not have run");
    assert!(leftover_authfiles(&e.paths).is_empty());
    assert!(!e.project_dir.exists(), "nothing may be created on refusal");
}

#[test]
fn fetch_contained_in_project_dir() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, _log) = recording_stub(&e);
    // Odd but legal names stay inside <project>/files.
    let out = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "$(touch PWNED)", "`x`/y z", "a b.txt")).unwrap();
    assert!(out.starts_with(e.project_dir.join("files")));
    assert_eq!(out, e.project_dir.join("files/10.0.0.1/$(touch PWNED)/`x`/y z/a b.txt"));
    assert!(!e.root.join("PWNED").exists());

    // A symlinked share directory pointing outside the files dir is refused.
    let outside = e.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let host_dir = e.project_dir.join("files/10.0.0.1");
    std::os::unix::fs::symlink(&outside, host_dir.join("EVIL")).unwrap();
    let err = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "EVIL", "d", "a.txt")).unwrap_err().to_string();
    assert!(err.contains("escapes"), "{err}");
    assert!(!outside.join("d").exists());

    // A pre-planted symlink at the target file is refused too.
    let dir = host_dir.join("S");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(outside.join("victim"), dir.join("a.txt")).unwrap();
    assert!(files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "S", "", "a.txt")).is_err());
}

#[test]
fn fetch_smb_guards_refuse_before_spawn() {
    // No stub: guards fire before any process is spawned, so the real `smbclient` is never reached.
    let e = env();
    let paths = &e.paths;
    for bad in ["../../etc/passwd", "docs/../../x", "docs\\..\\x", "docs/", "", "a\0b"] {
        let r = files::fetch_smb(&e.c, paths, e.host_id, "S", bad, "u", "p", None);
        assert!(r.is_err(), "{bad:?}");
    }
    // Missing/soft-deleted hosts are refused.
    assert!(files::fetch_smb(&e.c, paths, 9999, "S", "a.txt", "u", "p", None).is_err());
    e.c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000' WHERE id = ?1", params![e.host_id]).unwrap();
    assert!(files::fetch_smb(&e.c, paths, e.host_id, "S", "a.txt", "u", "p", None).is_err());
}

#[test]
fn project_dir_falls_back_to_projects_base() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    // Stored path with an unexpanded `$` is ignored; the sanitized name under the projects base is used.
    e.c.execute("UPDATE projects SET name = 'My Proj/../x', extra_data = json_object('project_path', '${HOME}/p')", [])
        .unwrap();
    let (prog, _log) = recording_stub(&e);
    let out = files::fetch_with(&prog, &e.c, &e.paths, &fetch(&e, "S", "d", "a.txt")).unwrap();
    assert_eq!(out, e.paths.projects.join("My_Proj_x/files/10.0.0.1/S/d/a.txt"));
}

#[test]
fn record_download_sets_local_path_and_time() {
    let e = env();
    e.c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name) VALUES (?1, 'S', '/', 'a.txt')",
        params![e.host_id],
    )
    .unwrap();
    let id = e.c.last_insert_rowid();
    files::record_download(&e.c, id, Path::new("/p/files/a.txt")).unwrap();
    let (lp, at): (String, Option<String>) = e
        .c
        .query_row("SELECT local_path, downloaded_at FROM discovered_files WHERE id = ?1", params![id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(lp, "/p/files/a.txt");
    assert!(at.is_some());
    assert!(files::record_download(&e.c, id + 1, Path::new("/x")).is_err());
}

#[test]
fn smbclient_timeout_kills_child_and_removes_authfile() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let pidfile = e.root.join("child.pid");
    // The stub forks a long sleep too: the whole process group must die.
    let body = format!("echo $$ > {p}\nsleep 30 &\necho $! >> {p}\nwait", p = pidfile.display());
    let prog = stub(&e.root, "smbclient-hang", &body);
    let mut f = fetch(&e, "S", "d", "a.txt");
    f.timeout = Duration::from_secs(1);
    let t = Instant::now();
    let err = files::fetch_with(&prog, &e.c, &e.paths, &f).unwrap_err().to_string();
    assert!(t.elapsed() < Duration::from_secs(10), "returned late: {:?}", t.elapsed());
    assert!(err.contains("timed out"), "{err}");
    assert!(leftover_authfiles(&e.paths).is_empty());
    let pids: Vec<i32> = std::fs::read_to_string(&pidfile).unwrap().lines().map(|l| l.trim().parse().unwrap()).collect();
    assert_eq!(pids.len(), 2);
    std::thread::sleep(Duration::from_millis(200));
    for pid in pids {
        // kill(pid, 0) fails with ESRCH once the process is gone (zombies of reaped children are gone too).
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "pid {pid} still alive");
    }
}

// ---------------------------------------------------------------- tree (F9)

type Row = (i64, &'static str, &'static str, &'static str, &'static str);

fn insert_rows(c: &Connection, host_id: i64, rows: &[Row]) {
    for (id, share, path, name, ftype) in rows {
        let writable = *ftype == "share" && *share == "S";
        c.execute(
            "INSERT INTO discovered_files (id, host_id, share_name, path, name, file_type, size, is_writable, extra_data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 10, ?7, '{\"date\": \"2024-01-02\"}')",
            params![id, host_id, share, path, name, ftype, writable],
        )
        .unwrap();
    }
}

const TREE_ROWS: &[Row] = &[
    (1, "S", "/", "S", "share"),
    (2, "S", "/", "docs", "directory"),
    (3, "S", "docs", "a.txt", "file"),
    (4, "S", "docs", "sub", "directory"),
    (5, "S", "docs/sub", "deep.txt", "file"),
    (6, "S", "/", "root.txt", "file"),
    (7, "ONLYFILES", "x", "f.txt", "file"),
];

fn tree_json(rows: &[Row]) -> String {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    insert_rows(&c, h, rows);
    files::tree(&c, h).unwrap().to_string()
}

#[test]
fn tree_order_independent() {
    let base = tree_json(TREE_ROWS);
    let mut rev = TREE_ROWS.to_vec();
    rev.reverse();
    assert_eq!(tree_json(&rev), base, "reversed");
    // Files before the directories that contain them, share row last.
    let mut shuffled = vec![TREE_ROWS[4], TREE_ROWS[2], TREE_ROWS[6], TREE_ROWS[3], TREE_ROWS[5], TREE_ROWS[1], TREE_ROWS[0]];
    assert_eq!(tree_json(&shuffled), base, "shuffled");
    shuffled.rotate_left(3);
    assert_eq!(tree_json(&shuffled), base, "rotated");

    let t: serde_json::Value = serde_json::from_str(&base).unwrap();
    let s = &t["S"];
    assert_eq!(s["type"], "share");
    assert_eq!(s["is_writable"], true);
    // The directory row is the node (leaf did not replace it, children kept).
    let docs = &s["children"]["docs"];
    assert_eq!(docs["id"], 2);
    assert_eq!(docs["type"], "directory");
    assert_eq!(docs["children"]["a.txt"]["id"], 3);
    assert_eq!(docs["children"]["a.txt"]["last_modified"], "2024-01-02");
    assert_eq!(docs["children"]["sub"]["children"]["deep.txt"]["size"], 10);
    assert_eq!(s["children"]["root.txt"]["name"], "root.txt");
    // Share synthesized when only file rows exist; no share metadata invented.
    let o = &t["ONLYFILES"];
    assert_eq!(o["type"], "share");
    assert!(o.get("is_writable").is_none());
    let x = &o["children"]["x"];
    assert_eq!(x["type"], "directory");
    assert_eq!(x["is_writable"], false);
    assert_eq!(x["children"]["f.txt"]["id"], 7);
}

#[test]
fn tree_hides_deleted_host_and_unknown_host() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    insert_rows(&c, h, TREE_ROWS);
    assert!(files::tree(&c, 9999).unwrap().as_object().unwrap().is_empty());
    c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000'", []).unwrap();
    assert!(files::tree(&c, h).unwrap().as_object().unwrap().is_empty());
}

// ---------------------------------------------------------------- search

#[test]
fn search_files_bound_and_filters() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    let h2 = seed_host(&c, p, "10.0.0.2");
    let other = seed_project(&c, "Other");
    let ho = seed_host(&c, other, "10.0.0.1");
    for (host, name) in [(h, "Passwords.txt"), (h, "100%_real.txt"), (h, "1000x.txt"), (h2, "pass.doc"), (ho, "pass.other")] {
        c.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name) VALUES (?1, 'S', '/', ?2)",
            params![host, name],
        )
        .unwrap();
    }
    let names = |q: &str, limit: i64| -> Vec<String> {
        files::search_files(&c, p, q, limit).unwrap().into_iter().map(|f| f.name).collect()
    };
    // Case-insensitive substring, scoped to the project.
    assert_eq!(names("PASS", 100), ["Passwords.txt", "pass.doc"]);
    // LIKE wildcards are escaped.
    assert_eq!(names("%_", 100), ["100%_real.txt"]);
    assert_eq!(names("100%", 100), ["100%_real.txt"]);
    assert!(names("zzz", 100).is_empty());
    // Limit applies.
    assert_eq!(names(".", 1).len(), 1);
    // Query length is bounded 1..=200 characters.
    assert!(files::search_files(&c, p, "", 100).is_err());
    assert!(files::search_files(&c, p, &"x".repeat(201), 100).is_err());
    assert!(files::search_files(&c, p, &"x".repeat(200), 100).is_ok());
    assert!(files::search_files(&c, p, &"é".repeat(200), 100).is_ok());
}

#[test]
fn f24_search_hides_soft_deleted_hosts() {
    let c = db();
    let p = seed_project(&c, "P");
    let live = seed_host(&c, p, "10.0.0.1");
    let dead = seed_host(&c, p, "10.0.0.2");
    for h in [live, dead] {
        c.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name) VALUES (?1, 'S', '/', 'secret.txt')",
            params![h],
        )
        .unwrap();
    }
    c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000' WHERE id = ?1", params![dead]).unwrap();
    let r = files::search_files(&c, p, "secret", 100).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].host_id, live);
}

#[test]
fn f25_search_order_is_deterministic() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    for (id, path, name) in [(5, "/b", "x.txt"), (3, "/a", "x.txt"), (4, "/a", "x.txt"), (1, "/a", "w.txt")] {
        c.execute(
            "INSERT INTO discovered_files (id, host_id, share_name, path, name) VALUES (?1, ?2, 'S', ?3, ?4)",
            params![id, h, path, name],
        )
        .unwrap();
    }
    let ids: Vec<i64> = files::search_files(&c, p, "txt", 100).unwrap().into_iter().map(|f| f.id).collect();
    assert_eq!(ids, [1, 3, 4, 5]);
}

// ---------------------------------------------------------------- browse

#[test]
fn browse_lists_dirs_first_skips_hidden() {
    let d = tmp("browse");
    std::fs::create_dir(d.join("zdir")).unwrap();
    std::fs::create_dir(d.join("Adir")).unwrap();
    std::fs::create_dir(d.join(".hiddendir")).unwrap();
    std::fs::write(d.join("b.txt"), "12345").unwrap();
    std::fs::write(d.join("A.txt"), "").unwrap();
    std::fs::write(d.join(".secret"), "x").unwrap();
    std::os::unix::fs::symlink(d.join("nonexistent"), d.join("broken")).unwrap();

    let entries = files::browse(&d).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Adir", "zdir", "A.txt", "b.txt"]);
    assert!(entries[0].is_dir && entries[0].size.is_none());
    assert_eq!(entries[3].size, Some(5));
    assert_eq!(entries[2].size, Some(0));
    assert_eq!(entries[3].path, d.canonicalize().unwrap().join("b.txt"));
}

#[test]
fn browse_errors() {
    let d = tmp("browse-err");
    std::fs::write(d.join("f"), "x").unwrap();
    let e = files::browse(&d.join("nope")).unwrap_err().to_string();
    assert!(e.contains("Path not found"), "{e}");
    let e = files::browse(&d.join("f")).unwrap_err().to_string();
    assert!(e.contains("Not a directory"), "{e}");
}

// ================================================================ Task 8b

use files::{FileFilter, Upload};
use serde_json::json;

fn add_file(c: &Connection, host: i64, share: &str, path: &str, name: &str, ftype: &str) -> i64 {
    c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name, file_type) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![host, share, path, name, ftype],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn names(rows: &[rustabars::model::DiscoveredFile]) -> Vec<String> {
    rows.iter().map(|f| f.name.clone()).collect()
}

#[test]
fn list_files_filters() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    let h2 = seed_host(&c, p, "10.0.0.2");
    add_file(&c, h, "S", "/", "S", "share");
    add_file(&c, h, "S", "docs", "b.txt", "file");
    add_file(&c, h, "S", "docs", "a_1.txt", "file");
    add_file(&c, h, "S", "docs/sub", "Secret.doc", "file");
    add_file(&c, h, "T", "other", "x.txt", "file");
    add_file(&c, h2, "S", "docs", "foreign.txt", "file");
    c.execute("UPDATE discovered_files SET is_interesting = 1 WHERE name = 'Secret.doc'", []).unwrap();

    let all = FileFilter::default();
    let (rows, total) = files::list_files(&c, h, &all).unwrap();
    // Share row included; order path ("/" < "docs" < "docs/sub" < "other"), name, id.
    assert_eq!(names(&rows), ["S", "a_1.txt", "b.txt", "Secret.doc", "x.txt"]);
    assert_eq!(total, 5);

    let f = |share: &str, path: &str, ty: &str, int: bool, search: &str| FileFilter {
        share: Some(share.into()),
        path: Some(path.into()),
        file_type: Some(ty.into()),
        interesting_only: int,
        search: Some(search.into()),
        ..Default::default()
    };
    let list = |f: FileFilter| names(&files::list_files(&c, h, &f).unwrap().0);
    assert_eq!(list(f("T", "", "", false, "")), ["x.txt"]);
    assert_eq!(list(f("", "docs", "", false, "")), ["a_1.txt", "b.txt", "Secret.doc"]);
    assert_eq!(list(f("", "docs/", "", false, "")), ["Secret.doc"]);
    assert_eq!(list(f("", "", "share", false, "")), ["S"]);
    assert_eq!(list(f("", "", "", true, "")), ["Secret.doc"]);
    assert_eq!(list(f("", "", "", false, "SECRET")), ["Secret.doc"]);
    // LIKE wildcards are literal, in both the path prefix and the name search.
    assert_eq!(list(f("", "", "", false, "a_1")), ["a_1.txt"]);
    assert!(list(f("", "", "", false, "a_")).len() == 1);
    assert!(list(f("", "do%", "", false, "")).is_empty());
    // Paging: total is before the cap.
    let page = FileFilter { offset: 1, limit: 2, ..Default::default() };
    let (rows, total) = files::list_files(&c, h, &page).unwrap();
    assert_eq!((names(&rows), total), (vec!["a_1.txt".to_string(), "b.txt".to_string()], 5));
    // Unknown and soft-deleted hosts list nothing (F24).
    assert!(files::list_files(&c, 9999, &all).unwrap().0.is_empty());
    c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000' WHERE id = ?1", params![h]).unwrap();
    assert_eq!(files::list_files(&c, h, &all).unwrap().1, 0);
}

#[test]
fn list_shares_reuses_hosts_shares() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    add_file(&c, h, "OnlyFiles", "/", "a.txt", "file");
    assert_eq!(
        files::list_shares(&c, h).unwrap(),
        json!({ "shares": [{ "name": "OnlyFiles", "access_level": "unknown", "type": "smb" }] })
    );
    add_file(&c, h, "S", "/", "S", "share");
    let v = files::list_shares(&c, h).unwrap();
    assert_eq!(v["shares"][0]["name"], "S");
    assert_eq!(v["shares"][0]["file_count"], 0);
}

#[test]
fn file_details_shape() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name, extra_data, local_path) VALUES (?1, 'S', '/docs/', 'a.txt', '{\"date\": \"2024-05-06\"}', '/x/a.txt')",
        params![h],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    let v = files::file_details(&c, id).unwrap();
    // Python collapses every run of slashes, the leading `//` included.
    assert_eq!(v["full_path"], "/S/docs/a.txt");
    assert_eq!(v["last_modified"], "2024-05-06");
    assert_eq!(v["local_path"], "/x/a.txt");
    assert_eq!(v["downloaded_at"], serde_json::Value::Null);
    for k in [
        "id", "host_id", "execution_id", "share_name", "path", "name", "file_type", "size", "permissions", "is_readable",
        "is_writable", "is_interesting", "interest_reason", "content_preview", "discovered_at", "extra_data",
    ] {
        assert!(v.get(k).is_some(), "missing {k}");
    }
    assert!(files::file_details(&c, id + 1).is_err());
    c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000'", []).unwrap();
    assert!(files::file_details(&c, id).is_err());
}

fn file_with_copy(e: &Env, local: Option<&Path>, name: &str) -> i64 {
    let id = add_file(&e.c, e.host_id, "S", "/", name, "file");
    if let Some(l) = local {
        e.c.execute("UPDATE discovered_files SET local_path = ?1 WHERE id = ?2", params![l.to_string_lossy(), id]).unwrap();
    }
    id
}

#[test]
fn serve_local_requires_download_and_containment() {
    let e = env();
    let files_dir = e.project_dir.join("files/10.0.0.1/S");
    std::fs::create_dir_all(&files_dir).unwrap();
    let inside = files_dir.join("a.txt");
    std::fs::write(&inside, "hi").unwrap();

    let none = file_with_copy(&e, None, "a.txt");
    let err = files::local_copy_path(&e.c, &e.paths, none).unwrap_err().to_string();
    assert!(err.contains("not downloaded"), "{err}");

    let ok = file_with_copy(&e, Some(&inside), "a.txt");
    assert_eq!(files::local_copy_path(&e.c, &e.paths, ok).unwrap(), inside.canonicalize().unwrap());

    let missing = file_with_copy(&e, Some(&files_dir.join("gone.txt")), "gone.txt");
    let err = files::local_copy_path(&e.c, &e.paths, missing).unwrap_err().to_string();
    assert!(err.contains("not found"), "{err}");

    // A DB path outside the project files dir, and ones that escape via `..` or a symlink.
    let outside = e.root.join("outside.txt");
    std::fs::write(&outside, "secret").unwrap();
    let out_id = file_with_copy(&e, Some(&outside), "outside.txt");
    assert!(files::local_copy_path(&e.c, &e.paths, out_id).unwrap_err().to_string().contains("escapes"));
    let dotdot = file_with_copy(&e, Some(&e.project_dir.join("files/../../outside.txt")), "o.txt");
    assert!(files::local_copy_path(&e.c, &e.paths, dotdot).is_err());
    std::os::unix::fs::symlink(&outside, files_dir.join("link.txt")).unwrap();
    let link = file_with_copy(&e, Some(&files_dir.join("link.txt")), "link.txt");
    assert!(files::local_copy_path(&e.c, &e.paths, link).is_err());
    assert!(files::local_copy_path(&e.c, &e.paths, 9999).is_err());
}

#[test]
fn view_text_limit_and_extensions() {
    let e = env();
    let dir = e.project_dir.join("files/10.0.0.1/S");
    std::fs::create_dir_all(&dir).unwrap();
    let mk = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        file_with_copy(&e, Some(&p), name)
    };
    let small = mk("a.TXT", b"hello \xff world");
    let (text, truncated) = files::view_text(&e.c, &e.paths, small).unwrap();
    assert_eq!(text, "hello \u{fffd} world");
    assert!(!truncated);

    let exact = mk("exact.log", &vec![b'a'; 1024 * 1024]);
    assert_eq!(files::view_text(&e.c, &e.paths, exact).unwrap(), ("a".repeat(1024 * 1024), false));
    let big = mk("big.conf", &vec![b'b'; 1024 * 1024 + 1]);
    let (text, truncated) = files::view_text(&e.c, &e.paths, big).unwrap();
    assert_eq!(text.len(), 1024 * 1024);
    assert!(truncated);

    let bin = mk("tool.exe", b"MZ");
    let err = files::view_text(&e.c, &e.paths, bin).unwrap_err().to_string();
    assert!(err.contains("File type '.exe' is not viewable as text"), "{err}");
    let noext = mk("README", b"x");
    assert!(files::view_text(&e.c, &e.paths, noext).unwrap_err().to_string().contains("not viewable"));
    let undownloaded = file_with_copy(&e, None, "n.txt");
    assert!(files::view_text(&e.c, &e.paths, undownloaded).unwrap_err().to_string().contains("not downloaded"));
    assert_eq!(files::TEXT_EXTENSIONS.len(), 44);
    for ext in ["ps1", "psm1", "tsx", "env", "pol", "reg"] {
        assert!(files::TEXT_EXTENSIONS.contains(&ext), "{ext}");
    }
}

// ---------------------------------------------------------------- upload

fn upload<'a>(e: &Env, share: &'a str, remote: &'a str, local: &'a Path) -> Upload<'a> {
    Upload {
        host_id: e.host_id,
        share,
        remote_dir: remote,
        local_file: local,
        user: "alice",
        password: "s3cr3t",
        domain: Some("CORP"),
        timeout: Duration::from_secs(30),
    }
}

/// B5: smbclient trims authfile values, so a password with edge whitespace would silently change.
#[test]
fn password_with_edge_whitespace_is_refused_with_a_reason() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    for password in [" pw", "pw ", "\tpw"] {
        let mut f = fetch(&e, "S", "d", "a.txt");
        f.password = password;
        let err = files::fetch_with(&prog, &e.c, &e.paths, &f).unwrap_err().to_string();
        assert!(err.contains("whitespace"), "{password:?}: {err}");
    }
    // Inner spaces are fine.
    let mut f = fetch(&e, "S", "d", "a.txt");
    f.password = "my pass word";
    files::fetch_with(&prog, &e.c, &e.paths, &f).unwrap();
    assert!(log.join("argv").exists());
}

/// B6: a lossy conversion would run smbclient against a different file than the one chosen.
#[test]
fn non_utf8_local_paths_are_refused() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let bad = Path::new(OsStr::from_bytes(b"/l/a\xff.txt"));
    assert!(files::smb_command(Path::new("/t/a"), "h", "S", "a", bad).is_err());
    assert!(files::upload_command(Path::new("/t/a"), "h", "S", "d", bad).is_err());
    assert!(files::smb_command(Path::new("/t/a"), "h", "S", "a", Path::new("/l/a.txt")).is_ok());
}

/// B3: an authfile left by a crashed run is removed at startup; a live process's is kept.
#[test]
fn stale_authfiles_are_swept_at_startup() {
    let dir = tmp("sweep");
    let write = |name: &str| {
        let p = dir.join(name);
        std::fs::write(&p, "password = x").unwrap();
        p
    };
    let dead = write("smb-4000000000-1-1.auth");
    let own = write(&format!("smb-{}-1-1.auth", std::process::id()));
    let alive = write("smb-1-1-1.auth"); // pid 1 always exists
    let other = write("notes.txt");
    let odd = write("smb-pending.auth");
    files::sweep_stale_authfiles(&dir);
    assert!(!dead.exists());
    assert!(own.exists() && alive.exists() && other.exists());
    assert!(odd.exists(), "names without a pid are left alone");
    files::sweep_stale_authfiles(&dir.join("missing")); // no directory: nothing to do
}

/// B4: killing a child that cannot be waited for any more also reaps it and joins its readers.
#[test]
fn kill_and_reap_ends_the_child_and_its_readers() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new("sleep").arg("30").stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn().unwrap();
    let pid = child.id() as i32;
    let started = Instant::now();
    files::kill_and_reap(&mut child, vec![]);
    assert!(started.elapsed() < Duration::from_secs(5));
    // Reaped: signalling the pid now fails (no zombie, no live process).
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
}

#[test]
fn upload_command_and_guards() {
    let argv = files::upload_command(
        Path::new("/t/auth"),
        "10.0.0.1",
        "S$(touch PWNED)",
        "`touch PWNED`/d",
        Path::new("/tmp/$(touch PWNED).txt"),
    )
    .unwrap();
    assert_eq!(argv[1], "//10.0.0.1/S$(touch PWNED)");
    assert_eq!(argv[4], "-c");
    assert_eq!(argv[5], "cd \"`touch PWNED`\\d\"; put \"/tmp/$(touch PWNED).txt\" \"$(touch PWNED).txt\"");
    let plain = files::upload_command(Path::new("/t/auth"), "h", "S", "", Path::new("/tmp/a.txt")).unwrap();
    assert_eq!(plain[5], "put \"/tmp/a.txt\" \"a.txt\"");
    for (remote, local) in [("a\"b", "/l/a.txt"), ("a;b", "/l/a.txt"), ("d", "/l/a\"b.txt"), ("d", "/l/a;b.txt"), ("d", "/l/a\nb"), ("d\r", "/l/a")] {
        assert!(files::upload_command(Path::new("/t/a"), "h", "S", remote, Path::new(local)).is_err(), "{remote:?} {local:?}");
    }
    assert!(files::upload_command(Path::new("/t/a"), "h", "S", "d", Path::new("/")).is_err(), "no file name");
}

#[test]
fn upload_runs_with_authfile_and_cleans_up() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    let local = e.root.join("up.txt");
    std::fs::write(&local, "x").unwrap();
    files::upload_with(&prog, &e.c, &e.paths, &upload(&e, "S", "docs/sub", &local)).unwrap();
    let read = |n: &str| std::fs::read_to_string(log.join(n)).unwrap();
    assert_eq!(read("mode").trim(), "600");
    assert_eq!(read("auth"), "username = alice\npassword = s3cr3t\ndomain = CORP\n");
    let argv = read("argv");
    assert!(!argv.contains("s3cr3t"));
    assert_eq!(argv.lines().last().unwrap(), format!("cd \"docs\\sub\"; put \"{}\" \"up.txt\"", local.display()));
    assert!(!Path::new(&read("authpath")).exists());
    assert!(leftover_authfiles(&e.paths).is_empty());

    // Failure carries stderr and still removes the authfile.
    let fail = stub(&e.root, "smbclient-fail", "echo NT_STATUS_ACCESS_DENIED >&2\nexit 1");
    let err = files::upload_with(&fail, &e.c, &e.paths, &upload(&e, "S", "", &local)).unwrap_err().to_string();
    assert!(err.contains("Upload failed") && err.contains("NT_STATUS_ACCESS_DENIED"), "{err}");
    assert!(leftover_authfiles(&e.paths).is_empty());

    // Timeout kills the child.
    let hang = stub(&e.root, "smbclient-hang", "sleep 30");
    let mut u = upload(&e, "S", "", &local);
    u.timeout = Duration::from_secs(1);
    let t = Instant::now();
    let err = files::upload_with(&hang, &e.c, &e.paths, &u).unwrap_err().to_string();
    assert!(t.elapsed() < Duration::from_secs(10) && err.contains("timed out"), "{err}");
    assert!(leftover_authfiles(&e.paths).is_empty());
}

#[test]
fn upload_refusals_spawn_nothing() {
    let _g = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let e = env();
    let (prog, log) = recording_stub(&e);
    let local = e.root.join("up.txt");
    let bad_local = e.root.join("a\"b.txt");
    let cases: Vec<Upload> = vec![
        upload(&e, "S", "a;b", &local),
        upload(&e, "S", "a\"b", &local),
        upload(&e, "S", "d", &bad_local),
        upload(&e, "", "d", &local),
        Upload { user: "", ..upload(&e, "S", "d", &local) },
        Upload { password: "p\nusername = root", ..upload(&e, "S", "d", &local) },
        Upload { host_id: 9999, ..upload(&e, "S", "d", &local) },
    ];
    for u in &cases {
        assert!(files::upload_with(&prog, &e.c, &e.paths, u).is_err());
    }
    assert!(!log.join("argv").exists());
    assert!(leftover_authfiles(&e.paths).is_empty());
}

// ---------------------------------------------------------------- credentials

fn add_domain(c: &Connection, project: i64, name: &str, netbios: Option<&str>) -> i64 {
    c.execute("INSERT INTO ad_domains (project_id, name, netbios_name) VALUES (?1, ?2, ?3)", params![project, name, netbios]).unwrap();
    c.last_insert_rowid()
}

fn add_var(c: &Connection, project: i64, domain: Option<i64>, key: &str, value: serde_json::Value) {
    c.execute(
        "INSERT INTO project_variables (project_id, \"key\", value, ad_domain_id) VALUES (?1, ?2, ?3, ?4)",
        params![project, key, value.to_string(), domain],
    )
    .unwrap();
}

fn set_host(c: &Connection, id: i64, fqdn: Option<&str>, extra: serde_json::Value) {
    c.execute("UPDATE hosts SET fqdn = ?1, extra_data = ?2 WHERE id = ?3", params![fqdn, extra.to_string(), id]).unwrap();
}

#[test]
fn resolve_smb_credentials_precedence() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");

    // No domain, no project credentials: none.
    let r = files::resolve_smb_credentials(&c, h).unwrap();
    assert_eq!((r.username.as_str(), r.source.as_str(), r.domain_name.as_deref()), ("", "none", None));

    // Project fallback.
    c.execute(
        "UPDATE projects SET extra_data = json_object('smb_credentials', json_object('username', 'pu', 'password', 'pp', 'domain', 'PD')) WHERE id = ?1",
        params![p],
    )
    .unwrap();
    let r = files::resolve_smb_credentials(&c, h).unwrap();
    assert_eq!((r.username.as_str(), r.password.as_str(), r.domain.as_str(), r.source.as_str()), ("pu", "pp", "PD", "project"));

    // AD domain matched by fqdn suffix; keys lowercased and tried in Python's order.
    let d = add_domain(&c, p, "Corp.Local", Some("CORP"));
    add_var(&c, p, Some(d), "USERNAME", json!("late"));
    add_var(&c, p, Some(d), "SMB_USER", json!("first"));
    add_var(&c, p, Some(d), "Pass", json!(1234));
    set_host(&c, h, Some("dc01.corp.local"), json!({}));
    let r = files::resolve_smb_credentials(&c, h).unwrap();
    assert_eq!((r.username.as_str(), r.password.as_str(), r.source.as_str()), ("first", "1234", "auto"));
    // Empty domain filled from NetBIOS; domain name reported.
    assert_eq!((r.domain.as_str(), r.domain_name.as_deref()), ("CORP", Some("Corp.Local")));

    // An explicit domain variable wins over NetBIOS.
    add_var(&c, p, Some(d), "netbios_domain", json!("OVERRIDE"));
    assert_eq!(files::resolve_smb_credentials(&c, h).unwrap().domain, "OVERRIDE");

    // Variables of another scope (global) are not used.
    add_var(&c, p, None, "smb_user", json!("global"));
    assert_eq!(files::resolve_smb_credentials(&c, h).unwrap().username, "first");
}

#[test]
fn resolve_smb_credentials_matching_rules() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    let d = add_domain(&c, p, "corp.local", Some("CorpNB"));
    add_var(&c, p, Some(d), "smb_user", json!("dom"));
    add_var(&c, p, Some(d), "smb_pass", json!("pw"));
    let user = |c: &Connection| files::resolve_smb_credentials(c, h).unwrap();

    // Not a suffix on a label boundary.
    set_host(&c, h, Some("evilcorp.local"), json!({}));
    assert_eq!(user(&c).source, "none");
    // The bare domain name is not a suffix match (needs a leading dot); only the hint can match.
    set_host(&c, h, Some("corp.local"), json!({}));
    assert_eq!(user(&c).source, "none");
    // extra_data.domain, case-insensitive name.
    set_host(&c, h, None, json!({"domain": "CORP.LOCAL"}));
    assert_eq!(user(&c).username, "dom");
    // NetBIOS name, compared upper-case.
    set_host(&c, h, None, json!({"domain": "corpnb"}));
    assert_eq!(user(&c).username, "dom");
    set_host(&c, h, None, json!({"domain": "other"}));
    assert_eq!(user(&c).source, "none");

    // A domain with a password but no username is discarded; project credentials take over.
    c.execute("DELETE FROM project_variables WHERE \"key\" = 'smb_user'", []).unwrap();
    c.execute("UPDATE projects SET extra_data = json_object('smb_credentials', json_object('username', 'pu'))", []).unwrap();
    set_host(&c, h, None, json!({"domain": "corp.local"}));
    let r = user(&c);
    assert_eq!((r.username.as_str(), r.password.as_str(), r.source.as_str(), r.domain_name), ("pu", "", "project", None));

    // First matching domain (by id) wins, even without a username; soft-deleted domains are skipped.
    let d2 = add_domain(&c, p, "corp.local", None);
    add_var(&c, p, Some(d2), "username", json!("second"));
    assert_eq!(user(&c).username, "pu");
    c.execute("UPDATE ad_domains SET deleted_at = '2020-01-01 00:00:00.000' WHERE id = ?1", params![d]).unwrap();
    assert_eq!(user(&c).username, "second");

    // Missing and soft-deleted hosts are errors.
    assert!(files::resolve_smb_credentials(&c, 9999).is_err());
    c.execute("UPDATE hosts SET deleted_at = '2020-01-01 00:00:00.000'", []).unwrap();
    assert!(files::resolve_smb_credentials(&c, h).is_err());
}
