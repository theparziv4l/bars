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
