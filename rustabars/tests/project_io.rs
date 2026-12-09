//! Project export/import: document round trip, reference remapping, refusal of bad files.

mod common;

use common::{db, seed_project, tmp};
use rusqlite::{Connection, params};
use rustabars::db::Paths;
use rustabars::project_io::{self, FORMAT, VERSION};
use serde_json::{Map, Value, json};

/// Everything a project can hold, built with plain SQL. Returns the project id.
fn build(c: &Connection) -> i64 {
    let pid = seed_project(c, "Alpha");
    c.execute("UPDATE projects SET description = 'desc', scope = '{\"ips\": [\"10.0.0.0/24\"]}'", []).unwrap();
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [pid]).unwrap();
    let parent = c.last_insert_rowid();
    c.execute(
        "INSERT INTO ad_domains (project_id, name, parent_domain_id, trust_type) VALUES (?1, 'child.corp.local', ?2, 'child')",
        params![pid, parent],
    )
    .unwrap();
    let child = c.last_insert_rowid();
    // A soft-deleted domain and host must not travel.
    c.execute("INSERT INTO ad_domains (project_id, name, deleted_at) VALUES (?1, 'gone.local', '2024-01-01 00:00:00')", [pid]).unwrap();
    let h1 = common::seed_host(c, pid, "10.0.0.1");
    let h2 = common::seed_host(c, pid, "10.0.0.2");
    c.execute("INSERT INTO hosts (project_id, ip_address, deleted_at) VALUES (?1, '10.0.0.9', '2024-01-01 00:00:00')", [pid]).unwrap();
    let dead_host = c.last_insert_rowid();
    c.execute("INSERT INTO project_variables (project_id, \"key\", value, host_id) VALUES (?1, 'dead', '\"x\"', ?2)", params![pid, dead_host]).unwrap();
    c.execute("INSERT INTO project_variables (project_id, \"key\", value) VALUES (?1, 'domain', '\"corp\"')", [pid]).unwrap();
    c.execute("INSERT INTO project_variables (project_id, \"key\", value, ad_domain_id) VALUES (?1, 'dc', '\"dc1\"', ?2)", params![pid, child]).unwrap();
    c.execute("INSERT INTO project_variables (project_id, \"key\", value, host_id) VALUES (?1, 'user', '\"bob\"', ?2)", params![pid, h1]).unwrap();
    c.execute("INSERT INTO services (host_id, port, name, ssl) VALUES (?1, 445, 'smb', 0)", [h1]).unwrap();
    c.execute("INSERT INTO services (host_id, port, name, ssl) VALUES (?1, 443, 'https', 1)", [h2]).unwrap();
    // Checklist: one group, two items, plus a trashed item that must not travel.
    c.execute("INSERT INTO checklist_groups (project_id, ad_domain_id, name) VALUES (?1, ?2, 'Recon')", params![pid, parent]).unwrap();
    let group = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template, order_index) VALUES (?1, 'nmap', 'nmap {target}', 0)", [group]).unwrap();
    let i1 = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template, order_index) VALUES (?1, 'smb', 'nxc smb {target}', 1)", [group]).unwrap();
    let i2 = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template, is_trashed) VALUES (?1, 'old', 'true', 1)", [group]).unwrap();
    let trashed = c.last_insert_rowid();
    // Flow with two steps, one completed and one running run.
    c.execute("INSERT INTO flows (project_id, name) VALUES (?1, 'Sweep')", [pid]).unwrap();
    let flow = c.last_insert_rowid();
    for (n, item) in [i1, i2].into_iter().enumerate() {
        c.execute("INSERT INTO flow_steps (flow_id, checklist_item_id, order_index) VALUES (?1, ?2, ?3)", params![flow, item, n as i64]).unwrap();
    }
    c.execute("INSERT INTO flow_executions (id, flow_id, status, host_id) VALUES ('run-done', ?1, 'completed', ?2)", params![flow, h1]).unwrap();
    c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES ('run-live', ?1, 'running')", [flow]).unwrap();
    // Executions.
    let exec = |status: &str, item: i64, host: Option<i64>, used: &str, run: Option<&str>| -> i64 {
        c.execute(
            "INSERT INTO executions (item_id, host_id, status, command, variables_used, flow_execution_id, stdout, exit_code)
             VALUES (?1, ?2, ?3, 'cmd', ?4, ?5, 'out', 0)",
            params![item, host, status, used, run],
        )
        .unwrap();
        c.last_insert_rowid()
    };
    let e1 = exec("completed", i1, Some(h1), "{}", None);
    c.execute("INSERT INTO execution_outputs (execution_id, \"key\", value) VALUES (?1, 'ports', '445')", [e1]).unwrap();
    c.execute("INSERT INTO execution_outputs (execution_id, \"key\", value) VALUES (?1, 'os', 'win')", [e1]).unwrap();
    exec("completed", i2, Some(h1), "{}", Some("run-done"));
    let parent_exec = exec("completed", i1, None, r#"{"is_batch_parent": true}"#, None);
    exec("completed", i1, Some(h2), &format!(r#"{{"parent_execution_id": {parent_exec}, "target": "10.0.0.2"}}"#), None);
    exec("running", i2, Some(h2), "{}", Some("run-live"));
    exec("pending", i2, Some(h2), "{}", None);
    // A run of the trashed item is not exported.
    exec("completed", trashed, None, "{}", None);
    // Shares and files.
    c.execute(
        "INSERT INTO discovered_files (host_id, execution_id, share_name, path, name, local_path, downloaded_at)
         VALUES (?1, ?2, 'C$', '/', 'a.txt', '/tmp/a.txt', '2024-01-01 00:00:00')",
        params![h1, e1],
    )
    .unwrap();
    c.execute("INSERT INTO discovered_files (host_id, share_name, path, name, file_type) VALUES (?1, 'C$', '/', 'dir', 'directory')", [h1]).unwrap();
    pid
}

fn rows<'a>(doc: &'a Value, table: &str) -> &'a Vec<Value> {
    doc[table].as_array().unwrap_or_else(|| panic!("{table} is not a list"))
}

