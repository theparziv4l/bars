mod common;

use common::{db, tmp};
use rusqlite::{Connection, params};
use rustabars::db::Paths;
use rustabars::flows::{self, StepInput};
use rustabars::model::{OnFailure, ProjectStatus, TargetMode};
use rustabars::project_setup::{attacker_ips, auto_import_for_domain, create_project, seed_attacker_ips};
use rustabars::projects::NewProject;
use serde_json::{Value, json};

fn new(name: &str) -> NewProject {
    NewProject { name: name.into(), description: None, scope: Value::Null, status: ProjectStatus::Planning }
}

/// Library group with one item per name; returns (group id, item ids).
fn lib_group(c: &Connection, name: &str, requires_auth: bool, default_import: bool, items: &[&str]) -> (i64, Vec<i64>) {
    c.execute(
        "INSERT INTO checklist_groups (name, is_template, is_default_import, requires_auth) VALUES (?1, 1, ?2, ?3)",
        params![name, default_import, requires_auth],
    )
    .unwrap();
    let gid = c.last_insert_rowid();
    let ids = items
        .iter()
        .map(|i| {
            c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, ?2, 'echo')", params![gid, i])
                .unwrap();
            c.last_insert_rowid()
        })
        .collect();
    (gid, ids)
}

/// Library flow with one step on `item_id`.
fn lib_flow(c: &mut Connection, name: &str, requires_auth: bool, default_import: bool, item_id: i64) -> i64 {
    let id = flows::create(c, None, &json!({"name": name})).unwrap();
    let step = StepInput {
        checklist_item_id: item_id,
        input_mapping: json!({}),
        condition: None,
        on_failure: OnFailure::Stop,
        timeout_override: None,
        target_mode: TargetMode::Inherit,
        target_filter: json!({}),
        ui_position: json!({}),
    };
    flows::save(c, id, &[step], &[]).unwrap();
    c.execute(
        "UPDATE flows SET is_template = 1, is_default_import = ?1, requires_auth = ?2 WHERE id = ?3",
        params![default_import, requires_auth, id],
    )
    .unwrap();
    id
}

fn lib_var(c: &Connection, key: &str, value: &str, default_import: bool) {
    c.execute(
        "INSERT INTO library_variables (\"key\", value, var_type, is_default_import) VALUES (?1, ?2, 'string', ?3)",
        params![key, value, default_import],
    )
    .unwrap();
}

