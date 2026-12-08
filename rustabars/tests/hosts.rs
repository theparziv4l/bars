mod common;

use common::{db, seed_host, seed_item, seed_project};
use rusqlite::{Connection, params};
use rustabars::hosts::{self, DuplicateIp, HostFilter, HostRow};
use serde_json::{Value, json};

fn mk(c: &Connection, p: i64, fields: Value) -> i64 {
    hosts::create(c, p, &fields).unwrap()
}

fn ip(c: &Connection, p: i64, ip: &str) -> i64 {
    mk(c, p, json!({ "ip_address": ip }))
}

fn names(rows: &[HostRow]) -> Vec<String> {
    rows.iter().map(|r| r.host.ip_address.clone().or(r.host.hostname.clone()).unwrap_or_default()).collect()
}

fn ips_of(c: &Connection, p: i64, f: &HostFilter) -> Vec<String> {
    names(&hosts::list(c, p, f).unwrap().0)
}

fn sorted(sort: &str, desc: bool) -> HostFilter {
    HostFilter { sort: Some(sort.into()), desc, ..Default::default() }
}

fn add_service(c: &Connection, host: i64, port: i64, name: &str, state: &str) {
    hosts::add_service(c, host, &json!({ "port": port, "name": name, "state": state })).unwrap();
}

fn set_extra(c: &Connection, host: i64, extra: &str) {
    c.execute("UPDATE hosts SET extra_data = ?1 WHERE id = ?2", params![extra, host]).unwrap();
}

fn soft_delete(c: &Connection, host: i64) {
    c.execute("UPDATE hosts SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", params![host]).unwrap();
}

fn add_share(c: &Connection, host: i64, share: &str, perms: &str, extra: &str, readable: bool, writable: bool) {
    c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name, file_type, permissions, extra_data, is_readable, is_writable) \
         VALUES (?1, ?2, '/', ?2, 'share', ?3, ?4, ?5, ?6)",
        params![host, share, perms, extra, readable, writable],
    )
    .unwrap();
}

fn add_file(c: &Connection, host: i64, share: &str, name: &str) {
    c.execute(
        "INSERT INTO discovered_files (host_id, share_name, path, name, file_type) VALUES (?1, ?2, '/', ?3, 'file')",
        params![host, share, name],
    )
    .unwrap();
}

fn add_exec(c: &Connection, item: i64, host: i64, created: &str) -> i64 {
    c.execute(
        "INSERT INTO executions (item_id, host_id, command, status, created_at, version) VALUES (?1, ?2, 'echo', 'completed', ?3, 1)",
        params![item, host, created],
    )
    .unwrap();
    c.last_insert_rowid()
}

// ---------------------------------------------------------------- list

#[test]
fn list_with_counts() {
    let c = db();
    let p = seed_project(&c, "P");
    let other = seed_project(&c, "Other");
    let h1 = ip(&c, p, "10.0.0.1");
    let h2 = ip(&c, p, "10.0.0.2");
    let gone = ip(&c, p, "10.0.0.3");
    ip(&c, other, "10.9.9.9");
    soft_delete(&c, gone);
    add_service(&c, h1, 443, "https", "open");
    add_service(&c, h1, 22, "ssh", "open");
    let item = seed_item(&c, Some(p), "echo");
    add_exec(&c, item, h1, "2026-01-01 00:00:01.000");
    add_exec(&c, item, h1, "2026-01-01 00:00:02.000");
    add_file(&c, h1, "C$", "a.txt");
    add_share(&c, h1, "C$", "{}", "{}", true, false);

    let (rows, total) = hosts::list(&c, p, &HostFilter::default()).unwrap();
    assert_eq!(total, 2);
    assert_eq!(rows.len(), 2);
    let r1 = rows.iter().find(|r| r.host.id == h1).unwrap();
    // services eagerly loaded, ordered by port
    assert_eq!(r1.services.iter().map(|s| s.port).collect::<Vec<_>>(), vec![22, 443]);
    assert_eq!(r1.execution_count, 2);
    assert_eq!(r1.file_count, 2); // share row + file row, as Python counts every discovered_files row
    assert_eq!(r1.share_count, 1);
    let r2 = rows.iter().find(|r| r.host.id == h2).unwrap();
    assert_eq!((r2.services.len(), r2.execution_count, r2.file_count, r2.share_count), (0, 0, 0, 0));
}