fn project_count(c: &Connection) -> i64 {
    c.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0)).unwrap()
}

/// Drops keys that legitimately differ between two imports of the same data.
fn scrub(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|k, _| k != "id" && !k.ends_with("_id") && !k.ends_with("_at") && k != "variables_used");
            m.values_mut().for_each(scrub);
        }
        Value::Array(a) => a.iter_mut().for_each(scrub),
        _ => {}
    }
}

/// The documented import changes, applied to an export so it can be compared with a re-export.
fn apply_import_rules(doc: &mut Value) {
    for run in doc["flow_executions"].as_array_mut().unwrap() {
        if matches!(run["status"].as_str(), Some("pending" | "running" | "paused")) {
            run["status"] = json!("cancelled");
        }
    }
    for e in doc["executions"].as_array_mut().unwrap() {
        if matches!(e["status"].as_str(), Some("pending" | "running")) {
            e["status"] = json!("cancelled");
        }
    }
    for f in doc["discovered_files"].as_array_mut().unwrap() {
        f["local_path"] = Value::Null;
    }
}

fn setup() -> (Connection, Paths, i64) {
    let c = db();
    let pid = build(&c);
    (c, Paths::under(&tmp("pio")), pid)
}

/// Import refuses while a command is pending or running (see
/// `import_is_refused_while_commands_run_and_creates_nothing`), and the fixture holds such runs,
/// so the tests that are not about that settle them in the target first.
fn settle(c: &Connection) {
    c.execute("UPDATE executions SET status = 'cancelled' WHERE status IN ('pending', 'running')", []).unwrap();
}

fn import(c: &mut Connection, paths: &Paths, doc: &Value) -> anyhow::Result<i64> {
    settle(c);
    project_io::import(c, paths, doc).map(|r| r.project_id)
}

fn import_file(c: &mut Connection, paths: &Paths, file: &std::path::Path) -> anyhow::Result<i64> {
    settle(c);
    project_io::import_file(c, paths, file).map(|r| r.project_id)
}

fn no_project_folders(paths: &Paths) -> bool {
    !paths.projects.exists() || std::fs::read_dir(&paths.projects).unwrap().next().is_none()
}

#[test]
fn export_has_documented_shape_and_only_live_rows() {
    let (c, _, pid) = setup();
    let doc = project_io::export(&c, pid).unwrap();
    assert_eq!(doc["format"], FORMAT);
    assert_eq!(doc["version"], VERSION);
    assert!(doc["exported_at"].is_string());
    assert_eq!(doc["project"]["name"], "Alpha");
    assert_eq!(rows(&doc, "ad_domains").len(), 2);
    assert_eq!(rows(&doc, "hosts").len(), 2);
    assert_eq!(rows(&doc, "services").len(), 2);
    assert_eq!(rows(&doc, "project_variables").len(), 3, "dead host's variable stays out");
    assert_eq!(rows(&doc, "checklist_groups").len(), 1);
    assert_eq!(rows(&doc, "checklist_items").len(), 2, "trashed item stays out");
    assert_eq!(rows(&doc, "flows").len(), 1);
    assert_eq!(rows(&doc, "flow_steps").len(), 2);
    assert_eq!(rows(&doc, "flow_executions").len(), 2);
    assert_eq!(rows(&doc, "executions").len(), 6, "run of the trashed item stays out");
    assert_eq!(rows(&doc, "execution_outputs").len(), 2);
    assert_eq!(rows(&doc, "discovered_files").len(), 2);
    assert!(!doc.to_string().contains("alerts_triggered"));
    assert!(doc.get("findings").is_none() && doc.get("evidence").is_none());
}

#[test]
fn export_of_missing_project_fails() {
    let c = db();
    assert!(project_io::export(&c, 99).is_err());
}

#[test]
fn roundtrip_export_import_export_is_stable() {
    let (mut c, paths, pid) = setup();
    let mut a = project_io::export(&c, pid).unwrap();
    let new = import(&mut c, &paths, &a).unwrap();
    assert_ne!(new, pid);
    let mut b = project_io::export(&c, new).unwrap();

    apply_import_rules(&mut a);
    for d in [&mut a, &mut b] {
        for key in ["format", "version", "exported_at"] {
            d.as_object_mut().unwrap().remove(key);
        }
        for key in ["name", "extra_data"] {
            d["project"].as_object_mut().unwrap().remove(key);
        }
        scrub(d);
    }
    assert_eq!(a, b);
}

