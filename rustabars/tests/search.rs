//! Project search: FTS5 trigram (3+ chars), escaped LIKE (1-2 chars), regex scanned in Rust.
mod common;

use common::{db, seed_host, seed_item, seed_project};
use rusqlite::{Connection, params};
use rustabars::search::{Scope, SearchResults, parse_scopes, search};

const ALL: [Scope; 3] = [Scope::Logs, Scope::Files, Scope::Hosts];

fn exec(c: &Connection, item: i64, host: Option<i64>, cmd: &str, out: Option<&str>, err: Option<&str>) -> i64 {
    c.execute(
        "INSERT INTO executions (item_id, host_id, command, stdout, stderr) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![item, host, cmd, out, err],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn file(c: &Connection, host: i64, share: &str, path: &str, name: &str) -> i64 {
    c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name) VALUES (?1, ?2, ?3, ?4)",
        params![host, share, path, name],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn set_host(c: &Connection, id: i64, hostname: Option<&str>, fqdn: Option<&str>, notes: Option<&str>) {
    c.execute("UPDATE hosts SET hostname=?2, fqdn=?3, notes=?4 WHERE id=?1", params![id, hostname, fqdn, notes])
        .unwrap();
}

fn all(c: &Connection, pid: i64, q: &str, regex: bool) -> SearchResults {
    search(c, pid, q, &ALL, regex, 500).unwrap()
}

fn host_ids(r: &SearchResults) -> Vec<i64> {
    r.hosts.iter().map(|h| h.id).collect()
}

fn exec_ids(r: &SearchResults) -> Vec<i64> {
    let mut ids: Vec<i64> = r.logs.iter().map(|l| l.execution_id).collect();
    ids.dedup();
    ids
}

#[test]
fn substring_1_2_chars_like() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "cmd");
    let e1 = exec(&c, item, None, "echo", Some("a uid=0 here"), None);
    exec(&c, item, None, "echo", Some("nothing"), None);
    let h = seed_host(&c, p, "10.0.0.1");
    file(&c, h, "C$", "\\dir\\", "x-id.txt");

    // 2 chars, case-insensitive
    let r = all(&c, p, "ID", false);
    assert_eq!(exec_ids(&r), vec![e1]);
    assert_eq!(r.files.len(), 1);
    // 1 char
    let r = all(&c, p, "u", false);
    assert_eq!(exec_ids(&r), vec![e1]);
    // the LIKE escape char itself is literal
    let r = all(&c, p, "\\", false);
    assert!(r.logs.is_empty());
    assert_eq!(r.files.len(), 1, "path contains backslashes");
}

#[test]
fn substring_3plus_fts() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "cmd");
    let e1 = exec(&c, item, None, "nmap", Some("Found ADMIN$ share"), None);
    exec(&c, item, None, "nmap", Some("nothing"), None);
    let e3 = exec(&c, item, None, "nmap", None, Some("err: admin$ denied"));
    let r = all(&c, p, "admin$", false);
    assert_eq!(exec_ids(&r), vec![e3, e1], "newest first, infix, case-insensitive");
    // an infix inside a token
    assert_eq!(exec_ids(&all(&c, p, "dmi", false)), vec![e3, e1]);
    // FTS syntax characters in the query are plain text
    assert!(all(&c, p, "\"AND\" OR NOT *", false).logs.is_empty());
    assert!(all(&c, p, "a\"b", false).logs.is_empty());
    // an updated row is re-indexed by the triggers
    c.execute("UPDATE executions SET stdout = 'brand new text' WHERE id = ?1", params![e1]).unwrap();
    assert_eq!(exec_ids(&all(&c, p, "brand new", false)), vec![e1]);
    assert_eq!(exec_ids(&all(&c, p, "ADMIN$", false)), vec![e3]);
}

#[test]
fn fts_and_like_agree() {
    // Same data through both paths: "ab" (LIKE) vs "abc" (FTS) hit the same rows.
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    let e1 = exec(&c, item, None, "c", Some("xxABCxx"), None);
    let h = seed_host(&c, p, "10.1.1.1");
    set_host(&c, h, Some("Abc-host"), None, None);
    let like = all(&c, p, "ab", false);
    let fts = all(&c, p, "abc", false);
    assert_eq!(exec_ids(&like), vec![e1]);
    assert_eq!(exec_ids(&fts), vec![e1]);
    assert_eq!(host_ids(&like), vec![h]);
    assert_eq!(host_ids(&fts), vec![h]);
}