#[test]
fn list_pagination_total_before_paging() {
    let c = db();
    let p = seed_project(&c, "P");
    for i in 1..=5 {
        ip(&c, p, &format!("10.0.0.{i}"));
    }
    let f = HostFilter { sort: Some("ip_address".into()), offset: 2, limit: 2, ..Default::default() };
    let (rows, total) = hosts::list(&c, p, &f).unwrap();
    assert_eq!(total, 5);
    assert_eq!(names(&rows), vec!["10.0.0.3", "10.0.0.4"]);
    // limit 0 = no cap (F27: virtualized table)
    let (rows, _) = hosts::list(&c, p, &HostFilter::default()).unwrap();
    assert_eq!(rows.len(), 5);
}

#[test]
fn search_literal_wildcards() {
    let c = db();
    let p = seed_project(&c, "P");
    mk(&c, p, json!({ "ip_address": "10.0.0.1", "hostname": "a%b" }));
    mk(&c, p, json!({ "ip_address": "10.0.0.2", "hostname": "axb" }));
    mk(&c, p, json!({ "ip_address": "10.0.0.3", "hostname": "a_b" }));
    mk(&c, p, json!({ "ip_address": "10.0.0.4", "hostname": "a\\b" }));
    mk(&c, p, json!({ "ip_address": "10.0.0.5", "fqdn": "SRV.Corp.Local", "os_info": "Windows Server" }));
    let s = |q: &str| ips_of(&c, p, &HostFilter { search: Some(q.into()), ..Default::default() });
    assert_eq!(s("a%b"), vec!["10.0.0.1"]);
    assert_eq!(s("a_b"), vec!["10.0.0.3"]);
    assert_eq!(s("a\\b"), vec!["10.0.0.4"]);
    assert_eq!(s("%"), vec!["10.0.0.1"]);
    // case-insensitive over ip, hostname, fqdn, os_info
    assert_eq!(s("srv.corp"), vec!["10.0.0.5"]);
    assert_eq!(s("WINDOWS"), vec!["10.0.0.5"]);
    assert_eq!(s("10.0.0.2"), vec!["10.0.0.2"]);
    // notes are not searched
    c.execute("UPDATE hosts SET notes = 'needle' WHERE ip_address = '10.0.0.1'", []).unwrap();
    assert!(s("needle").is_empty());
}

#[test]
fn like_escape_percent_underscore() {
    // Host part of test_search_like_escape: `a%b` must match only the literal host.
    let c = db();
    let p = seed_project(&c, "P");
    mk(&c, p, json!({ "ip_address": "10.0.0.1", "hostname": "a%b" }));
    mk(&c, p, json!({ "ip_address": "10.0.0.2", "hostname": "axb" }));
    let f = HostFilter { search: Some("a%b".into()), ..Default::default() };
    let (rows, total) = hosts::list(&c, p, &f).unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows[0].host.hostname.as_deref(), Some("a%b"));
    let f = HostFilter { search: Some("a_b".into()), ..Default::default() };
    assert_eq!(hosts::list(&c, p, &f).unwrap().1, 0);
}