#[test]
fn import_remaps_references() {
    let (mut c, paths, pid) = setup();
    settle(&c); // the source must not change during the import, so settle it before exporting
    let doc = project_io::export(&c, pid).unwrap();
    let new = import(&mut c, &paths, &doc).unwrap();
    let count = |sql: &str| -> i64 { c.query_row(sql, [new], |r| r.get(0)).unwrap() };

    // Steps point at the imported items, not the source's.
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM flow_steps s JOIN flows f ON f.id = s.flow_id
             JOIN checklist_items i ON i.id = s.checklist_item_id JOIN checklist_groups g ON g.id = i.group_id
             WHERE f.project_id = ?1 AND g.project_id = ?1"
        ),
        2
    );
    // Executions point at imported items and hosts.
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM executions e JOIN checklist_items i ON i.id = e.item_id
             JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1"
        ),
        6
    );
    assert_eq!(count("SELECT COUNT(*) FROM executions e JOIN hosts h ON h.id = e.host_id WHERE h.project_id = ?1"), 5);
    // Domain parent, domain-scoped group, host and domain variables.
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM ad_domains c JOIN ad_domains p ON p.id = c.parent_domain_id
             WHERE c.project_id = ?1 AND p.project_id = ?1 AND p.name = 'corp.local' AND c.name = 'child.corp.local'"
        ),
        1
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM checklist_groups g JOIN ad_domains d ON d.id = g.ad_domain_id WHERE g.project_id = ?1 AND d.project_id = ?1"),
        1
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM project_variables v JOIN hosts h ON h.id = v.host_id
             WHERE v.project_id = ?1 AND h.project_id = ?1 AND v.\"key\" = 'user'"
        ),
        1
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM project_variables v JOIN ad_domains d ON d.id = v.ad_domain_id
             WHERE v.project_id = ?1 AND d.project_id = ?1 AND v.\"key\" = 'dc'"
        ),
        1
    );
    // Services, outputs and files follow their imported parents.
    assert_eq!(count("SELECT COUNT(*) FROM services s JOIN hosts h ON h.id = s.host_id WHERE h.project_id = ?1"), 2);
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM execution_outputs o JOIN executions e ON e.id = o.execution_id
             JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1"
        ),
        2
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM discovered_files f JOIN hosts h ON h.id = f.host_id
             WHERE h.project_id = ?1 AND f.local_path IS NULL AND f.downloaded_at IS NULL"
        ),
        2
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM discovered_files f JOIN executions e ON e.id = f.execution_id
             JOIN hosts h ON h.id = f.host_id WHERE h.project_id = ?1"
        ),
        1
    );

    // Flow run uuids are fresh and the step runs point at them.
    let strings = |sql: &str| -> Vec<String> {
        c.prepare(sql).unwrap().query_map([new], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    };
    let runs = strings("SELECT r.id FROM flow_executions r JOIN flows f ON f.id = r.flow_id WHERE f.project_id = ?1");
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|id| id != "run-done" && id != "run-live" && id.len() == 32), "{runs:?}");
    let tagged = strings(
        "SELECT e.flow_execution_id FROM executions e JOIN checklist_items i ON i.id = e.item_id
         JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1 AND e.flow_execution_id IS NOT NULL",
    );
    assert_eq!(tagged.len(), 2);
    assert!(tagged.iter().all(|t| runs.contains(t)), "{tagged:?} vs {runs:?}");

    // The batch child points at the imported batch parent.
    let (child_used, parent_id): (String, i64) = c
        .query_row(
            "SELECT k.variables_used, p.id FROM executions k, executions p
             WHERE json_extract(k.variables_used, '$.parent_execution_id') IS NOT NULL
               AND json_extract(p.variables_used, '$.is_batch_parent') = 1
               AND k.item_id IN (SELECT i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1)
               AND p.item_id = k.item_id",
            [new],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let used: Value = serde_json::from_str(&child_used).unwrap();
    assert_eq!(used["parent_execution_id"], json!(parent_id));
    assert_eq!(used["target"], "10.0.0.2");

    // The source is untouched.
    assert_eq!(project_io::export(&c, pid).unwrap()["executions"], doc["executions"]);
}

#[test]
fn import_creates_project_folder_and_path() {
    let (mut c, paths, pid) = setup();
    let doc = project_io::export(&c, pid).unwrap();
    let new = import(&mut c, &paths, &doc).unwrap();
    let extra: String = c.query_row("SELECT extra_data FROM projects WHERE id = ?1", [new], |r| r.get(0)).unwrap();
    let extra: Value = serde_json::from_str(&extra).unwrap();
    let path = std::path::PathBuf::from(extra["project_path"].as_str().unwrap());
    assert!(path.starts_with(&paths.projects));
    assert!(path.is_dir());
}

#[test]
fn import_twice_succeeds_with_suffix() {
    let (mut c, paths, pid) = setup();
    let doc = project_io::export(&c, pid).unwrap();
    let first = import(&mut c, &paths, &doc).unwrap();
    let second = import(&mut c, &paths, &doc).unwrap();
    let name = |id: i64| -> String { c.query_row("SELECT name FROM projects WHERE id = ?1", [id], |r| r.get(0)).unwrap() };
    assert_eq!(name(first), "Alpha (imported)");
    assert_eq!(name(second), "Alpha (imported 2)");
    assert_eq!(project_count(&c), 3);
    let runs: i64 = c.query_row("SELECT COUNT(DISTINCT id) FROM flow_executions", [], |r| r.get(0)).unwrap();
    assert_eq!(runs, 6);
}

#[test]
fn running_runs_become_cancelled() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    doc["flow_executions"].as_array_mut().unwrap()[0]["status"] = json!("paused");
    let new = import(&mut c, &paths, &doc).unwrap();
    let count = |sql: &str| -> i64 { c.query_row(sql, [new], |r| r.get(0)).unwrap() };
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM flow_executions r JOIN flows f ON f.id = r.flow_id
             WHERE f.project_id = ?1 AND r.status IN ('pending', 'running', 'paused')"
        ),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM flow_executions r JOIN flows f ON f.id = r.flow_id WHERE f.project_id = ?1 AND r.status = 'cancelled'"),
        2
    );
    let open = "SELECT COUNT(*) FROM executions e JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id
                WHERE g.project_id = ?1 AND e.status";
    assert_eq!(count(&format!("{open} IN ('pending', 'running')")), 0);
    assert_eq!(count(&format!("{open} = 'cancelled'")), 2);
}

