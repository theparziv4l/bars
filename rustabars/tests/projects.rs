mod common;

use common::{db, seed_host, seed_item, seed_project, tmp};
use rusqlite::{Connection, params};
use rustabars::db::Paths;
use rustabars::model::ProjectStatus;
use rustabars::projects::{self, NewProject};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn new(name: &str) -> NewProject {
    NewProject { name: name.into(), description: None, scope: Value::Null, status: ProjectStatus::Planning }
}

/// A project whose folder lives under `paths.projects`.
fn project_in(c: &Connection, paths: &Paths, name: &str) -> i64 {
    projects::create(c, paths, &new(name)).unwrap()
}

fn set_excluded(c: &Connection, host_id: i64) {
    c.execute("UPDATE hosts SET excluded = 1 WHERE id = ?1", params![host_id]).unwrap();
}

fn add_service(c: &Connection, host_id: i64, port: i64, name: &str, state: &str) {
    c.execute(
        "INSERT INTO services (host_id, port, name, state) VALUES (?1, ?2, ?3, ?4)",
        params![host_id, port, name, state],
    )
    .unwrap();
}

fn add_execution(c: &Connection, item_id: i64, status: &str, exit_code: Option<i64>, deleted: bool) {
    c.execute(
        "INSERT INTO executions (item_id, status, command, exit_code, deleted_at)
         VALUES (?1, ?2, 'cmd', ?3, CASE WHEN ?4 THEN strftime('%Y-%m-%d %H:%M:%f','now') END)",
        params![item_id, status, exit_code, deleted],
    )
    .unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn create_makes_folder() {
    let c = db();
    let paths = Paths::under(&tmp("create"));
    let id = projects::create(&c, &paths, &new("Client ABC / Pentest")).unwrap();
    let folder = paths.projects.join("Client_ABC_Pentest");
    assert!(folder.is_dir());
    let p = projects::get(&c, id).unwrap();
    assert_eq!(p.name, "Client ABC / Pentest");
    assert_eq!(p.status, ProjectStatus::Planning);
    assert_eq!(p.extra_data["project_path"], folder.to_string_lossy().as_ref());
    assert_eq!(p.scope, json!({"ips": [], "hostnames": [], "fqdns": [], "cidrs": [], "exclusions": []}));
    assert_eq!(projects::project_path(&c, id).unwrap(), folder);
}

#[test]
fn create_stores_scope_with_all_five_keys() {
    let c = db();
    let paths = Paths::under(&tmp("scope"));
    let np = NewProject {
        description: Some("d".into()),
        scope: json!({"ips": ["10.0.0.1"], "cidrs": ["10.0.0.0/24"]}),
        status: ProjectStatus::Active,
        ..new("scoped")
    };
    let p = projects::get(&c, projects::create(&c, &paths, &np).unwrap()).unwrap();
    assert_eq!(
        p.scope,
        json!({"ips": ["10.0.0.1"], "hostnames": [], "fqdns": [], "cidrs": ["10.0.0.0/24"], "exclusions": []})
    );
    assert_eq!(p.status, ProjectStatus::Active);
    assert_eq!(p.description.as_deref(), Some("d"));
}

#[test]
fn folder_name_sanitized() {
    assert_eq!(projects::folder_name("My Client: Q4!"), "My_Client_Q4");
    assert_eq!(projects::folder_name("a--b__c"), "a--b_c");
    assert_eq!(projects::folder_name("  "), "unnamed_project");
    assert_eq!(projects::folder_name("___"), "unnamed_project");
    assert_eq!(projects::folder_name("caf\u{e9}"), "caf");
}

#[test]
fn create_survives_mkdir_failure() {
    let c = db();
    let root = tmp("mkdirfail");
    // A regular file where the projects base dir should be: create_dir_all fails.
    std::fs::write(root.join("projects"), "x").unwrap();
    let paths = Paths::under(&root);
    let id = projects::create(&c, &paths, &new("still created")).unwrap();
    assert_eq!(projects::get(&c, id).unwrap().name, "still created");
}

#[test]
fn create_name_length_rules() {
    let c = db();
    let paths = Paths::under(&tmp("badname"));
    assert!(projects::create(&c, &paths, &new("")).is_err());
    assert!(projects::create(&c, &paths, &new(&"x".repeat(256))).is_err());
    // Not trimmed, whitespace-only is allowed (as Python).
    let id = projects::create(&c, &paths, &new("  ")).unwrap();
    assert_eq!(projects::get(&c, id).unwrap().name, "  ");
    assert_eq!(projects::list(&c).unwrap().len(), 1, "rejected names insert nothing");
}

#[test]
fn same_name_distinct_folders() {
    let c = db();
    let paths = Paths::under(&tmp("samename"));
    let a = project_in(&c, &paths, "Acme Corp");
    let b = project_in(&c, &paths, "Acme Corp");
    let (pa, pb) = (projects::project_path(&c, a).unwrap(), projects::project_path(&c, b).unwrap());
    assert_ne!(pa, pb);
    assert_eq!(pa, paths.projects.join("Acme_Corp"));
    assert_eq!(pb, paths.projects.join(format!("Acme_Corp-{b}")));
    assert!(pa.is_dir() && pb.is_dir());
}

#[test]
fn resolve_path_ignores_unexpanded_dollar() {
    let c = db();
    let paths = Paths::under(&tmp("resolve"));
    let id = project_in(&c, &paths, "Resolve Me");
    let mut p = projects::get(&c, id).unwrap();
    let base = PathBuf::from("/base");
    assert_eq!(projects::resolve_path(&p, &base), paths.projects.join("Resolve_Me"));
    p.extra_data["project_path"] = json!("${HOME}/x");
    assert_eq!(projects::resolve_path(&p, &base), base.join("Resolve_Me"));
    p.extra_data["project_path"] = json!("");
    assert_eq!(projects::resolve_path(&p, &base), base.join("Resolve_Me"));
    p.extra_data = json!({});
    assert_eq!(projects::resolve_path(&p, &base), base.join("Resolve_Me"));
}

#[test]
fn update_null_ignored_extra_merged() {
    let c = db();
    let paths = Paths::under(&tmp("update"));
    let id = project_in(&c, &paths, "Original");
    let before = projects::get(&c, id).unwrap();
    projects::update(&c, id, &json!({"extra_data": {"smb_credentials": {"username": "u"}}})).unwrap();
    projects::update(
        &c,
        id,
        &json!({"name": null, "scope": null, "status": null, "extra_data": null, "description": "desc"}),
    )
    .unwrap();
    let p = projects::get(&c, id).unwrap();
    assert_eq!(p.name, "Original");
    assert_eq!(p.status, ProjectStatus::Planning);
    assert_eq!(p.scope, before.scope);
    assert_eq!(p.description.as_deref(), Some("desc"));
    // Merged: project_path survived, new key added.
    assert_eq!(p.extra_data["project_path"], before.extra_data["project_path"]);
    assert_eq!(p.extra_data["smb_credentials"]["username"], "u");
}

#[test]
fn update_fields_and_nulls() {
    let c = db();
    let paths = Paths::under(&tmp("update2"));
    let id = project_in(&c, &paths, "P");
    projects::update(
        &c,
        id,
        &json!({"description": "d", "start_date": "2026-01-02T00:00:00", "end_date": "2026-02-01T00:00:00",
                "status": "active", "scope": {"ips": ["1.2.3.4"]}}),
    )
    .unwrap();
    let p = projects::get(&c, id).unwrap();
    assert_eq!(p.status, ProjectStatus::Active);
    assert_eq!(p.start_date.as_deref(), Some("2026-01-02T00:00:00"));
    assert_eq!(p.scope["ips"], json!(["1.2.3.4"]));
    // Scope is replaced whole: omitted keys become empty lists.
    projects::update(&c, id, &json!({"scope": {"cidrs": ["10.0.0.0/8"]}})).unwrap();
    let p = projects::get(&c, id).unwrap();
    assert_eq!(p.scope["ips"], json!([]));
    assert_eq!(p.scope["cidrs"], json!(["10.0.0.0/8"]));
    // Explicit null clears description and dates.
    projects::update(&c, id, &json!({"description": null, "start_date": null, "end_date": null})).unwrap();
    let p = projects::get(&c, id).unwrap();
    assert!(p.description.is_none() && p.start_date.is_none() && p.end_date.is_none());
}

#[test]
fn update_rejects_invalid_and_missing() {
    let c = db();
    let id = seed_project(&c, "P");
    assert!(projects::update(&c, id, &json!({"status": "bogus"})).is_err());
    assert!(projects::update(&c, id, &json!({"name": ""})).is_err());
    assert!(projects::update(&c, id, &json!({"name": 5})).is_err());
    assert!(projects::update(&c, 9999, &json!({"name": "x"})).is_err());
    assert_eq!(projects::get(&c, id).unwrap().name, "P");
    // A patch with nothing to change is fine.
    projects::update(&c, id, &json!({})).unwrap();
}

#[test]
fn rename_changes_name_only() {
    let c = db();
    let paths = Paths::under(&tmp("rename"));
    let id = project_in(&c, &paths, "Old Name");
    let path = projects::project_path(&c, id).unwrap();
    projects::rename(&c, id, "New Name").unwrap();
    assert_eq!(projects::get(&c, id).unwrap().name, "New Name");
    assert_eq!(projects::project_path(&c, id).unwrap(), path, "folder is not renamed");
    assert!(projects::rename(&c, id, "").is_err());
    assert!(projects::rename(&c, 9999, "x").is_err());
}

#[test]
fn delete_is_soft_and_hides() {
    let c = db();
    let id = seed_project(&c, "Doomed");
    let host = seed_host(&c, id, "10.0.0.1");
    projects::delete(&c, id).unwrap();
    assert!(projects::get(&c, id).is_err());
    assert!(projects::delete(&c, id).is_err(), "already deleted");
    let (deleted, hosts): (Option<String>, i64) = c
        .query_row(
            "SELECT deleted_at, (SELECT COUNT(*) FROM hosts WHERE id = ?2) FROM projects WHERE id = ?1",
            params![id, host],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(deleted.is_some());
    assert_eq!(hosts, 1, "no cascade");
}

#[test]
fn list_hides_deleted() {
    let c = db();
    let a = seed_project(&c, "A");
    let b = seed_project(&c, "B");
    let gone = seed_project(&c, "Gone");
    projects::delete(&c, gone).unwrap();
    let ids: Vec<i64> = projects::list(&c).unwrap().iter().map(|s| s.project.id).collect();
    assert_eq!(ids, vec![b, a], "newest first, deleted hidden");
}

#[test]
fn list_has_no_cap() {
    let c = db();
    for i in 0..45 {
        seed_project(&c, &format!("p{i}"));
    }
    assert_eq!(projects::list(&c).unwrap().len(), 45);
}

#[test]
fn host_count_includes_excluded() {
    let c = db();
    let id = seed_project(&c, "P");
    let other = seed_project(&c, "Other");
    seed_host(&c, id, "10.0.0.1");
    let excluded = seed_host(&c, id, "10.0.0.2");
    set_excluded(&c, excluded);
    let deleted = seed_host(&c, id, "10.0.0.3");
    c.execute("UPDATE hosts SET deleted_at = datetime('now') WHERE id = ?1", params![deleted]).unwrap();
    seed_host(&c, other, "10.0.0.1");
    let s = projects::list(&c).unwrap();
    assert_eq!(s.iter().find(|s| s.project.id == id).unwrap().host_count, 2);
    assert_eq!(s.iter().find(|s| s.project.id == other).unwrap().host_count, 1);
    assert_eq!(projects::summary(&c, id).unwrap().host_count, 2);
}

#[test]
fn progress_counts_completed_exit0() {
    let c = db();
    let id = seed_project(&c, "P");
    let ok = seed_item(&c, Some(id), "a");
    let ok_twice = seed_item(&c, Some(id), "b");
    let failed_exit = seed_item(&c, Some(id), "c");
    let wrong_status = seed_item(&c, Some(id), "d");
    let deleted_run = seed_item(&c, Some(id), "e");
    let trashed = seed_item(&c, Some(id), "f");
    seed_item(&c, Some(id), "never run");
    seed_item(&c, None, "library template, not counted");
    add_execution(&c, ok, "completed", Some(0), false);
    add_execution(&c, ok_twice, "completed", Some(0), false);
    add_execution(&c, ok_twice, "completed", Some(0), false);
    add_execution(&c, failed_exit, "completed", Some(1), false);
    add_execution(&c, wrong_status, "failed", Some(0), false);
    add_execution(&c, deleted_run, "completed", Some(0), true);
    add_execution(&c, trashed, "completed", Some(0), false);
    c.execute("UPDATE checklist_items SET is_trashed = 1 WHERE id = ?1", params![trashed]).unwrap();
    let s = projects::summary(&c, id).unwrap();
    assert_eq!((s.item_count, s.done_count), (6, 2));
    assert_eq!(s.progress, 33.3);
    assert_eq!(projects::list(&c).unwrap()[0].progress, 33.3);
}

#[test]
fn progress_zero_without_items_and_ties_round_half_even() {
    let c = db();
    let empty = seed_project(&c, "empty");
    assert_eq!(projects::summary(&c, empty).unwrap().progress, 0.0);
    // 1 of 16 = 6.25 exactly; Python round(6.25, 1) == 6.2.
    let id = seed_project(&c, "tie");
    let first = seed_item(&c, Some(id), "x");
    for _ in 0..15 {
        seed_item(&c, Some(id), "x");
    }
    add_execution(&c, first, "completed", Some(0), false);
    assert_eq!(projects::summary(&c, id).unwrap().progress, 6.2);
}

fn export_fixture(c: &Connection, paths: &Paths) -> (i64, [i64; 4]) {
    let id = project_in(c, paths, "Export");
    let h10 = seed_host(c, id, "10.0.0.10");
    let h2 = seed_host(c, id, "10.0.0.2");
    let hx = seed_host(c, id, "10.0.0.99");
    set_excluded(c, hx);
    let gone = seed_host(c, id, "10.0.0.50");
    c.execute("UPDATE hosts SET deleted_at = datetime('now') WHERE id = ?1", params![gone]).unwrap();
    (id, [h10, h2, hx, gone])
}

#[test]
fn export_ips_skips_excluded() {
    let c = db();
    let paths = Paths::under(&tmp("exportips"));
    let (id, [h10, h2, hx, gone]) = export_fixture(&c, &paths);
    let other = seed_project(&c, "Other");
    seed_host(&c, other, "192.168.0.1");
    c.execute("INSERT INTO hosts (project_id) VALUES (?1)", params![id]).unwrap(); // no ip
    let file = projects::project_path(&c, id).unwrap().join("scope/targets.txt");

    let msg = projects::export_ips(&c, id, None).unwrap();
    // Sorted as strings, as Python.
    assert_eq!(read(&file), "10.0.0.10\n10.0.0.2\n");
    assert!(msg.contains("2 IPs") && msg.contains(file.to_str().unwrap()), "{msg}");

    // Excluded and deleted are dropped even when selected explicitly.
    projects::export_ips(&c, id, Some(&[h2, hx, gone])).unwrap();
    assert_eq!(read(&file), "10.0.0.2\n");
    let msg = projects::export_ips(&c, id, Some(&[h10])).unwrap();
    assert_eq!(read(&file), "10.0.0.10\n");
    assert!(msg.contains("1 IP ") && !msg.contains("1 IPs"), "{msg}");

    // Only excluded selected: error, file untouched.
    assert!(projects::export_ips(&c, id, Some(&[hx])).is_err());
    assert_eq!(read(&file), "10.0.0.10\n");
}

#[test]
fn export_ips_empty_list_errors() {
    let c = db();
    let paths = Paths::under(&tmp("exportempty"));
    let (id, _) = export_fixture(&c, &paths);
    let file = projects::project_path(&c, id).unwrap().join("scope/targets.txt");
    assert!(projects::export_ips(&c, id, Some(&[])).is_err());
    assert!(!file.exists(), "nothing written");
    // No hosts at all in scope: also an error.
    let empty = project_in(&c, &paths, "Empty");
    assert!(projects::export_ips(&c, empty, None).is_err());
    assert!(projects::export_ips(&c, 9999, None).is_err());
}

#[test]
fn export_services_files() {
    let c = db();
    let paths = Paths::under(&tmp("exportsvc"));
    let (id, [h10, h2, hx, gone]) = export_fixture(&c, &paths);
    add_service(&c, h10, 443, "HTTPS ", "open");
    add_service(&c, h2, 8443, "https", "open");
    add_service(&c, h2, 80, "https", "open");
    add_service(&c, h2, 22, "ssh", "open");
    add_service(&c, h2, 23, "telnet", "closed");
    add_service(&c, h2, 99, "", "open");
    add_service(&c, h2, 100, "ms-sql-s", "open");
    add_service(&c, hx, 445, "smb", "open");
    add_service(&c, gone, 21, "ftp", "open");
    let dir = projects::project_path(&c, id).unwrap().join("services");

    let msg = projects::export_services(&c, id).unwrap();
    assert_eq!(msg, format!("Exported 3 services to {}", dir.display()));
    assert_eq!(read(&dir.join("https_open_hosts.txt")), "10.0.0.10\n10.0.0.2\n");
    assert_eq!(read(&dir.join("https_open_ports.txt")), "80,443,8443", "numeric sort, no trailing newline");
    assert_eq!(read(&dir.join("ssh_open_hosts.txt")), "10.0.0.2\n");
    assert_eq!(read(&dir.join("ms-sql-s_open_ports.txt")), "100");
    for absent in ["telnet", "smb", "ftp"] {
        assert!(!dir.join(format!("{absent}_open_hosts.txt")).exists(), "{absent}");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 6);
}

#[test]
fn export_services_zero_services_succeeds() {
    let c = db();
    let paths = Paths::under(&tmp("exportnone"));
    let id = project_in(&c, &paths, "Nothing");
    let dir = projects::project_path(&c, id).unwrap().join("services");
    let msg = projects::export_services(&c, id).unwrap();
    assert_eq!(msg, format!("Exported 0 services to {}", dir.display()));
    assert!(dir.is_dir());
}

// ---------------------------------------------------------------- list filter, SMB credentials

fn names(list: &[projects::ProjectSummary]) -> Vec<&str> {
    list.iter().map(|s| s.project.name.as_str()).collect()
}

fn add_named(c: &Connection, name: &str, status: &str) -> i64 {
    c.execute("INSERT INTO projects (name, status) VALUES (?1, ?2)", params![name, status]).unwrap();
    c.last_insert_rowid()
}

#[test]
fn list_filtered_by_status() {
    let c = db();
    add_named(&c, "a", "active");
    add_named(&c, "b", "planning");
    add_named(&c, "c", "active");
    let f = projects::ProjectFilter { status: Some(ProjectStatus::Active), search: None };
    assert_eq!(names(&projects::list_filtered(&c, &f).unwrap()), ["c", "a"]);
    assert_eq!(projects::list_filtered(&c, &projects::ProjectFilter::default()).unwrap().len(), 3);
}

#[test]
fn list_filtered_search_is_case_insensitive_substring() {
    let c = db();
    add_named(&c, "Acme Corp", "active");
    add_named(&c, "Other", "active");
    let f = projects::ProjectFilter { status: None, search: Some("acme".into()) };
    assert_eq!(names(&projects::list_filtered(&c, &f).unwrap()), ["Acme Corp"]);
}

#[test]
fn list_filtered_search_treats_wildcards_literally() {
    let c = db();
    add_named(&c, "100% done", "active");
    add_named(&c, "1000 done", "active");
    add_named(&c, "a_b", "active");
    add_named(&c, "axb", "active");
    add_named(&c, r"c\d", "active");
    add_named(&c, "cd", "active");
    let search = |s: &str| {
        let f = projects::ProjectFilter { status: None, search: Some(s.into()) };
        let mut n: Vec<String> = projects::list_filtered(&c, &f).unwrap().into_iter().map(|s| s.project.name).collect();
        n.sort();
        n
    };
    assert_eq!(search("%"), ["100% done"]);
    assert_eq!(search("_"), ["a_b"]);
    assert_eq!(search(r"\"), [r"c\d"]);
}

#[test]
fn list_filtered_empty_search_and_deleted() {
    let c = db();
    let a = add_named(&c, "a", "active");
    add_named(&c, "b", "active");
    projects::delete(&c, a).unwrap();
    let f = projects::ProjectFilter { status: None, search: Some(String::new()) };
    assert_eq!(names(&projects::list_filtered(&c, &f).unwrap()), ["b"]);
}

#[test]
fn smb_credentials_default_empty() {
    let c = db();
    let id = seed_project(&c, "p");
    assert_eq!(projects::smb_credentials(&c, id).unwrap(), json!({"username": "", "password": "", "domain": ""}));
    assert!(projects::smb_credentials(&c, 999).is_err());
}

#[test]
fn set_smb_credentials_roundtrip_keeps_other_extra_data() {
    let c = db();
    let paths = Paths::under(&tmp("smb"));
    let id = project_in(&c, &paths, "p");
    projects::set_smb_credentials(&c, id, &json!({"username": "u", "password": "pw", "domain": "D", "junk": 1})).unwrap();
    assert_eq!(projects::smb_credentials(&c, id).unwrap(), json!({"username": "u", "password": "pw", "domain": "D"}));
    let extra = projects::get(&c, id).unwrap().extra_data;
    assert!(extra.get("project_path").is_some());
    assert_eq!(extra["smb_credentials"], json!({"username": "u", "password": "pw", "domain": "D"}));
    // Missing keys become empty strings.
    projects::set_smb_credentials(&c, id, &json!({"username": "x"})).unwrap();
    assert_eq!(projects::smb_credentials(&c, id).unwrap(), json!({"username": "x", "password": "", "domain": ""}));
    assert!(projects::set_smb_credentials(&c, 999, &json!({})).is_err());
}

#[test]
fn smb_credentials_feed_the_files_reader() {
    let c = db();
    let id = seed_project(&c, "p");
    projects::set_smb_credentials(&c, id, &json!({"username": "u", "password": "pw", "domain": "D"})).unwrap();
    let host = seed_host(&c, id, "10.0.0.1");
    let creds = rustabars::files::resolve_smb_credentials(&c, host).unwrap();
    assert_eq!((creds.username.as_str(), creds.password.as_str(), creds.domain.as_str()), ("u", "pw", "D"));
}