#[test]
fn smb_signing_filter() {
    let c = db();
    let p1 = seed_project(&c, "A");
    let p2 = seed_project(&c, "B");
    let a1 = ip(&c, p1, "10.0.0.1");
    let a2 = ip(&c, p1, "10.0.0.2");
    let a3 = ip(&c, p1, "10.0.0.3");
    let a4 = ip(&c, p1, "10.0.0.4");
    let a5 = ip(&c, p1, "10.0.0.5");
    set_extra(&c, a1, r#"{"smb_signing": true}"#);
    set_extra(&c, a2, r#"{"smb_signing": false}"#);
    set_extra(&c, a3, r#"{"smb_signing": "true"}"#);
    soft_delete(&c, a3);
    set_extra(&c, a4, r#"{"smb_signing": "FALSE"}"#);
    set_extra(&c, a5, "{}");
    for (ipa, e) in [("10.9.9.9", r#"{"smb_signing": "true"}"#), ("10.9.9.8", r#"{"smb_signing": "false"}"#), ("10.9.9.7", "{}")] {
        let h = ip(&c, p2, ipa);
        set_extra(&c, h, e);
    }
    let s = |v: &str| ips_of(&c, p1, &HostFilter { smb_signing: Some(v.into()), sort: Some("ip_address".into()), ..Default::default() });
    assert_eq!(s("true"), vec!["10.0.0.1"]);
    assert_eq!(s("false"), vec!["10.0.0.2", "10.0.0.4"]); // "false" is case-insensitive
    assert_eq!(s("unknown"), vec!["10.0.0.5"]);
    // any other value is ignored
    assert_eq!(s("bogus").len(), 4);
}

#[test]
fn filters_os_port_domain_excluded_tags() {
    let c = db();
    let p = seed_project(&c, "P");
    let h1 = mk(&c, p, json!({ "ip_address": "10.0.0.1", "os_info": "Windows 10", "status": "up", "tags": ["smb", "http"], "extra_data": {"domain": "corp.local"} }));
    let h2 = mk(&c, p, json!({ "ip_address": "10.0.0.2", "os_info": "Linux", "tags": ["ssh"], "excluded": true, "extra_data": {"domain": "Corp.Local"} }));
    let h3 = mk(&c, p, json!({ "ip_address": "10.0.0.3", "os_info": "Windows 10 Pro" }));
    add_service(&c, h1, 445, "microsoft-ds", "filtered");
    add_service(&c, h2, 22, "ssh", "open");
    add_service(&c, h3, 445, "smb", "open");
    let run = |f: HostFilter| ips_of(&c, p, &HostFilter { sort: Some("ip_address".into()), ..f });
    let all = HostFilter::default;

    assert_eq!(run(HostFilter { os_info: Some("Windows 10".into()), ..all() }), vec!["10.0.0.1"]); // exact
    assert_eq!(run(HostFilter { port: Some(445), ..all() }), vec!["10.0.0.1", "10.0.0.3"]); // any state
    assert_eq!(run(HostFilter { domain: Some("corp.local".into()), ..all() }), vec!["10.0.0.1"]); // case-sensitive
    assert_eq!(run(HostFilter { excluded: Some(true), ..all() }), vec!["10.0.0.2"]);
    assert_eq!(run(HostFilter { excluded: Some(false), ..all() }), vec!["10.0.0.1", "10.0.0.3"]);
    assert_eq!(run(HostFilter { status: Some("up".into()), ..all() }), vec!["10.0.0.1"]);
    assert_eq!(run(HostFilter { service: Some("SSH".into()), ..all() }), vec!["10.0.0.2"]);
    // tags: host has ANY requested tag
    assert_eq!(run(HostFilter { tag: Some("http".into()), ..all() }), vec!["10.0.0.1"]);
    assert_eq!(run(HostFilter { tags: vec!["ssh".into(), "http".into()], ..all() }), vec!["10.0.0.1", "10.0.0.2"]);
    assert_eq!(run(HostFilter { tag: Some("ssh".into()), tags: vec!["smb".into()], ..all() }), vec!["10.0.0.1", "10.0.0.2"]);
    // filters AND together
    assert_eq!(run(HostFilter { port: Some(445), excluded: Some(false), os_info: Some("Windows 10".into()), ..all() }), vec!["10.0.0.1"]);
    // empty strings are no filter (Python truthiness)
    assert_eq!(run(HostFilter { status: Some(String::new()), search: Some(String::new()), ..all() }).len(), 3);
}

// ---------------------------------------------------------------- sorting

#[test]
fn f22_numeric_ip_sort() {
    let c = db();
    let p = seed_project(&c, "P");
    for a in ["10.0.0.10", "10.0.0.2", "10.0.0.1", "9.1.1.1", "10.0.1.0", "192.168.0.5"] {
        ip(&c, p, a);
    }
    mk(&c, p, json!({ "hostname": "nullip" })); // NULL ip sorts first ascending like SQLite
    mk(&c, p, json!({ "ip_address": "zeta-host" }));
    let asc = ips_of(&c, p, &sorted("ip_address", false));
    assert_eq!(
        asc,
        vec!["nullip", "9.1.1.1", "10.0.0.1", "10.0.0.2", "10.0.0.10", "10.0.1.0", "192.168.0.5", "zeta-host"]
    );
    let desc = ips_of(&c, p, &sorted("ip_address", true));
    let mut rev = asc.clone();
    rev.reverse();
    assert_eq!(desc, rev);
    // paging a numeric sort stays consistent between pages
    let f = HostFilter { sort: Some("ip_address".into()), offset: 3, limit: 2, ..Default::default() };
    assert_eq!(ips_of(&c, p, &f), vec!["10.0.0.2", "10.0.0.10"]);
}

#[test]
fn f22_numeric_ip_sort_host_column_and_ties() {
    let c = db();
    let p = seed_project(&c, "P");
    ip(&c, p, "10.0.0.10");
    ip(&c, p, "10.0.0.2");
    mk(&c, p, json!({ "ip_address": "10.0.0.50", "hostname": "alpha" }));
    // host sort: hostname else ip; IPs numeric
    let got = ips_of(&c, p, &sorted("host", false));
    assert_eq!(got, vec!["10.0.0.2", "10.0.0.10", "10.0.0.50"]);
    // ties (equal os_info) break by id, same direction as the sort
    let q = seed_project(&c, "Q");
    let a = mk(&c, q, json!({ "ip_address": "10.0.0.9", "os_info": "same" }));
    let b = mk(&c, q, json!({ "ip_address": "10.0.0.8", "os_info": "same" }));
    let ids = |desc| hosts::list(&c, q, &sorted("os_info", desc)).unwrap().0.iter().map(|r| r.host.id).collect::<Vec<_>>();
    assert_eq!(ids(false), vec![a, b]);
    assert_eq!(ids(true), vec![b, a]);
}

#[test]
fn sort_other_columns_and_default() {
    let c = db();
    let p = seed_project(&c, "P");
    let a = mk(&c, p, json!({ "ip_address": "10.0.0.1", "os_info": "Linux" }));
    let b = mk(&c, p, json!({ "ip_address": "10.0.0.2", "os_info": "Windows" }));
    let d = mk(&c, p, json!({ "ip_address": "10.0.0.3", "os_info": "BSD" }));
    set_extra(&c, a, r#"{"smb_signing": true}"#);
    set_extra(&c, b, r#"{"smb_signing": false}"#);
    // d: unknown
    assert_eq!(ips_of(&c, p, &sorted("smb_signing", false)), vec!["10.0.0.3", "10.0.0.2", "10.0.0.1"]);
    assert_eq!(ips_of(&c, p, &sorted("os_info", false)), vec!["10.0.0.3", "10.0.0.1", "10.0.0.2"]);
    add_service(&c, b, 1, "x", "open");
    add_service(&c, b, 2, "y", "open");
    add_service(&c, a, 3, "z", "open");
    assert_eq!(ips_of(&c, p, &sorted("service_count", true))[..2], ["10.0.0.2", "10.0.0.1"]);
    let item = seed_item(&c, Some(p), "echo");
    add_exec(&c, item, d, "2026-01-01 00:00:01.000");
    assert_eq!(ips_of(&c, p, &sorted("execution_count", true))[0], "10.0.0.3");
    add_file(&c, a, "S", "f");
    assert_eq!(ips_of(&c, p, &sorted("file_count", true))[0], "10.0.0.1");
    // default: discovered_at newest first; unknown sort column falls back to it
    c.execute("UPDATE hosts SET discovered_at = '2026-01-01 00:00:03.000' WHERE id = ?1", params![a]).unwrap();
    c.execute("UPDATE hosts SET discovered_at = '2026-01-01 00:00:02.000' WHERE id = ?1", params![b]).unwrap();
    c.execute("UPDATE hosts SET discovered_at = '2026-01-01 00:00:01.000' WHERE id = ?1", params![d]).unwrap();
    assert_eq!(ips_of(&c, p, &HostFilter::default()), vec!["10.0.0.1", "10.0.0.2", "10.0.0.3"]);
    assert_eq!(ips_of(&c, p, &sorted("nonsense", false)), vec!["10.0.0.3", "10.0.0.2", "10.0.0.1"]);
    assert_eq!(ips_of(&c, p, &sorted("discovered_at", true)), vec!["10.0.0.1", "10.0.0.2", "10.0.0.3"]);
}

// ---------------------------------------------------------------- create / get / update / delete

#[test]
fn create_duplicate_ip() {
    let c = db();
    let p = seed_project(&c, "P");
    let q = seed_project(&c, "Q");
    let first = ip(&c, p, "10.0.0.1");
    let err = hosts::create(&c, p, &json!({ "ip_address": "10.0.0.1" })).unwrap_err();
    let dup = err.downcast_ref::<DuplicateIp>().expect("typed DuplicateIp");
    assert_eq!(dup.0, "10.0.0.1");
    assert!(err.to_string().contains("10.0.0.1") && err.to_string().contains("already exists"));
    assert_eq!(c.query_row("SELECT COUNT(*) FROM hosts WHERE ip_address='10.0.0.1'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    ip(&c, p, "10.0.0.9");
    // other project, hostnames, NULL ips duplicate freely
    ip(&c, q, "10.0.0.1");
    ip(&c, p, "dc01");
    mk(&c, p, json!({ "hostname": "x" }));
    mk(&c, p, json!({ "hostname": "x" }));
    // a soft-deleted twin does not block (live-only unique index)
    soft_delete(&c, first);
    ip(&c, p, "10.0.0.1");
}

#[test]
fn create_defaults_and_validation() {
    let c = db();
    let p = seed_project(&c, "P");
    let id = mk(&c, p, json!({ "ip_address": "web.example", "os_info": "Unknown" }));
    let h = hosts::get(&c, id).unwrap().host;
    assert_eq!(h.status, "unknown");
    assert_eq!(h.extra_data, json!({}));
    assert_eq!(h.tags, json!([]));
    assert!(!h.excluded);
    assert_eq!(h.ip_address.as_deref(), Some("web.example")); // not validated, stored verbatim
    assert!(hosts::create(&c, p, &json!({ "ip_address": "x".repeat(46) })).is_err());
    assert!(hosts::create(&c, p, &json!({ "hostname": "x".repeat(256) })).is_err());
    assert!(hosts::create(&c, p, &json!({ "tags": "smb" })).is_err());
    assert!(hosts::create(&c, 9999, &json!({ "ip_address": "10.1.1.1" })).is_err()); // no such project
}

#[test]
fn get_host() {
    let c = db();
    let p = seed_project(&c, "P");
    let id = mk(&c, p, json!({ "ip_address": "10.0.0.1", "hostname": "dc01", "tags": ["smb"], "extra_data": {"domain": "corp"} }));
    add_service(&c, id, 80, "http", "open");
    let r = hosts::get(&c, id).unwrap();
    assert_eq!(r.host.hostname.as_deref(), Some("dc01"));
    assert_eq!(r.host.tags, json!(["smb"]));
    assert_eq!(r.services.len(), 1);
    assert_eq!((r.execution_count, r.file_count, r.share_count), (0, 0, 0));
    assert!(hosts::get(&c, id + 100).unwrap_err().to_string().contains("not found"));
}

#[test]
fn update_null_semantics_and_dup_ip() {
    let c = db();
    let p = seed_project(&c, "P");
    let h1 = mk(&c, p, json!({ "ip_address": "10.0.0.1", "status": "up", "hostname": "h", "tags": ["a"], "extra_data": {"k": 1}, "excluded": true }));
    let h2 = ip(&c, p, "10.0.0.2");
    // null on NOT NULL columns is ignored
    hosts::update(&c, h1, &json!({ "status": null, "extra_data": null, "tags": null, "excluded": null, "notes": "n" })).unwrap();
    let h = hosts::get(&c, h1).unwrap().host;
    assert_eq!(h.status, "up");
    assert_eq!(h.extra_data, json!({"k": 1}));
    assert_eq!(h.tags, json!(["a"]));
    assert!(h.excluded);
    assert_eq!(h.notes.as_deref(), Some("n"));
    // nullable columns can be cleared; absent keys untouched
    hosts::update(&c, h1, &json!({ "hostname": null, "notes": null })).unwrap();
    let h = hosts::get(&c, h1).unwrap().host;
    assert_eq!((h.hostname, h.notes, h.ip_address.as_deref()), (None, None, Some("10.0.0.1")));
    // extra_data and tags are replaced whole
    hosts::update(&c, h1, &json!({ "extra_data": {"z": 2}, "tags": ["b", "c"], "excluded": false })).unwrap();
    let h = hosts::get(&c, h1).unwrap().host;
    assert_eq!((h.extra_data, h.tags, h.excluded), (json!({"z": 2}), json!(["b", "c"]), false));
    // duplicate ip rejected, same ip allowed
    let err = hosts::update(&c, h2, &json!({ "ip_address": "10.0.0.1" })).unwrap_err();
    assert!(err.downcast_ref::<DuplicateIp>().is_some());
    hosts::update(&c, h2, &json!({ "ip_address": "10.0.0.2", "notes": "same ip ok" })).unwrap();
    hosts::update(&c, h2, &json!({ "ip_address": "10.0.0.7" })).unwrap();
    // wrong type is an error
    assert!(hosts::update(&c, h2, &json!({ "excluded": "yes" })).is_err());
    assert!(hosts::update(&c, h2, &json!({ "fqdn": "x".repeat(256) })).is_err());
    assert!(hosts::update(&c, 9999, &json!({ "notes": "x" })).is_err());
}

#[test]
fn delete_cascades_and_unlinks() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = ip(&c, p, "10.0.0.1");
    add_service(&c, h, 80, "http", "open");
    add_file(&c, h, "S", "f");
    let item = seed_item(&c, Some(p), "echo");
    let ex = add_exec(&c, item, h, "2026-01-01 00:00:01.000");
    c.execute(
        "INSERT INTO project_variables (project_id, \"key\", value, host_id) VALUES (?1, 'k', '\"v\"', ?2)",
        params![p, h],
    )
    .unwrap();
    c.execute("INSERT INTO findings (project_id, title, host_id) VALUES (?1, 'F', ?2)", params![p, h]).unwrap();
    c.execute("INSERT INTO evidence (project_id, host_id, kind) VALUES (?1, ?2, 'text')", params![p, h]).unwrap();

    hosts::delete(&c, h).unwrap();
    let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(n("SELECT COUNT(*) FROM hosts"), 0); // hard delete
    assert_eq!(n("SELECT COUNT(*) FROM services"), 0);
    assert_eq!(n("SELECT COUNT(*) FROM discovered_files"), 0);
    assert_eq!(n("SELECT COUNT(*) FROM project_variables WHERE host_id IS NOT NULL"), 0);
    assert_eq!(n("SELECT COUNT(*) FROM project_variables"), 0);
    assert_eq!(n(&format!("SELECT COUNT(*) FROM executions WHERE id={ex} AND host_id IS NULL")), 1);
    assert_eq!(n("SELECT COUNT(*) FROM findings WHERE host_id IS NULL"), 1);
    assert_eq!(n("SELECT COUNT(*) FROM evidence WHERE host_id IS NULL"), 1);
    assert!(hosts::delete(&c, h).is_err()); // already gone
}

#[test]
fn bulk_scope() {
    let c = db();
    let p = seed_project(&c, "P");
    let q = seed_project(&c, "Q");
    let a = ip(&c, p, "10.0.0.1");
    let b = ip(&c, q, "10.0.0.2"); // cross-project allowed
    let gone = ip(&c, p, "10.0.0.3");
    soft_delete(&c, gone);
    let n = hosts::set_excluded(&c, &[a, b, gone, 9999], true).unwrap();
    assert_eq!(n, 2);
    assert!(hosts::get(&c, a).unwrap().host.excluded && hosts::get(&c, b).unwrap().host.excluded);
    let excluded_gone: bool = c.query_row("SELECT excluded FROM hosts WHERE id=?1", params![gone], |r| r.get(0)).unwrap();
    assert!(!excluded_gone);
    assert_eq!(hosts::set_excluded(&c, &[a], false).unwrap(), 1);
    assert!(!hosts::get(&c, a).unwrap().host.excluded);
    // none live: not-found error
    assert!(hosts::set_excluded(&c, &[gone, 9999], true).unwrap_err().to_string().contains("No matching hosts"));
    assert!(hosts::set_excluded(&c, &[], true).is_err());
}

#[test]
fn excluded_targets_names_not_just_ips() {
    let c = db();
    let p = seed_project(&c, "P");
    let q = seed_project(&c, "Q");
    mk(&c, p, json!({ "ip_address": "10.0.0.1", "hostname": "dc01", "fqdn": "dc01.corp.local", "excluded": true }));
    mk(&c, p, json!({ "ip_address": "10.0.0.2", "hostname": "kept" }));
    let ghost = mk(&c, p, json!({ "ip_address": "10.0.0.3", "excluded": true }));
    soft_delete(&c, ghost);
    mk(&c, q, json!({ "ip_address": "10.5.5.5", "excluded": true }));
    mk(&c, p, json!({ "hostname": "only-name", "excluded": true }));
    let t = hosts::excluded_targets(&c, p).unwrap();
    assert_eq!(t, vec!["10.0.0.1", "dc01", "dc01.corp.local", "only-name"]);
    assert!(hosts::excluded_targets(&c, 9999).unwrap().is_empty());
}

#[test]
fn add_service_validation() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = ip(&c, p, "10.0.0.1");
    let id = hosts::add_service(&c, h, &json!({ "port": 0 })).unwrap();
    let (proto, state, ssl): (String, String, bool) =
        c.query_row("SELECT protocol, state, ssl FROM services WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((proto.as_str(), state.as_str(), ssl), ("tcp", "open", false));
    hosts::add_service(&c, h, &json!({ "port": 65535, "protocol": "udp", "name": "x", "ssl": true, "extra_data": {"a": 1} })).unwrap();
    // no duplicate check
    hosts::add_service(&c, h, &json!({ "port": 65535, "protocol": "udp" })).unwrap();
    assert_eq!(hosts::get(&c, h).unwrap().services.len(), 3);
    for bad in [json!({ "port": -1 }), json!({ "port": 65536 }), json!({ "port": 1, "protocol": "icmp" }), json!({}), json!({ "port": 1, "name": "n".repeat(101) })] {
        assert!(hosts::add_service(&c, h, &bad).is_err(), "{bad}");
    }
    assert!(hosts::add_service(&c, 9999, &json!({ "port": 1 })).is_err());
}

#[test]
fn timeline_limit_newest_first() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = ip(&c, p, "10.0.0.1");
    let other = ip(&c, p, "10.0.0.2");
    let item = seed_item(&c, Some(p), "echo");
    let e1 = add_exec(&c, item, h, "2026-01-01 00:00:01.000");
    let e2 = add_exec(&c, item, h, "2026-01-01 00:00:03.000");
    let e3 = add_exec(&c, item, h, "2026-01-01 00:00:03.000"); // same created_at: id desc
    add_exec(&c, item, other, "2026-01-01 00:00:09.000");
    let t = hosts::timeline(&c, h, 50).unwrap();
    let ids: Vec<i64> = t.as_array().unwrap().iter().map(|r| r["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![e3, e2, e1]);
    let first = &t[0];
    for k in ["id", "item_id", "status", "version", "started_at", "completed_at"] {
        assert!(first.get(k).is_some(), "{k}");
    }
    assert!(first.get("stdout").is_none());
    assert_eq!(first["status"], "completed");
    assert_eq!(hosts::timeline(&c, h, 2).unwrap().as_array().unwrap().len(), 2);
    assert!(hosts::timeline(&c, h, 0).is_err());
    assert!(hosts::timeline(&c, h, 501).is_err());
    assert!(hosts::timeline(&c, 9999, 5).is_err());
}

#[test]
fn project_host_tags() {
    let c = db();
    let p = seed_project(&c, "P");
    let q = seed_project(&c, "Q");
    mk(&c, p, json!({ "ip_address": "10.0.0.1", "tags": ["smb", "http"] }));
    mk(&c, p, json!({ "ip_address": "10.0.0.2", "tags": ["http", "ssh"] }));
    let ghost = mk(&c, p, json!({ "ip_address": "10.0.0.3", "tags": ["ghost"] }));
    soft_delete(&c, ghost);
    mk(&c, q, json!({ "ip_address": "10.0.0.4", "tags": ["other"] }));
    assert_eq!(hosts::project_tags(&c, p).unwrap(), vec!["http", "smb", "ssh"]);
    assert!(hosts::project_tags(&c, 9999).is_err());
}

#[test]
fn filter_options() {
    let c = db();
    let p = seed_project(&c, "P");
    let a = mk(&c, p, json!({ "ip_address": "10.0.0.1", "os_info": "Windows", "extra_data": {"smb_signing": true, "domain": "corp"} }));
    let b = mk(&c, p, json!({ "ip_address": "10.0.0.2", "os_info": "Linux", "extra_data": {"smb_signing": "false"} }));
    mk(&c, p, json!({ "ip_address": "10.0.0.3", "os_info": "", "extra_data": {"domain": "alpha"} }));
    mk(&c, p, json!({ "ip_address": "10.0.0.4", "os_info": "Windows" }));
    let ghost = mk(&c, p, json!({ "ip_address": "10.0.0.5", "os_info": "Gone", "extra_data": {"domain": "ghost"} }));
    soft_delete(&c, ghost);
    let _ = (a, b);
    let o = hosts::filter_options(&c, p).unwrap();
    assert_eq!(o["os_values"], json!(["Linux", "Windows"]));
    assert_eq!(o["smb_signing_values"], json!(["false", "true", "unknown"]));
    assert_eq!(o["domain_values"], json!(["alpha", "corp"]));
}

// ---------------------------------------------------------------- F24 lookups

#[test]
fn lookups_hide_deleted() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = ip(&c, p, "10.0.0.1");
    add_share(&c, h, "C$", "{}", "{}", true, false);
    soft_delete(&c, h);
    assert!(hosts::get(&c, h).is_err());
    assert!(hosts::update(&c, h, &json!({ "notes": "x" })).is_err());
    assert!(hosts::delete(&c, h).is_err());
    assert!(hosts::add_service(&c, h, &json!({ "port": 1 })).is_err());
    assert!(hosts::timeline(&c, h, 5).is_err());
    assert_eq!(hosts::shares(&c, h).unwrap(), json!({ "shares": [] }));
    assert_eq!(hosts::list(&c, p, &HostFilter::default()).unwrap().1, 0);
}

// ---------------------------------------------------------------- discovery assets and shares

#[test]
fn assets_shape() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = mk(&c, p, json!({ "ip_address": "10.0.0.1", "hostname": "dc01", "tags": ["smb"], "extra_data": {"domain": "corp"} }));
    let bare = mk(&c, p, json!({ "ip_address": "10.0.0.2" }));
    add_service(&c, h, 445, "smb", "open");
    hosts::add_service(&c, h, &json!({ "port": 80, "name": "http", "version": "2.4" })).unwrap();
    hosts::add_service(&c, h, &json!({ "port": 53, "protocol": "udp" })).unwrap();
    add_file(&c, h, "C$", "a");
    let f = HostFilter { sort: Some("ip_address".into()), limit: 1, ..Default::default() };
    let v = hosts::assets(&c, p, &f).unwrap();
    assert_eq!(v["total"], 2);
    assert_eq!(v["page"], 1);
    assert_eq!(v["per_page"], 1);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let it = &items[0];
    for k in [
        "id", "project_id", "ip_address", "hostname", "fqdn", "os_info", "status", "notes", "extra_data", "tags",
        "excluded", "discovered_at", "updated_at", "display_name", "services", "service_count", "execution_count",
        "file_count",
    ] {
        assert!(it.get(k).is_some(), "missing {k}");
    }
    assert!(it.get("deleted_at").is_none());
    assert_eq!(it["id"], h);
    assert_eq!(it["display_name"], "dc01");
    assert_eq!(it["service_count"], 3);
    assert_eq!(it["file_count"], 1);
    assert_eq!(it["extra_data"], json!({"domain": "corp"}));
    let svcs = it["services"].as_array().unwrap();
    assert_eq!(svcs.iter().map(|s| s["port"].as_i64().unwrap()).collect::<Vec<_>>(), vec![53, 80, 445]);
    assert_eq!(svcs[0]["display_name"], "53/udp (unknown)");
    assert_eq!(svcs[1]["display_name"], "80/tcp (http 2.4)");
    for k in ["id", "host_id", "port", "protocol", "name", "version", "product", "state", "banner", "ssl", "extra_data", "discovered_at"] {
        assert!(svcs[0].get(k).is_some(), "service missing {k}");
    }
    // page 2 and the bare host's display name
    let f2 = HostFilter { sort: Some("ip_address".into()), offset: 1, limit: 1, ..Default::default() };
    let v2 = hosts::assets(&c, p, &f2).unwrap();
    assert_eq!(v2["page"], 2);
    assert_eq!(v2["items"][0]["id"], bare);
    assert_eq!(v2["items"][0]["display_name"], "10.0.0.2");
}

#[test]
fn shares_shape() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = ip(&c, p, "10.0.0.1");
    let none = ip(&c, p, "10.0.0.2");
    assert_eq!(hosts::shares(&c, none).unwrap(), json!({ "shares": [] }));

    // no share rows: fall back to distinct share names of file rows
    add_file(&c, h, "Users", "a");
    add_file(&c, h, "Users", "b");
    add_file(&c, h, "Data", "c");
    assert_eq!(
        hosts::shares(&c, h).unwrap(),
        json!({ "shares": [
            { "name": "Data", "access_level": "unknown", "type": "smb" },
            { "name": "Users", "access_level": "unknown", "type": "smb" },
        ] })
    );

    // with share rows
    add_share(&c, h, "Users", r#"{"access_level": "read", "share_type": "smb"}"#, r#"{"comment": "home"}"#, true, false);
    add_share(&c, h, "backup", r#"{"access_level": "read_write", "share_type": "nfs"}"#, "{}", true, true);
    add_share(&c, h, "IPC$", "{}", "{}", false, false);
    let v = hosts::shares(&c, h).unwrap();
    let s = v["shares"].as_array().unwrap();
    assert_eq!(s.len(), 3); // insertion (id) order
    assert_eq!(s[0]["name"], "Users");
    assert_eq!(s[0]["access_level"], "read");
    assert_eq!(s[0]["type"], "smb");
    assert_eq!(s[0]["comment"], "home");
    assert_eq!(s[0]["is_readable"], true);
    assert_eq!(s[0]["is_writable"], false);
    assert_eq!(s[0]["file_count"], 2); // non-share rows of that share
    assert!(s[0]["id"].is_i64() && s[0]["discovered_at"].is_string());
    assert_eq!((s[1]["name"].as_str(), s[1]["access_level"].as_str(), s[1]["type"].as_str()), (Some("backup"), Some("read_write"), Some("nfs")));
    assert_eq!(s[1]["comment"], "");
    assert_eq!(s[1]["is_writable"], true);
    assert_eq!(s[2]["access_level"], "unknown");
    assert_eq!(s[2]["type"], "smb");
    assert_eq!(s[2]["file_count"], 0);
}

#[test]
fn seed_host_helper_rows_are_listed() {
    // rows made with the shared helper behave like created ones
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    assert_eq!(hosts::get(&c, h).unwrap().host.status, "unknown");
}