#[test]
fn partial_ip_matches() {
    let c = db();
    let p = seed_project(&c, "p");
    let a = seed_host(&c, p, "10.0.0.1");
    let b = seed_host(&c, p, "10.0.0.15");
    let d = seed_host(&c, p, "192.168.0.1");
    assert_eq!(host_ids(&all(&c, p, "10.0.0", false)), vec![a, b]);
    assert_eq!(host_ids(&all(&c, p, "0.0.1", false)), vec![a, b]);
    assert_eq!(host_ids(&all(&c, p, ".15", false)), vec![b]);
    assert_eq!(host_ids(&all(&c, p, "68.0", false)), vec![d]);
    // 2-char fragment goes through LIKE
    assert_eq!(host_ids(&all(&c, p, "15", false)), vec![b]);
}

#[test]
fn percent_is_literal() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "cmd");
    exec(&c, item, None, "echo", Some("plain output"), None);
    let e2 = exec(&c, item, None, "echo", Some("100% done a_b"), None);
    let h = seed_host(&c, p, "10.0.0.1");
    set_host(&c, h, Some("axb"), None, None);
    file(&c, h, "C$", "\\", "a%b.txt");
    file(&c, h, "C$", "\\", "axb.txt");

    let r = all(&c, p, "%", false);
    assert_eq!(exec_ids(&r), vec![e2]);
    assert_eq!(r.files.len(), 1);
    assert!(r.hosts.is_empty());
    let r = all(&c, p, "_", false);
    assert_eq!(exec_ids(&r), vec![e2], "_ must not match every character");
    assert!(r.files.is_empty());
    // 3+ chars: wildcard characters are literal too
    let r = all(&c, p, "a%b", false);
    assert_eq!(r.files.len(), 1);
    assert_eq!(r.files[0].name, "a%b.txt");
    assert!(r.hosts.is_empty());
    let r = all(&c, p, "a_b", false);
    assert_eq!(exec_ids(&r), vec![e2]);
    assert!(r.hosts.is_empty(), "a_b must not match axb");
}

#[test]
fn regex_case_insensitive_all_buckets() {
    // F23: Python's REGEXP prefilter was case-sensitive for logs/files.
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "cmd");
    let e = exec(&c, item, None, "echo", Some("user ADMIN logged in\nsecond line"), None);
    let h = seed_host(&c, p, "10.0.0.1");
    set_host(&c, h, Some("Admin-PC"), None, None);
    file(&c, h, "C$", "\\Users\\", "ADMIN.txt");

    let r = all(&c, p, "admin", true);
    assert_eq!(exec_ids(&r), vec![e]);
    assert_eq!(r.files.len(), 1);
    assert_eq!(host_ids(&r), vec![h]);
    // multi-line: ^ and $ anchor on each line; the snippet is the whole line
    let r = all(&c, p, "^second", true);
    assert_eq!(r.logs.len(), 1);
    assert_eq!(r.logs[0].matches.len(), 1);
    assert_eq!(r.logs[0].matches[0].field, "stdout");
    assert_eq!(r.logs[0].matches[0].text, "second line");
}

#[test]
fn regex_invalid_is_error() {
    let c = db();
    let p = seed_project(&c, "p");
    let err = search(&c, p, "(", &ALL, true, 10).unwrap_err().to_string();
    assert!(err.starts_with("Invalid regex"), "{err}");
    // lookaround is unsupported by the regex crate: clean error, not a panic
    assert!(search(&c, p, "(?=a)", &[Scope::Logs], true, 10).is_err());
    // the same text is fine in plain mode
    assert!(search(&c, p, "(", &ALL, false, 10).is_ok());
}

#[test]
fn deleted_hosts_hidden() {
    // F24
    let c = db();
    let p = seed_project(&c, "p");
    let live = seed_host(&c, p, "10.0.0.1");
    let dead = seed_host(&c, p, "10.0.0.2");
    file(&c, live, "C$", "\\", "secret-live.txt");
    file(&c, dead, "C$", "\\", "secret-dead.txt");
    c.execute("UPDATE hosts SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", params![dead]).unwrap();
    for regex in [false, true] {
        let r = all(&c, p, "secret", regex);
        assert_eq!(r.files.len(), 1, "regex={regex}");
        assert_eq!(r.files[0].name, "secret-live.txt");
        assert_eq!(host_ids(&all(&c, p, "10.0.0", regex)), vec![live], "regex={regex}");
    }
    // 1-2 char (LIKE) path as well
    assert_eq!(host_ids(&all(&c, p, "10", false)), vec![live]);
}