/// Group names of a project in display order.
fn group_names(c: &Connection, project_id: i64) -> Vec<String> {
    c.prepare("SELECT name FROM checklist_groups WHERE project_id = ?1 ORDER BY order_index, id")
        .unwrap()
        .query_map([project_id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn count(c: &Connection, sql: &str, project_id: i64) -> i64 {
    c.query_row(sql, [project_id], |r| r.get(0)).unwrap()
}

fn domains(names: &[&str]) -> Vec<Value> {
    names.iter().map(|n| json!({"name": n})).collect()
}

#[test]
fn setup_imports_defaults() {
    let mut c = db();
    let paths = Paths::under(&tmp("setup"));
    let (_, plain) = lib_group(&c, "Recon", false, true, &["nmap"]);
    lib_group(&c, "Kerberos", true, true, &["roast"]);
    lib_group(&c, "Not default", false, false, &["x"]);
    lib_flow(&mut c, "Recon flow", false, true, plain[0]);
    lib_flow(&mut c, "Skipped flow", false, false, plain[0]);
    lib_var(&c, "wordlist", "\"rockyou\"", true);
    lib_var(&c, "other", "\"v\"", false);

    let id = create_project(&mut c, &paths, &new("Acme"), &domains(&["corp.local", "  ", " dev.local "])).unwrap();

    // Folder and blank domain handling.
    assert!(paths.projects.join("Acme").is_dir());
    let doms: Vec<String> = c
        .prepare("SELECT name FROM ad_domains WHERE project_id = ?1 ORDER BY id")
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(doms, ["corp.local", "dev.local"]);

    // Plain group once, auth group once per domain; non-default and non-auth flags absent.
    assert_eq!(group_names(&c, id), ["Recon", "Kerberos \u{2014} corp.local", "Kerberos \u{2014} dev.local"]);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_groups WHERE project_id = ?1 AND is_template = 0", id), 3);

    // Only the default flow, once, and its step points at the project's own clone.
    let (flow_id, step_item): (i64, i64) = c
        .query_row(
            "SELECT f.id, s.checklist_item_id FROM flows f JOIN flow_steps s ON s.flow_id = f.id WHERE f.project_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(count(&c, "SELECT COUNT(*) FROM flows WHERE project_id = ?1", id), 1);
    let owner: Option<i64> = c
        .query_row(
            "SELECT g.project_id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE i.id = ?1",
            [step_item],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owner, Some(id));
    assert_eq!(flows::get(&c, flow_id).unwrap().flow.name, "Recon flow");

    // Default variable: global plus once per domain; start-date was seeded first.
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'wordlist'", id), 3);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'other'", id), 0);
}

#[test]
fn setup_skips_trashed_template_items() {
    let mut c = db();
    let paths = Paths::under(&tmp("trashed"));
    let (_, items) = lib_group(&c, "Recon", false, true, &["keep", "trash"]);
    c.execute("UPDATE checklist_items SET is_trashed = 1 WHERE id = ?1", [items[1]]).unwrap();

    let id = create_project(&mut c, &paths, &new("T"), &[]).unwrap();

    let names: Vec<String> = c
        .prepare("SELECT i.name FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1")
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(names, ["keep"]);
}

#[test]
fn auto_import_for_domain_only_domain_templates() {
    let mut c = db();
    let paths = Paths::under(&tmp("domain"));
    let (_, plain) = lib_group(&c, "Recon", false, true, &["nmap"]);
    let (_, auth) = lib_group(&c, "Kerberos", true, true, &["roast"]);
    lib_flow(&mut c, "Plain flow", false, true, plain[0]);
    lib_flow(&mut c, "Auth flow", true, true, auth[0]);
    lib_var(&c, "wordlist", "\"rockyou\"", true);

    let id = create_project(&mut c, &paths, &new("D"), &[]).unwrap();
    assert_eq!(group_names(&c, id), ["Recon"]);

    let dom = rustabars::ad_domains::create(&c, id, &json!({"name": "late.local"})).unwrap();
    auto_import_for_domain(&c, id, dom).unwrap();

    assert_eq!(group_names(&c, id), ["Recon", "Kerberos \u{2014} late.local"]);
    let flow_names: Vec<String> = c
        .prepare("SELECT name FROM flows WHERE project_id = ?1 AND ad_domain_id = ?2")
        .unwrap()
        .query_map(params![id, dom], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(flow_names, ["Auth flow"]);
    let step_group_domain: Option<i64> = c
        .query_row(
            "SELECT g.ad_domain_id FROM flows f JOIN flow_steps s ON s.flow_id = f.id
             JOIN checklist_items i ON i.id = s.checklist_item_id JOIN checklist_groups g ON g.id = i.group_id
             WHERE f.project_id = ?1 AND f.ad_domain_id = ?2",
            params![id, dom],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(step_group_domain, Some(dom));
    assert_eq!(
        count(&c, &format!("SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND ad_domain_id = {dom}"), id),
        1
    );

    // Running it again never overwrites the variable.
    auto_import_for_domain(&c, id, dom).unwrap();
    assert_eq!(
        count(&c, &format!("SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND ad_domain_id = {dom} AND \"key\" = 'wordlist'"), id),
        1
    );
}

#[test]
fn seeded_start_date_blocks_library_default() {
    let mut c = db();
    let paths = Paths::under(&tmp("hostvar"));
    lib_var(&c, "start-date", "\"lib\"", true);
    lib_var(&c, "wordlist", "\"rockyou\"", true);

    let id = create_project(&mut c, &paths, &new("H"), &[]).unwrap();

    // The seeded start-date blocks the library one; wordlist is imported.
    let start: String = c
        .query_row("SELECT value FROM project_variables WHERE project_id = ?1 AND \"key\" = 'start-date'", [id], |r| r.get(0))
        .unwrap();
    assert_ne!(start, "\"lib\"");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'start-date'", id), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'wordlist'", id), 1);
}

/// A library default whose value is JSON null is still imported, and the defaults after it too.
#[test]
fn null_library_default_does_not_stop_the_import() {
    let mut c = db();
    let paths = Paths::under(&tmp("nullvar"));
    lib_var(&c, "a-null", "null", true);
    lib_var(&c, "wordlist", "\"rockyou\"", true);

    let id = create_project(&mut c, &paths, &new("N"), &[]).unwrap();

    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'a-null'", id), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1 AND \"key\" = 'wordlist'", id), 1);
}