#[test]
fn bad_format_or_version_is_refused_and_leaves_nothing() {
    let (mut c, paths, pid) = setup();
    let doc = project_io::export(&c, pid).unwrap();
    let before = project_count(&c);

    let mut bad = doc.clone();
    bad["format"] = json!("something-else");
    let e = import(&mut c, &paths, &bad).unwrap_err();
    assert!(format!("{e:#}").contains("something-else"), "{e:#}");

    let mut bad = doc.clone();
    bad["version"] = json!(99);
    let e = import(&mut c, &paths, &bad).unwrap_err();
    assert!(format!("{e:#}").contains("99"), "{e:#}");

    assert!(import(&mut c, &paths, &json!([])).is_err());
    assert_eq!(project_count(&c), before);
    assert!(no_project_folders(&paths));
}

#[test]
fn failure_midway_rolls_back_and_leaves_no_folder() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    // A step that points at an item the file does not contain.
    doc["flow_steps"].as_array_mut().unwrap()[0]["checklist_item_id"] = json!(424242);
    let before = project_count(&c);
    assert!(import(&mut c, &paths, &doc).is_err());
    assert_eq!(project_count(&c), before);
    let hosts: i64 = c.query_row("SELECT COUNT(*) FROM hosts", [], |r| r.get(0)).unwrap();
    assert_eq!(hosts, 3, "only the source's hosts remain");
    assert!(no_project_folders(&paths));
    assert!(c.is_autocommit());
}

#[test]
fn unknown_columns_are_ignored_and_missing_ones_default() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    for h in doc["hosts"].as_array_mut().unwrap() {
        let h: &mut Map<String, Value> = h.as_object_mut().unwrap();
        h.insert("from_the_future".into(), json!("x"));
        h.remove("status");
        h.remove("tags");
    }
    doc["from_the_future"] = json!([{"id": 1}]);
    let new = import(&mut c, &paths, &doc).unwrap();
    let (status, tags): (String, String) =
        c.query_row("SELECT status, tags FROM hosts WHERE project_id = ?1 LIMIT 1", [new], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((status.as_str(), tags.as_str()), ("unknown", "[]"));
}

#[test]
fn export_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (mut c, paths, pid) = setup();
    let dir = tmp("pio-file");
    let file = dir.join(project_io::default_file_name("Alpha", "2026-12-09"));
    project_io::export_to_file(&c, pid, &file).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    // Overwriting keeps it private and leaves no temp file.
    project_io::export_to_file(&c, pid, &file).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert!(std::fs::read_to_string(&file).unwrap().contains("\n  "), "pretty printed");
    let new = import_file(&mut c, &paths, &file).unwrap();
    assert_ne!(new, pid);
}

#[test]
fn import_file_rejects_garbage() {
    let (mut c, paths, _) = setup();
    let dir = tmp("pio-garbage");
    let file = dir.join("x.json");
    std::fs::write(&file, "not json").unwrap();
    assert!(import_file(&mut c, &paths, &file).is_err());
    assert!(import_file(&mut c, &paths, &dir.join("missing.json")).is_err());
}

#[test]
fn child_domain_listed_before_its_parent_still_links() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    doc["ad_domains"].as_array_mut().unwrap().reverse();
    let new = import(&mut c, &paths, &doc).unwrap();
    let linked: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM ad_domains c JOIN ad_domains p ON p.id = c.parent_domain_id
             WHERE c.project_id = ?1 AND p.project_id = ?1 AND p.name = 'corp.local'",
            [new],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, 1);
}

/// A database still at schema v1 (findings, evidence, `alerts_triggered`).
fn v1_db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.pragma_update(None, "foreign_keys", "ON").unwrap();
    c.execute_batch(include_str!("fixtures/schema_v1.sql")).unwrap();
    c
}

#[test]
fn works_on_v1_schema_and_files_cross_schemas() {
    let c1 = v1_db();
    let pid = build(&c1);
    c1.execute("UPDATE executions SET alerts_triggered = '[1]'", []).unwrap();
    let doc = project_io::export(&c1, pid).unwrap();
    assert!(!doc.to_string().contains("alerts_triggered"));
    let mut c1 = c1;
    let paths = Paths::under(&tmp("pio-v1"));
    import(&mut c1, &paths, &doc).unwrap();
    // A v1 file (with the extra column) loads into the current schema, and the reverse.
    let mut old = doc.clone();
    old["executions"].as_array_mut().unwrap()[0]["alerts_triggered"] = json!("[]");
    let mut c2 = db();
    import(&mut c2, &paths, &old).unwrap();
    let id = import(&mut c2, &paths, &doc).unwrap();
    let back = project_io::export(&c2, id).unwrap();
    assert_eq!(back["executions"].as_array().unwrap().len(), 6);
    assert!(!back.to_string().contains("alerts_triggered"));
    import(&mut c1, &paths, &back).unwrap();
}

/// A file whose group and flow rows have no `project_id` and claim to be default templates.
fn planted(doc: &mut Value) {
    for t in ["checklist_groups", "flows"] {
        for row in doc[t].as_array_mut().unwrap() {
            let row = row.as_object_mut().unwrap();
            row.remove("project_id");
            row.insert("is_template".into(), json!(1));
            row.insert("is_default_import".into(), json!(1));
        }
    }
}

fn library_rows(c: &Connection) -> (i64, i64, i64) {
    let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    (
        n("SELECT COUNT(*) FROM checklist_groups WHERE project_id IS NULL"),
        n("SELECT COUNT(*) FROM flows WHERE project_id IS NULL"),
        n("SELECT COUNT(*) FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id IS NULL"),
    )
}