#[test]
fn deleted_executions_items_groups_hidden() {
    let c = db();
    let p = seed_project(&c, "p");
    let live_item = seed_item(&c, Some(p), "c");
    let trashed_item = seed_item(&c, Some(p), "c");
    let trashed_group_item = seed_item(&c, Some(p), "c");
    let live = exec(&c, live_item, None, "c", Some("needle live"), None);
    let deleted = exec(&c, live_item, None, "c", Some("needle deleted"), None);
    exec(&c, trashed_item, None, "c", Some("needle in trashed item"), None);
    exec(&c, trashed_group_item, None, "c", Some("needle in trashed group"), None);
    c.execute("UPDATE executions SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", params![deleted]).unwrap();
    c.execute("UPDATE checklist_items SET is_trashed = 1 WHERE id = ?1", params![trashed_item]).unwrap();
    c.execute(
        "UPDATE checklist_groups SET is_trashed = 1 WHERE id = (SELECT group_id FROM checklist_items WHERE id = ?1)",
        params![trashed_group_item],
    )
    .unwrap();
    for (q, regex) in [("needle", false), ("ne", false), ("needle", true)] {
        assert_eq!(exec_ids(&all(&c, p, q, regex)), vec![live], "{q} regex={regex}");
    }
}

#[test]
fn project_scoping_and_library_items() {
    let c = db();
    let p1 = seed_project(&c, "one");
    let p2 = seed_project(&c, "two");
    let i1 = seed_item(&c, Some(p1), "c");
    let i2 = seed_item(&c, Some(p2), "c");
    let lib = seed_item(&c, None, "c");
    let e1 = exec(&c, i1, None, "c", Some("needle"), None);
    exec(&c, i2, None, "c", Some("needle"), None);
    exec(&c, lib, None, "c", Some("needle"), None);
    let h2 = seed_host(&c, p2, "10.9.9.9");
    file(&c, h2, "C$", "\\", "needle.txt");
    let r = all(&c, p1, "needle", false);
    assert_eq!(exec_ids(&r), vec![e1]);
    assert!(r.files.is_empty());
    assert!(all(&c, p1, "9.9.9", false).hosts.is_empty());
}

#[test]
fn query_length_bounds() {
    let c = db();
    let p = seed_project(&c, "p");
    assert!(search(&c, p, "", &ALL, false, 10).is_err());
    assert!(search(&c, p, &"x".repeat(201), &ALL, false, 10).is_err());
    assert!(search(&c, p, &"x".repeat(200), &ALL, false, 10).is_ok());
    assert!(search(&c, p, &"x".repeat(201), &ALL, true, 10).is_err());
    // 200 multi-byte chars are fine: the bound counts chars, not bytes
    assert!(search(&c, p, &"é".repeat(200), &ALL, false, 10).is_ok());
    // not trimmed: whitespace-only is a valid literal query
    assert!(search(&c, p, " ", &ALL, false, 10).is_ok());
    // limit bounds
    assert!(search(&c, p, "x", &ALL, false, 0).is_err());
    assert!(search(&c, p, "x", &ALL, false, 2001).is_err());
    assert!(search(&c, p, "x", &ALL, false, 1).is_ok());
    assert!(search(&c, p, "x", &ALL, false, 2000).is_ok());
}

#[test]
fn logs_newest_first_and_limit() {
    // verify_search.py intent
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    let a = exec(&c, item, None, "c", Some("UNIQ_MARKER_1"), None);
    let b = exec(&c, item, None, "c", Some("UNIQ_MARKER_1"), None);
    let d = exec(&c, item, None, "c", Some("UNIQ_MARKER_1"), None);
    for regex in [false, true] {
        let r = search(&c, p, "UNIQ_MARKER_1", &[Scope::Logs], regex, 500).unwrap();
        assert_eq!(exec_ids(&r), vec![d, b, a], "regex={regex}");
        let r = search(&c, p, "UNIQ_MARKER_1", &[Scope::Logs], regex, 2).unwrap();
        assert_eq!(exec_ids(&r), vec![d, b], "regex={regex}");
    }
}

