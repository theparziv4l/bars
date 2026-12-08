mod common;

use common::{db, seed_host, seed_project};
use rusqlite::Connection;
use rustabars::checklists as cl;
use rustabars::hosts;
use rustabars::script_scanner::generate_service_scans;
use serde_json::json;

fn svc(c: &Connection, host: i64, port: i64, name: &str, state: &str) {
    hosts::add_service(c, host, &json!({"port": port, "name": name, "state": state})).unwrap();
}

/// A project with two hosts: .1 has ssh, https (443) and http (80); .2 has http (8080), a closed ftp and an unmapped service.
fn setup() -> (Connection, i64, i64, i64) {
    let c = db();
    let p = seed_project(&c, "P");
    let h1 = seed_host(&c, p, "10.0.0.1");
    let h2 = seed_host(&c, p, "10.0.0.2");
    svc(&c, h1, 22, "ssh", "open");
    svc(&c, h1, 443, "https", "open");
    svc(&c, h1, 80, "http", "open");
    svc(&c, h2, 8080, "HTTP ", "open");
    svc(&c, h2, 21, "ftp", "closed");
    svc(&c, h2, 9999, "weird", "open");
    (c, p, h1, h2)
}

fn item(c: &Connection, id: i64) -> rustabars::model::ChecklistItem {
    cl::get_item(c, id).unwrap().item
}

#[test]
fn generates_items_per_service_tag() {
    let (c, p, _, _) = setup();
    let (gid, ids) = generate_service_scans(&c, p, &[], "").unwrap();
    let g = cl::get_group(&c, gid).unwrap();
    assert_eq!((g.name.as_str(), g.project_id, g.order_index), ("Nmap Script Scan", Some(p), 0));
    assert_eq!(g.description.as_deref(), Some("Nmap NSE script scans per service type (targets resolved by host tags)"));

    // Tags sorted: http, ssh. Closed ftp and unmapped "weird" produce nothing.
    let items: Vec<_> = ids.iter().map(|&i| item(&c, i)).collect();
    let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["NSE HTTP Scan", "NSE SSH Scan"]);
    assert_eq!(items.iter().map(|i| i.order_index).collect::<Vec<_>>(), [0, 1]);

    let http = &items[0];
    assert_eq!(http.command_template, "nmap -sV --script {scripts} -p {ports} -iL {targets} -T{timing}");
    // The first service seen for a tag fixes its script pattern: host 1's https ("http*,ssl*") comes before its http.
    assert_eq!(http.variables, json!({"scripts": "http*,ssl*", "ports": "80,443,8080", "timing": 4}));
    assert_eq!(http.target_filter, json!({"tags": ["http"]}));
    assert_eq!(http.parameter_schema, json!({"targets": {"type": "file"}}));
    assert_eq!(http.output_regex, json!({"nse_findings": r"\|\s+(\S+):\s+(.+)"}));
    assert_eq!(
        http.alert_patterns,
        json!({"critical": ["VULNERABLE", r"CVE-\d{4}-\d+"], "warning": ["potentially risky", "Anonymous"]})
    );
    assert_eq!(http.description.as_deref(), Some("Nmap NSE scripts for http on discovered hosts (targets from tag filter)"));
    assert_eq!(items[1].variables, json!({"scripts": "ssh*", "ports": "22", "timing": 4}));
}

#[test]
fn no_mapped_open_services_gives_empty_result() {
    let c = db();
    let p = seed_project(&c, "P");
    let h = seed_host(&c, p, "10.0.0.1");
    svc(&c, h, 21, "ftp", "closed");
    svc(&c, h, 1, "weird", "open");
    assert_eq!(generate_service_scans(&c, p, &[], "").unwrap(), (0, vec![]));
    assert!(cl::list_groups(&c, Some(p)).unwrap().is_empty());
}

#[test]
fn excluded_and_deleted_hosts_are_ignored() {
    let (c, p, h1, h2) = setup();
    hosts::set_excluded(&c, &[h2], true).unwrap();
    let (_, ids) = generate_service_scans(&c, p, &[], "").unwrap();
    assert_eq!(item(&c, ids[0]).variables["ports"], "80,443");
    hosts::delete(&c, h1).unwrap();
    assert_eq!(generate_service_scans(&c, p, &[], "").unwrap(), (0, vec![]));
}

#[test]
fn host_ids_restrict_the_scan() {
    let (c, p, _, h2) = setup();
    let (_, ids) = generate_service_scans(&c, p, &[h2], "").unwrap();
    assert_eq!(ids.len(), 1);
    let it = item(&c, ids[0]);
    assert_eq!(it.name, "NSE HTTP Scan");
    assert_eq!(it.variables["ports"], "8080");
}

#[test]
fn extra_args_appended() {
    let (c, p, _, _) = setup();
    let (_, ids) = generate_service_scans(&c, p, &[], "--min-rate 100").unwrap();
    assert!(ids.iter().all(|&i| item(&c, i).command_template.ends_with(" -T{timing} --min-rate 100")));
}

#[test]
fn rerun_reuses_group_and_overwrites_items() {
    let (c, p, h1, _) = setup();
    let (gid, ids) = generate_service_scans(&c, p, &[], "").unwrap();
    cl::update_item(&c, ids[0], &json!({"command_template": "edited", "description": "mine"})).unwrap();
    svc(&c, h1, 8443, "https", "open");
    let (gid2, ids2) = generate_service_scans(&c, p, &[], "-v").unwrap();
    assert_eq!((gid2, &ids2), (gid, &ids));
    let it = item(&c, ids[0]);
    assert_eq!(it.command_template, "nmap -sV --script {scripts} -p {ports} -iL {targets} -T{timing} -v");
    assert_eq!(it.variables["ports"], "80,443,8080,8443");
    assert_eq!(it.description.as_deref(), Some("mine"));
    assert_eq!(cl::list_items(&c, gid).unwrap().len(), 2);
}

#[test]
fn ignores_trashed_group() {
    let (c, p, _, _) = setup();
    let (old, _) = generate_service_scans(&c, p, &[], "").unwrap();
    cl::delete_group(&c, old, false).unwrap();
    let (new, ids) = generate_service_scans(&c, p, &[], "").unwrap();
    assert_ne!(new, old);
    assert!(!cl::get_group(&c, new).unwrap().is_trashed);
    assert_eq!(ids.len(), 2);
    assert!(cl::get_group(&c, old).unwrap().is_trashed);
    assert_eq!(cl::list_items(&c, old).unwrap().len(), 2);
}