#[test]
fn rows_without_project_id_cannot_plant_library_templates() {
    use rustabars::model::ProjectStatus;
    use rustabars::projects::NewProject;
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    planted(&mut doc);
    let before = library_rows(&c);
    let new = import(&mut c, &paths, &doc).unwrap();
    assert_eq!(library_rows(&c), before, "import added library rows");
    // The planted rows belong to the new project and are not templates.
    let own: i64 = c
        .query_row(
            "SELECT (SELECT COUNT(*) FROM checklist_groups WHERE project_id = ?1 AND is_template = 0 AND is_default_import = 0)
                  + (SELECT COUNT(*) FROM flows WHERE project_id = ?1 AND is_template = 0 AND is_default_import = 0)",
            [new],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(own, 2);
    // A project created later gets nothing from the file.
    let other = rustabars::project_setup::create_project(
        &mut c,
        &paths,
        &NewProject { name: "Other".into(), description: None, scope: Value::Null, status: ProjectStatus::Planning },
        &[],
    )
    .unwrap();
    let got: i64 = c.query_row("SELECT COUNT(*) FROM checklist_groups WHERE project_id = ?1 AND name = 'Recon'", [other], |r| r.get(0)).unwrap();
    assert_eq!(got, 0);
    let got: i64 = c.query_row("SELECT COUNT(*) FROM flows WHERE project_id = ?1 AND name = 'Sweep'", [other], |r| r.get(0)).unwrap();
    assert_eq!(got, 0);
}

#[test]
fn project_id_is_forced_even_when_the_file_names_another_project() {
    let (mut c, paths, pid) = setup();
    let other = seed_project(&c, "Victim");
    let mut doc = project_io::export(&c, pid).unwrap();
    for t in ["ad_domains", "hosts", "checklist_groups", "flows", "project_variables"] {
        for row in doc[t].as_array_mut().unwrap() {
            row["project_id"] = json!(other);
        }
    }
    let new = import(&mut c, &paths, &doc).unwrap();
    let on_victim: i64 = c
        .query_row(
            "SELECT (SELECT COUNT(*) FROM hosts WHERE project_id = ?1) + (SELECT COUNT(*) FROM checklist_groups WHERE project_id = ?1)
                  + (SELECT COUNT(*) FROM flows WHERE project_id = ?1) + (SELECT COUNT(*) FROM project_variables WHERE project_id = ?1)
                  + (SELECT COUNT(*) FROM ad_domains WHERE project_id = ?1)",
            [other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(on_victim, 0);
    let hosts: i64 = c.query_row("SELECT COUNT(*) FROM hosts WHERE project_id = ?1", [new], |r| r.get(0)).unwrap();
    assert_eq!(hosts, 2);
}

#[test]
fn export_does_not_leak_the_project_folder() {
    let (c, _, pid) = setup();
    c.execute("UPDATE projects SET extra_data = ?1", [r#"{"project_path": "/home/someone/Pentests/Alpha", "note": "kept"}"#]).unwrap();
    let doc = project_io::export(&c, pid).unwrap();
    assert!(!doc.to_string().contains("/home/someone"), "{doc}");
    assert!(doc["project"]["extra_data"].as_str().unwrap().contains("kept"));
}

#[test]
fn export_does_not_leak_download_paths() {
    let (c, paths, pid) = setup();
    let local = paths.projects.join("Alpha/downloads/10.0.0.1/secret.txt");
    c.execute("UPDATE discovered_files SET local_path = ?1, downloaded_at = '2024-02-02 00:00:00' WHERE name = 'a.txt'", [local.to_string_lossy()])
        .unwrap();
    let doc = project_io::export(&c, pid).unwrap();
    let text = doc.to_string();
    assert!(!text.contains(&*paths.projects.to_string_lossy()), "{text}");
    assert!(!text.contains("secret.txt"));
    assert!(rows(&doc, "discovered_files").iter().all(|f| f["local_path"].is_null() && f["downloaded_at"].is_null()));
}

/// Domains created a, x (child of a), corp, then a re-parented under corp: the file lists
/// a -> corp, x -> a, corp, so a parent is listed before the row it waits for.
#[test]
fn three_level_domain_chain_keeps_links_whatever_the_file_order() {
    let c = db();
    let pid = seed_project(&c, "Chain");
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'a.corp.local')", [pid]).unwrap();
    let a = c.last_insert_rowid();
    c.execute("INSERT INTO ad_domains (project_id, name, parent_domain_id) VALUES (?1, 'x.a.corp.local', ?2)", params![pid, a]).unwrap();
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [pid]).unwrap();
    let corp = c.last_insert_rowid();
    c.execute("UPDATE ad_domains SET parent_domain_id = ?1 WHERE id = ?2", params![corp, a]).unwrap();
    let mut c = c;
    let paths = Paths::under(&tmp("pio-chain"));
    let doc = project_io::export(&c, pid).unwrap();
    let new = import(&mut c, &paths, &doc).unwrap();
    let parent_of = |name: &str| -> Option<String> {
        c.query_row(
            "SELECT p.name FROM ad_domains d LEFT JOIN ad_domains p ON p.id = d.parent_domain_id WHERE d.project_id = ?1 AND d.name = ?2",
            params![new, name],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(parent_of("x.a.corp.local").as_deref(), Some("a.corp.local"));
    assert_eq!(parent_of("a.corp.local").as_deref(), Some("corp.local"));
    assert_eq!(parent_of("corp.local"), None);
}

/// Executions e1 (child of e3), e2 (child of e1), e3 in that file order.
fn exec_chain_doc(c: &Connection, pid: i64, parents: [Option<i64>; 3]) -> Value {
    let mut doc = project_io::export(c, pid).unwrap();
    let template = doc["executions"][0].clone();
    let rows: Vec<Value> = (1..=3)
        .map(|i| {
            let mut e = template.clone();
            e["id"] = json!(i);
            e["command"] = json!(format!("e{i}"));
            e["flow_execution_id"] = Value::Null;
            e["variables_used"] = json!(match parents[i as usize - 1] {
                Some(p) => json!({"parent_execution_id": p}).to_string(),
                None => "{}".to_string(),
            });
            e
        })
        .collect();
    doc["executions"] = json!(rows);
    doc["execution_outputs"] = json!([]);
    doc["discovered_files"] = json!([]);
    doc
}

#[test]
fn execution_chain_keeps_links_whatever_the_file_order() {
    let (mut c, paths, pid) = setup();
    let doc = exec_chain_doc(&c, pid, [Some(3), Some(1), None]);
    let new = import(&mut c, &paths, &doc).unwrap();
    let parent_cmd = |cmd: &str| -> Option<String> {
        c.query_row(
            "SELECT p.command FROM executions e LEFT JOIN executions p ON p.id = json_extract(e.variables_used, '$.parent_execution_id')
             WHERE e.command = ?2 AND e.item_id IN (SELECT i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1)",
            params![new, cmd],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(parent_cmd("e2").as_deref(), Some("e1"));
    assert_eq!(parent_cmd("e1").as_deref(), Some("e3"));
    assert_eq!(parent_cmd("e3"), None);
}

#[test]
fn parent_cycles_are_refused() {
    let (mut c, paths, pid) = setup();
    let before = project_count(&c);
    let doc = exec_chain_doc(&c, pid, [Some(2), Some(1), None]);
    let e = import(&mut c, &paths, &doc).unwrap_err();
    assert!(format!("{e:#}").contains("cycle"), "{e:#}");
    let doc = exec_chain_doc(&c, pid, [Some(1), None, None]);
    assert!(import(&mut c, &paths, &doc).is_err(), "a row that is its own parent");
    let mut doc = project_io::export(&c, pid).unwrap();
    let domains = doc["ad_domains"].as_array_mut().unwrap();
    let (a, b) = (domains[0]["id"].clone(), domains[1]["id"].clone());
    domains[0]["parent_domain_id"] = b;
    domains[1]["parent_domain_id"] = a;
    let e = import(&mut c, &paths, &doc).unwrap_err();
    assert!(format!("{e:#}").contains("cycle"), "{e:#}");
    assert_eq!(project_count(&c), before);
    assert!(no_project_folders(&paths));
}

#[test]
fn unresolved_variable_scope_refuses_the_import() {
    let (mut c, paths, pid) = setup();
    let before = project_count(&c);
    for (col, key) in [("host_id", "user"), ("ad_domain_id", "dc")] {
        let mut doc = project_io::export(&c, pid).unwrap();
        for row in doc["project_variables"].as_array_mut().unwrap() {
            if row["key"] == key {
                row[col] = json!(987654);
            }
        }
        let e = import(&mut c, &paths, &doc).unwrap_err();
        assert!(format!("{e:#}").contains(key), "{e:#}");
    }
    assert_eq!(project_count(&c), before);
}

#[test]
fn export_inside_an_open_transaction_and_afterwards_autocommit() {
    let (c, _, pid) = setup();
    project_io::export(&c, pid).unwrap();
    assert!(c.is_autocommit());
    c.execute_batch("BEGIN").unwrap();
    project_io::export(&c, pid).unwrap();
    assert!(!c.is_autocommit(), "caller's transaction is left alone");
    c.execute_batch("ROLLBACK").unwrap();
    assert!(project_io::export(&c, 9999).is_err());
    assert!(c.is_autocommit(), "a failed export ends its own transaction");
}

#[test]
fn long_reversed_dependency_chain_imports_fast() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    let template = doc["executions"][0].clone();
    let n = 3000;
    let mut chain: Vec<Value> = (1..=n)
        .map(|i| {
            let mut e = template.clone();
            e["id"] = json!(i);
            e["variables_used"] = json!(if i == 1 { "{}".to_string() } else { json!({"parent_execution_id": i - 1}).to_string() });
            e["flow_execution_id"] = Value::Null;
            e
        })
        .collect();
    chain.reverse();
    doc["executions"] = json!(chain);
    doc["execution_outputs"] = json!([]);
    doc["discovered_files"] = json!([]);
    let t = std::time::Instant::now();
    let new = import(&mut c, &paths, &doc).unwrap();
    assert!(t.elapsed().as_secs_f64() < 2.0, "took {:?}", t.elapsed());
    let linked: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM executions e JOIN executions p ON p.id = json_extract(e.variables_used, '$.parent_execution_id')
             WHERE e.item_id IN (SELECT i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1)",
            [new],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, n - 1);
}

#[test]
fn default_file_name_sanitizes() {
    assert_eq!(project_io::default_file_name("Acme Corp / Q3", "2026-12-09"), "Acme_Corp___Q3_2026-12-09.rustabars.json");
    assert_eq!(project_io::default_file_name("a.b-c_d", "2026-01-02"), "a.b-c_d_2026-01-02.rustabars.json");
}

#[test]
fn import_is_refused_while_commands_run_and_creates_nothing() {
    let (mut c, paths, pid) = setup();
    let doc = project_io::export(&c, pid).unwrap();
    let before = project_count(&c);
    // The fixture holds one running and one pending command.
    let e = project_io::import(&mut c, &paths, &doc).unwrap_err();
    assert!(format!("{e:#}").contains("Finish or stop the 2 running commands before importing a project"), "{e:#}");
    assert_eq!(project_count(&c), before);
    assert!(no_project_folders(&paths));
    assert!(c.is_autocommit());
    let file = tmp("pio-busy").join("x.json");
    std::fs::write(&file, doc.to_string()).unwrap();
    let e = project_io::import_file(&mut c, &paths, &file).unwrap_err();
    assert!(format!("{e:#}").contains("before importing a project"), "{e:#}");
    assert_eq!(project_count(&c), before);
    // Settled, it goes through.
    settle(&c);
    let report = project_io::import(&mut c, &paths, &doc).unwrap();
    assert_eq!(report.project_name, "Alpha (imported)");
    assert!(report.warnings.is_empty());
}

/// A project whose flow runs a library item (Lib / scan), a trashed project item (old) and a live
/// one. Each has a run with a parsed output. Returns the project id.
fn build_library_flow(c: &Connection) -> i64 {
    let pid = seed_project(c, "Beta");
    let lib_item = add_library(c, "Lib", "scan");
    c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'Mine')", [pid]).unwrap();
    let g = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template, is_trashed) VALUES (?1, 'old', 'true', 1)", [g]).unwrap();
    let trashed = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'live', 'true')", [g]).unwrap();
    let live = c.last_insert_rowid();
    c.execute("INSERT INTO flows (project_id, name) VALUES (?1, 'F')", [pid]).unwrap();
    let flow = c.last_insert_rowid();
    for (n, item) in [lib_item, trashed, live].into_iter().enumerate() {
        c.execute("INSERT INTO flow_steps (flow_id, checklist_item_id, order_index) VALUES (?1, ?2, ?3)", params![flow, item, n as i64]).unwrap();
    }
    c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES ('run1', ?1, 'completed')", [flow]).unwrap();
    for item in [lib_item, trashed, live] {
        c.execute("INSERT INTO executions (item_id, status, command, flow_execution_id, stdout) VALUES (?1, 'completed', 'cmd', 'run1', 'out')", [item])
            .unwrap();
        c.execute("INSERT INTO execution_outputs (execution_id, \"key\", value) VALUES (?1, 'k', 'v')", [c.last_insert_rowid()]).unwrap();
    }
    // A run of the library item by another project's flow is not this project's.
    let other = seed_project(c, "Other");
    c.execute("INSERT INTO flows (project_id, name) VALUES (?1, 'G')", [other]).unwrap();
    let other_flow = c.last_insert_rowid();
    c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES ('run2', ?1, 'completed')", [other_flow]).unwrap();
    c.execute("INSERT INTO executions (item_id, status, command, flow_execution_id) VALUES (?1, 'completed', 'cmd', 'run2')", [lib_item]).unwrap();
    pid
}

/// A live library group and item; returns the item id.
fn add_library(c: &Connection, group: &str, item: &str) -> i64 {
    c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (NULL, ?1, 1)", [group]).unwrap();
    let g = c.last_insert_rowid();
    c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, ?2, 'x')", params![g, item]).unwrap();
    c.last_insert_rowid()
}

/// `SELECT COUNT(*)`-style query with one `?1` parameter.
fn one(c: &Connection, sql: &str, id: i64) -> i64 {
    c.query_row(sql, [id], |r| r.get(0)).unwrap()
}

const PROJECT_STEPS: &str = "SELECT COUNT(*) FROM flow_steps s JOIN flows f ON f.id = s.flow_id WHERE f.project_id = ?1";
const PROJECT_RUNS: &str = "SELECT COUNT(*) FROM executions e JOIN checklist_items i ON i.id = e.item_id
                            JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1";

#[test]
fn export_references_library_items_and_keeps_trashed_ones() {
    let c = db();
    let pid = build_library_flow(&c);
    let doc = project_io::export(&c, pid).unwrap();
    let names: Vec<&str> = rows(&doc, "checklist_items").iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["old", "live"], "the library item is not copied");
    assert_eq!(rows(&doc, "checklist_items")[0]["is_trashed"], 1);
    assert_eq!(rows(&doc, "checklist_groups").len(), 1, "only the project's own group");
    assert_eq!(rows(&doc, "flow_steps").len(), 3);
    assert_eq!(rows(&doc, "executions").len(), 3, "the other project's run of the library item stays out");
    assert_eq!(rows(&doc, "execution_outputs").len(), 3);
    let refs = rows(&doc, "library_item_refs");
    assert_eq!(refs.len(), 1);
    assert_eq!((refs[0]["group_name"].as_str(), refs[0]["item_name"].as_str()), (Some("Lib"), Some("scan")));
}