#[test]
fn snippet_windows_and_cap() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "needle-cmd");
    let pad = "x".repeat(60);
    let out = format!("{pad}NeEdLe{pad}");
    let e = exec(&c, item, None, "run needle now", Some(&out), Some("needle"));
    let r = search(&c, p, "needle", &[Scope::Logs], false, 10).unwrap();
    assert_eq!(r.logs.len(), 1, "one hit per execution");
    let hit = &r.logs[0];
    assert_eq!(hit.execution_id, e);
    // order: command, stdout, stderr; plain mode keeps only the first occurrence per field
    let fields: Vec<&str> = hit.matches.iter().map(|m| m.field.as_str()).collect();
    assert_eq!(fields, ["command", "stdout", "stderr"]);
    let x40 = "x".repeat(40);
    assert_eq!(hit.matches[0].text, "run needle now");
    assert_eq!(hit.matches[1].text, format!("...{x40}NeEdLe{x40}..."));
    assert_eq!(hit.matches[2].text, "needle");

    // regex mode: every match, whole line; capped at 10 per execution
    let lines: String = (0..30).map(|i| format!("line {i} hit\n")).collect();
    let e2 = exec(&c, item, None, "c", Some(&lines), None);
    let r = search(&c, p, "hit", &[Scope::Logs], true, 1).unwrap();
    assert_eq!(r.logs.len(), 1);
    assert_eq!(r.logs[0].execution_id, e2);
    assert_eq!(r.logs[0].matches.len(), 10);
    assert_eq!(r.logs[0].matches[0].text, "line 0 hit");
    assert_eq!(r.logs[0].matches[9].text, "line 9 hit");
    // the cap is per execution across fields
    let e3 = exec(&c, item, None, "hit hit", Some(&lines), Some(&lines));
    let r = search(&c, p, "hit", &[Scope::Logs], true, 1).unwrap();
    assert_eq!(r.logs[0].execution_id, e3);
    let m = &r.logs[0].matches;
    assert_eq!(m.len(), 10);
    assert_eq!((m[0].field.as_str(), m[0].text.as_str()), ("command", "hit hit"));
    assert_eq!((m[1].field.as_str(), m[1].text.as_str()), ("command", "hit hit"));
    assert!(m[2..].iter().all(|x| x.field == "stdout"), "stderr never reached: cap hit first");
}

#[test]
fn one_hit_per_execution_with_context() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    let h = seed_host(&c, p, "10.0.0.1");
    let with_host = exec(&c, item, Some(h), "nmap zebra", Some("a zebra here"), Some("zebra err"));
    let global = exec(&c, item, None, "zebra", None, None);
    for regex in [false, true] {
        let r = search(&c, p, "zebra", &[Scope::Logs], regex, 10).unwrap();
        assert_eq!(r.logs.len(), 2, "regex={regex}");
        let (g, w) = (&r.logs[0], &r.logs[1]); // newest first
        assert_eq!((g.execution_id, w.execution_id), (global, with_host));
        assert_eq!(w.host_id, Some(h));
        assert_eq!(w.command, "nmap zebra");
        assert_eq!(w.item_id, item);
        assert_eq!(w.item_name, "Item");
        assert_eq!(w.matches.len(), 3);
        assert_eq!(g.host_id, None, "execution without a host");
        assert_eq!(g.command, "zebra");
        assert_eq!(g.matches.len(), 1);
        assert_eq!(g.matches[0].field, "command");
    }
}

#[test]
fn snippet_unicode_is_char_based() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    let pad = "é".repeat(50);
    exec(&c, item, None, "c", Some(&format!("{pad}needle{pad}")), None);
    let r = search(&c, p, "needle", &[Scope::Logs], false, 10).unwrap();
    let e40 = "é".repeat(40);
    assert_eq!(r.logs[0].matches[0].text, format!("...{e40}needle{e40}..."));
}

#[test]
fn scope_selects_buckets() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    exec(&c, item, None, "c", Some("zebra"), None);
    let h = seed_host(&c, p, "10.0.0.1");
    set_host(&c, h, Some("zebra-host"), None, None);
    file(&c, h, "C$", "\\", "zebra.txt");
    let n = |s: &[Scope]| {
        let r = search(&c, p, "zebra", s, false, 10).unwrap();
        (r.logs.len(), r.files.len(), r.hosts.len())
    };
    assert_eq!(n(&ALL), (1, 1, 1));
    assert_eq!(n(&[Scope::Logs]), (1, 0, 0));
    assert_eq!(n(&[Scope::Files]), (0, 1, 0));
    assert_eq!(n(&[Scope::Hosts]), (0, 0, 1));
    // combinations, in any order, duplicates harmless
    assert_eq!(n(&[Scope::Logs, Scope::Files]), (1, 1, 0));
    assert_eq!(n(&[Scope::Hosts, Scope::Logs, Scope::Hosts]), (1, 0, 1));
    // empty scopes: empty results (the query is still validated)
    assert_eq!(n(&[]), (0, 0, 0));
    assert!(search(&c, p, "", &[], false, 10).is_err());
}