#[test]
fn attacker_ips_first_ipv4_per_iface() {
    let ip = r#"[
        {"ifname": "lo", "link_type": "loopback", "addr_info": [{"family": "inet", "local": "127.0.0.1"}]},
        {"ifname": "lowpan0", "addr_info": [{"family": "inet", "local": "10.9.9.9"}]},
        {"ifname": "tun0", "addr_info": [{"family": "inet", "local": "10.10.10.2"}]},
        {"ifname": "eth0", "addr_info": [
            {"family": "inet6", "local": "fe80::1"},
            {"family": "inet", "local": "192.168.1.5"},
            {"family": "inet", "local": "192.168.1.6"}]},
        {"ifname": "wlan0", "addr_info": [{"family": "inet6", "local": "fe80::2"}]},
        {"ifname": "eth1", "link_type": "loopback", "addr_info": [{"family": "inet", "local": "1.1.1.1"}]},
        {"addr_info": [{"family": "inet", "local": "2.2.2.2"}]}
    ]"#;
    assert_eq!(attacker_ips(ip), ["10.10.10.2", "192.168.1.5"]);
    assert!(attacker_ips("not json").is_empty());
    assert!(attacker_ips("{}").is_empty());
    assert!(attacker_ips("[]").is_empty());
}

fn attacker_row(c: &Connection, project_id: i64) -> Option<(String, String)> {
    c.query_row(
        "SELECT value, var_type FROM project_variables WHERE project_id = ?1 AND \"key\" = 'attacker-ips'",
        [project_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .ok()
}

#[test]
fn attacker_ips_var_is_double_encoded_json() {
    let c = db();
    let id = common::seed_project(&c, "P");
    let ip = r#"[{"ifname":"lo","link_type":"loopback","addr_info":[{"family":"inet","local":"127.0.0.1"}]},
        {"ifname":"tun0","addr_info":[{"family":"inet","local":"10.10.10.2"}]},
        {"ifname":"eth0","addr_info":[{"family":"inet","local":"192.168.1.5"}]}]"#;
    seed_attacker_ips(&c, id, Some(ip)).unwrap();

    let (value, var_type) = attacker_row(&c, id).unwrap();
    assert_eq!(var_type, "json");
    // A JSON string whose content is Python's json.dumps of the interface map, in input order.
    assert_eq!(value, r#""{\"tun0\": \"10.10.10.2\", \"eth0\": \"192.168.1.5\"}""#);
}

#[test]
fn attacker_ips_var_absent_without_ips() {
    let c = db();
    let id = common::seed_project(&c, "P");
    let loopback_only = r#"[{"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1"}]}]"#;
    for input in [None, Some("not json"), Some("[]"), Some(loopback_only)] {
        seed_attacker_ips(&c, id, input).unwrap();
        assert!(attacker_row(&c, id).is_none(), "{input:?}");
    }
}

#[test]
fn start_date_var_set() {
    let mut c = db();
    let paths = Paths::under(&tmp("start"));
    let id = create_project(&mut c, &paths, &new("S"), &[]).unwrap();

    let (value, var_type): (String, String) = c
        .query_row(
            "SELECT value, var_type FROM project_variables
             WHERE project_id = ?1 AND \"key\" = 'start-date' AND host_id IS NULL AND ad_domain_id IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let created: String = c.query_row("SELECT created_at FROM projects WHERE id = ?1", [id], |r| r.get(0)).unwrap();
    assert_eq!(var_type, "string");
    assert_eq!(value, format!("\"{}\"", created.replacen(' ', "T", 1)));
}