#[test]
fn library_and_trashed_steps_roundtrip_with_runs() {
    let c = db();
    let pid = build_library_flow(&c);
    let doc = project_io::export(&c, pid).unwrap();
    // Target library: a trashed group of the same name (ignored), then two live matches.
    let mut t = db();
    t.execute("INSERT INTO checklist_groups (project_id, name, is_trashed) VALUES (NULL, 'Lib', 1)", []).unwrap();
    let tg = t.last_insert_rowid();
    t.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'scan', 'x')", [tg]).unwrap();
    let first = add_library(&t, "Lib", "scan");
    add_library(&t, "Lib", "scan");
    let groups_before: i64 = t.query_row("SELECT COUNT(*) FROM checklist_groups", [], |r| r.get(0)).unwrap();
    let report = project_io::import(&mut t, &Paths::under(&tmp("pio-lib")), &doc).unwrap();
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let new = report.project_id;
    assert_eq!(one(&t, PROJECT_STEPS, new), 3);
    let step_item: i64 = t
        .query_row("SELECT s.checklist_item_id FROM flow_steps s JOIN flows f ON f.id = s.flow_id WHERE f.project_id = ?1 AND s.order_index = 0", [new], |r| r.get(0))
        .unwrap();
    assert_eq!(step_item, first, "lowest live library item of that group and name");
    assert_eq!(one(&t, "SELECT COUNT(*) FROM executions WHERE item_id = ?1", first), 1, "one run, none of the other project's");
    assert_eq!(one(&t, "SELECT COUNT(*) FROM execution_outputs o JOIN executions e ON e.id = o.execution_id WHERE e.item_id = ?1", first), 1);
    // The trashed item came back trashed, with its step, run and output.
    let trashed_items = "SELECT COUNT(*) FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
                         WHERE g.project_id = ?1 AND i.name = 'old' AND i.is_trashed = 1";
    assert_eq!(one(&t, trashed_items, new), 1);
    assert_eq!(one(&t, PROJECT_RUNS, new), 2, "runs of the project's own items");
    assert_eq!(one(&t, "SELECT COUNT(*) FROM flow_executions r JOIN flows f ON f.id = r.flow_id WHERE f.project_id = ?1", new), 1);
    // No library group was copied: only the project's own one was added.
    let groups_after: i64 = t.query_row("SELECT COUNT(*) FROM checklist_groups", [], |r| r.get(0)).unwrap();
    assert_eq!(groups_after, groups_before + 1);
}