#[test]
fn scope_parsing() {
    assert_eq!(parse_scopes("logs,files,hosts").unwrap(), ALL);
    assert_eq!(parse_scopes(" hosts , logs ").unwrap(), [Scope::Hosts, Scope::Logs]);
    assert_eq!(parse_scopes("files").unwrap(), [Scope::Files]);
    // empties dropped; "" is an empty list, not an error
    assert!(parse_scopes("").unwrap().is_empty());
    assert!(parse_scopes(",").unwrap().is_empty());
    assert_eq!(parse_scopes("logs,,files,").unwrap(), [Scope::Logs, Scope::Files]);
    // unknown name is an error naming it
    let err = parse_scopes("logs,evil").unwrap_err().to_string();
    assert!(err.contains("Unknown search scope") && err.contains("evil"), "{err}");
    assert!(parse_scopes("LOGS").is_err(), "names are case-sensitive");
}

#[test]
fn files_and_hosts_ordered_by_id_with_limit() {
    // F25
    let c = db();
    let p = seed_project(&c, "p");
    let h = seed_host(&c, p, "10.0.0.1");
    let ids: Vec<i64> = (0..5).map(|i| file(&c, h, "C$", "\\", &format!("note{i}.txt"))).collect();
    for regex in [false, true] {
        let r = search(&c, p, "note", &[Scope::Files], regex, 3).unwrap();
        assert_eq!(r.files.iter().map(|f| f.id).collect::<Vec<_>>(), ids[..3], "regex={regex}");
    }
    let hs: Vec<i64> = (1..=4).map(|i| seed_host(&c, p, &format!("10.5.0.{i}"))).collect();
    for regex in [false, true] {
        let r = search(&c, p, "10.5.0", &[Scope::Hosts], regex, 2).unwrap();
        assert_eq!(host_ids(&r), hs[..2], "regex={regex}");
    }
}

#[test]
fn hosts_scope_fields_and_null_artifacts() {
    let c = db();
    let p = seed_project(&c, "p");
    let h1 = seed_host(&c, p, "10.0.0.1"); // hostname/fqdn/notes NULL
    let h2 = seed_host(&c, p, "10.0.0.2");
    set_host(&c, h2, Some("web01"), Some("web01.corp.local"), Some("contains the crown jewels"));
    // regex "None" must not match NULL hostnames (Python searched the text "None")
    assert!(all(&c, p, "None", true).hosts.is_empty());
    assert_eq!(host_ids(&all(&c, p, "crown", false)), vec![h2]);
    assert_eq!(host_ids(&all(&c, p, "crown", true)), vec![h2]);
    assert_eq!(host_ids(&all(&c, p, "corp.local", false)), vec![h2]);
    assert_eq!(host_ids(&all(&c, p, "^web01$", true)), vec![h2], "anchors apply per field");
    assert_eq!(host_ids(&all(&c, p, r"10\.0\.0\.\d", true)), vec![h1, h2]);
    // os_info is not searched
    c.execute("UPDATE hosts SET os_info = 'Windows' WHERE id = ?1", params![h1]).unwrap();
    assert!(all(&c, p, "Windows", false).hosts.is_empty());
    // the returned row is the full host
    assert_eq!(all(&c, p, "crown", false).hosts[0].hostname.as_deref(), Some("web01"));
}

#[test]
fn result_envelope_total() {
    let c = db();
    let p = seed_project(&c, "p");
    let item = seed_item(&c, Some(p), "c");
    exec(&c, item, None, "zebra", Some("zebra"), None); // two fields, one execution
    let h = seed_host(&c, p, "10.0.0.1");
    set_host(&c, h, Some("zebra"), None, None);
    file(&c, h, "C$", "\\", "zebra.txt");
    let r = all(&c, p, "zebra", false);
    assert_eq!(r.logs.len(), 1);
    assert_eq!(r.logs[0].matches.len(), 2);
    assert_eq!(r.total(), 3);
}

#[test]
fn files_scope_matches_name_or_path() {
    let c = db();
    let p = seed_project(&c, "p");
    let h = seed_host(&c, p, "10.0.0.1");
    let f1 = file(&c, h, "Users", "\\Public\\Documents\\", "notes.txt");
    let f2 = file(&c, h, "Users", "\\Admin\\", "passwords.xlsx");
    let r = search(&c, p, "documents", &[Scope::Files], false, 10).unwrap();
    assert_eq!(r.files.iter().map(|f| f.id).collect::<Vec<_>>(), vec![f1]);
    let r = search(&c, p, "PASSWORDS", &[Scope::Files], false, 10).unwrap();
    assert_eq!(r.files.iter().map(|f| f.id).collect::<Vec<_>>(), vec![f2]);
    assert_eq!(r.files[0].share_name, "Users");
}