#[test]
fn missing_library_item_skips_its_steps_and_runs_with_a_warning() {
    let c = db();
    let pid = build_library_flow(&c);
    let doc = project_io::export(&c, pid).unwrap();
    let mut t = db();
    let report = project_io::import(&mut t, &Paths::under(&tmp("pio-nolib")), &doc).unwrap();
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("Lib") && report.warnings[0].contains("scan"), "{:?}", report.warnings);
    let new = report.project_id;
    assert_eq!(one(&t, PROJECT_STEPS, new), 2);
    assert_eq!(one(&t, PROJECT_RUNS, new), 2);
    let all = |sql: &str| -> i64 { t.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(all("SELECT COUNT(*) FROM executions"), 2, "the library item's run is gone too");
    assert_eq!(all("SELECT COUNT(*) FROM execution_outputs"), 2);
    assert_eq!(all("SELECT COUNT(*) FROM flow_executions"), 1, "the flow run itself stays");
    assert_eq!(all("SELECT COUNT(*) FROM checklist_groups WHERE project_id IS NULL"), 0);
}

#[test]
fn a_library_ref_never_resolves_to_another_projects_item() {
    let c = db();
    let pid = build_library_flow(&c);
    let doc = project_io::export(&c, pid).unwrap();
    // The target has no library, but another project owns a group and an item of the same names.
    let mut t = db();
    let other = seed_project(&t, "Elsewhere");
    t.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'Lib')", [other]).unwrap();
    let g = t.last_insert_rowid();
    t.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'scan', 'x')", [g]).unwrap();
    let theirs = t.last_insert_rowid();
    let paths = Paths::under(&tmp("pio-craft"));
    let report = project_io::import(&mut t, &paths, &doc).unwrap();
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(one(&t, "SELECT COUNT(*) FROM flow_steps WHERE checklist_item_id = ?1", theirs), 0);
    assert_eq!(one(&t, "SELECT COUNT(*) FROM executions WHERE item_id = ?1", theirs), 0);
    // A ref whose id is also an item of the file cannot redirect that item.
    let mut bad = doc.clone();
    bad["library_item_refs"][0]["id"] = bad["checklist_items"][0]["id"].clone();
    let before = project_count(&t);
    assert!(project_io::import(&mut t, &paths, &bad).is_err());
    assert_eq!(project_count(&t), before);
}

#[test]
fn a_file_without_library_refs_still_imports() {
    let (mut c, paths, pid) = setup();
    let mut doc = project_io::export(&c, pid).unwrap();
    assert!(rows(&doc, "library_item_refs").is_empty());
    doc.as_object_mut().unwrap().remove("library_item_refs");
    let new = import(&mut c, &paths, &doc).unwrap();
    assert_eq!(one(&c, PROJECT_STEPS, new), 2);
}

#[test]
fn imported_variables_used_points_at_the_new_flow_and_project() {
    let (mut c, paths, pid) = setup();
    let flow: i64 = c.query_row("SELECT id FROM flows WHERE project_id = ?1", [pid], |r| r.get(0)).unwrap();
    let set = |used: Value, cond: &str| {
        c.execute(&format!("UPDATE executions SET variables_used = ?1 WHERE {cond}"), [used.to_string()]).unwrap();
    };
    set(json!({"flow_id": flow, "project_id": pid, "target": "t"}), "flow_execution_id = 'run-done'");
    set(json!({"flow_id": 987654, "project_id": pid.to_string(), "target": "u"}), "id = (SELECT MIN(id) FROM executions WHERE variables_used = '{}')");
    let doc = project_io::export(&c, pid).unwrap();
    let new = import(&mut c, &paths, &doc).unwrap();
    let new_flow: i64 = c.query_row("SELECT id FROM flows WHERE project_id = ?1", [new], |r| r.get(0)).unwrap();
    let used = |target: &str| -> Value {
        let sql = "SELECT e.variables_used FROM executions e JOIN checklist_items i ON i.id = e.item_id
                   JOIN checklist_groups g ON g.id = i.group_id
                   WHERE g.project_id = ?1 AND json_extract(e.variables_used, '$.target') = ?2";
        serde_json::from_str(&c.query_row(sql, params![new, target], |r| r.get::<_, String>(0)).unwrap()).unwrap()
    };
    assert_eq!(used("t"), json!({"flow_id": new_flow, "project_id": new, "target": "t"}));
    let dropped = used("u");
    assert!(dropped.get("flow_id").is_none(), "a flow the file lacks is dropped: {dropped}");
    assert_eq!(dropped["project_id"], json!(new), "{dropped}");
}
