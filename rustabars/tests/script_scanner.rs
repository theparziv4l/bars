mod common;

use common::{db, seed_host, seed_project};
use rusqlite::{Connection, params};
use rustabars::checklists as cl;
use rustabars::hosts;
use rustabars::script_scanner::{ScanResult, generate_service_scans, host_script_scan_command, host_script_scan_item};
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
    let ScanResult { group_id: gid, item_ids: ids, skipped_services } = generate_service_scans(&c, p, &[], "").unwrap();
    assert_eq!(skipped_services, ["weird"]);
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
    assert_eq!(http.alert_patterns, json!({}));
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
    let r = generate_service_scans(&c, p, &[], "").unwrap();
    assert_eq!((r.group_id, r.item_ids, r.skipped_services), (0, vec![], vec!["weird".to_string()]));
    assert!(cl::list_groups(&c, Some(p)).unwrap().is_empty());
}

#[test]
fn excluded_and_deleted_hosts_are_ignored() {
    let (c, p, h1, h2) = setup();
    hosts::set_excluded(&c, &[h2], true).unwrap();
    let ids = generate_service_scans(&c, p, &[], "").unwrap().item_ids;
    assert_eq!(item(&c, ids[0]).variables["ports"], "80,443");
    hosts::delete(&c, h1).unwrap();
    let r = generate_service_scans(&c, p, &[], "").unwrap();
    assert_eq!((r.group_id, r.item_ids.len()), (0, 0));
}

#[test]
fn skipped_services_are_deduped_case_insensitively_in_order() {
    let c = db();
    let p = seed_project(&c, "P");
    let h1 = seed_host(&c, p, "10.0.0.1");
    let h2 = seed_host(&c, p, "10.0.0.2");
    svc(&c, h1, 1, "Zeta", "open");
    svc(&c, h1, 2, "alpha", "open");
    svc(&c, h1, 3, "ssh", "open");
    svc(&c, h1, 4, "zeta", "closed");
    hosts::add_service(&c, h1, &json!({"port": 5, "state": "open"})).unwrap();
    svc(&c, h2, 1, "ZETA", "open");
    svc(&c, h2, 2, "Alpha", "open");
    svc(&c, h2, 3, "beta", "open");
    let r = generate_service_scans(&c, p, &[], "").unwrap();
    assert_eq!(r.skipped_services, ["Zeta", "alpha", "beta"]);
    assert_eq!(r.item_ids.len(), 1);
}

#[test]
fn host_ids_restrict_the_scan() {
    let (c, p, _, h2) = setup();
    let ids = generate_service_scans(&c, p, &[h2], "").unwrap().item_ids;
    assert_eq!(ids.len(), 1);
    let it = item(&c, ids[0]);
    assert_eq!(it.name, "NSE HTTP Scan");
    assert_eq!(it.variables["ports"], "8080");
}

#[test]
fn extra_args_appended() {
    let (c, p, _, _) = setup();
    let ids = generate_service_scans(&c, p, &[], "--min-rate 100").unwrap().item_ids;
    assert!(ids.iter().all(|&i| item(&c, i).command_template.ends_with(" -T{timing} --min-rate 100")));
}

#[test]
fn rerun_reuses_group_and_overwrites_items() {
    let (c, p, h1, _) = setup();
    let ScanResult { group_id: gid, item_ids: ids, .. } = generate_service_scans(&c, p, &[], "").unwrap();
    cl::update_item(&c, ids[0], &json!({"command_template": "edited", "description": "mine"})).unwrap();
    svc(&c, h1, 8443, "https", "open");
    let ScanResult { group_id: gid2, item_ids: ids2, .. } = generate_service_scans(&c, p, &[], "-v").unwrap();
    assert_eq!((gid2, &ids2), (gid, &ids));
    let it = item(&c, ids[0]);
    assert_eq!(it.command_template, "nmap -sV --script {scripts} -p {ports} -iL {targets} -T{timing} -v");
    assert_eq!(it.variables["ports"], "80,443,8080,8443");
    assert_eq!(it.description.as_deref(), Some("mine"));
    assert_eq!(cl::list_items(&c, gid).unwrap().len(), 2);
}

// ------------------------------------------------------------------ host script scan

fn cmd(c: &Connection, host: i64, extra: &str) -> anyhow::Result<String> {
    host_script_scan_command(c, host, None, 4, extra).map(|(_, cmd)| cmd)
}

#[test]
fn host_scan_item_is_generic_group_and_item_created_once() {
    let (c, p, _, _) = setup();
    let id = host_script_scan_item(&c, p).unwrap();
    let it = item(&c, id);
    assert_eq!((it.name.as_str(), it.order_index), ("Host Script Scan", 9999));
    assert_eq!(it.description.as_deref(), Some("Per-host NSE script scan (single host)"));
    assert_eq!(it.command_template, "nmap -sV --script {scripts} -p {ports} {target} -T{timing}");
    assert_eq!(it.variables, json!({"scripts": "", "ports": "", "timing": 4, "target": ""}));
    let g = cl::get_group(&c, it.group_id).unwrap();
    assert_eq!((g.name.as_str(), g.project_id, g.order_index), ("Nmap Script Scan", Some(p), 0));
    assert_eq!(g.description.as_deref(), Some("Nmap NSE script scans"));
    assert_eq!(host_script_scan_item(&c, p).unwrap(), id);
    assert_eq!(cl::list_items(&c, it.group_id).unwrap().len(), 1);
}

#[test]
fn host_scan_item_keeps_user_edits_and_shares_the_group() {
    let (c, p, _, _) = setup();
    let id = host_script_scan_item(&c, p).unwrap();
    cl::update_item(&c, id, &json!({"command_template": "edited", "variables": {"timing": 2}})).unwrap();
    assert_eq!(host_script_scan_item(&c, p).unwrap(), id);
    let it = item(&c, id);
    assert_eq!((it.command_template.as_str(), it.variables.clone()), ("edited", json!({"timing": 2})));
    assert_eq!(generate_service_scans(&c, p, &[], "").unwrap().group_id, it.group_id);
}

#[test]
fn host_scan_item_ignores_trashed_item_and_group() {
    let (c, p, _, _) = setup();
    let id = host_script_scan_item(&c, p).unwrap();
    cl::delete_group(&c, item(&c, id).group_id, false).unwrap();
    let again = host_script_scan_item(&c, p).unwrap();
    assert_ne!(again, id);
}

#[test]
fn host_scan_command_build() {
    let (c, p, h1, _) = setup();
    // Scripts sorted and unique across services, ports sorted numerically.
    assert_eq!(host_script_scan_command(&c, h1, None, 4, "").unwrap(), (p, "nmap -sV --script '(http* or ssh* or ssl*) and not dos' -p 22,80,443 10.0.0.1 -T4".to_string()));
    assert_eq!(cmd(&c, h1, "--min-rate 100").unwrap(), "nmap -sV --script '(http* or ssh* or ssl*) and not dos' -p 22,80,443 10.0.0.1 -T4 --min-rate 100");
    let names = ["HTTP".to_string()];
    let (_, c2) = host_script_scan_command(&c, h1, Some(&names), 2, "").unwrap();
    assert_eq!(c2, "nmap -sV --script '(http*) and not dos' -p 80 10.0.0.1 -T2");
}

#[test]
fn host_scan_target_falls_back_to_hostname_then_id() {
    let (c, _, h1, _) = setup();
    c.execute("UPDATE hosts SET ip_address = NULL, hostname = 'web.local' WHERE id = ?1", [h1]).unwrap();
    assert!(cmd(&c, h1, "").unwrap().contains(" web.local -T4"));
    c.execute("UPDATE hosts SET hostname = '' WHERE id = ?1", [h1]).unwrap();
    assert!(cmd(&c, h1, "").unwrap().contains(&format!(" -p 22,80,443 {h1} -T4")));
}

/// B1: a hostname learned from tool output must stay data in the `sh -c` command.
#[test]
fn host_scan_quotes_the_target() {
    let (c, _, h1, _) = setup();
    c.execute("UPDATE hosts SET ip_address = NULL, hostname = ?1 WHERE id = ?2", params!["web;touch /tmp/x`id`", h1]).unwrap();
    let command = cmd(&c, h1, "").unwrap();
    assert!(command.contains(" -p 22,80,443 'web;touch /tmp/x`id`' -T4"), "{command}");
    // The script wildcards are quoted too, so the shell never globs them against the cwd.
    assert!(command.contains("--script '(http* or ssh* or ssl*) and not dos' "), "{command}");
}

#[test]
fn host_scan_guards() {
    let (c, _, h1, h2) = setup();
    let err = |r: anyhow::Result<String>| r.unwrap_err().to_string();
    assert_eq!(err(cmd(&c, 9999, "")), "Host not found");
    hosts::set_excluded(&c, &[h1], true).unwrap();
    assert_eq!(err(cmd(&c, h1, "")), "Host is excluded from scope");
    // h2 has only a closed ftp, an unmapped service and http: remove http, nothing maps.
    c.execute("DELETE FROM services WHERE host_id = ?1 AND port = 8080", [h2]).unwrap();
    assert_eq!(err(cmd(&c, h2, "")), "No mapped services found for this host");
}

#[test]
fn host_scan_extra_args_are_tokenized_and_requoted() {
    let (c, _, h1, _) = setup();
    let base = "nmap -sV --script '(http* or ssh* or ssl*) and not dos' -p 22,80,443 10.0.0.1 -T4";
    assert_eq!(cmd(&c, h1, "  --min-rate   100  ").unwrap(), format!("{base} --min-rate 100"));
    assert_eq!(cmd(&c, h1, "-oN 'my file.txt'").unwrap(), format!("{base} -oN 'my file.txt'"));
    // Metacharacters inside quotes stay data, requoted so the shell sees them literally.
    assert_eq!(cmd(&c, h1, r#"--script-args "a=b;c""#).unwrap(), format!("{base} --script-args 'a=b;c'"));
    assert_eq!(cmd(&c, h1, "`id`").unwrap(), format!("{base} '`id`'"));
    assert_eq!(cmd(&c, h1, "   ").unwrap(), base);
    // An empty quoted argument is a real argument, not an operator.
    assert_eq!(cmd(&c, h1, "--script-args ''").unwrap(), format!("{base} --script-args ''"));
    assert_eq!(cmd(&c, h1, r#"--script-args """#).unwrap(), format!("{base} --script-args ''"));
}

#[test]
fn host_scan_rejects_unsafe_extra_args() {
    let (c, _, h1, _) = setup();
    for bad in ["-v; rm -rf /", "-v && id", "-v | tee x", "-v > /etc/passwd", "$(id)", "-v & id", "'unbalanced", "-v \\"] {
        assert!(cmd(&c, h1, bad).is_err(), "{bad}");
    }
    // '#' would silently truncate the rest of the line, so it is refused with a clear error.
    for bad in ["-v # rest", "--script-args 'a#b'", "#"] {
        let e = cmd(&c, h1, bad).unwrap_err().to_string();
        assert!(e.contains("'#' is not allowed"), "{bad}: {e}");
    }
}

#[test]
fn service_scans_empty_quoted_arg_and_hash() {
    let (c, p, _, _) = setup();
    assert!(generate_service_scans(&c, p, &[], "-v # x").is_err());
    let ids = generate_service_scans(&c, p, &[], "--script-args ''").unwrap().item_ids;
    assert!(item(&c, ids[0]).command_template.ends_with(" -T{timing} --script-args ''"));
}

#[test]
fn service_scans_validate_extra_args_too() {
    let (c, p, _, _) = setup();
    assert!(generate_service_scans(&c, p, &[], "-v; id").is_err());
    assert!(cl::list_groups(&c, Some(p)).unwrap().is_empty());
    let ids = generate_service_scans(&c, p, &[], "-oN 'a b'").unwrap().item_ids;
    assert!(item(&c, ids[0]).command_template.ends_with(" -T{timing} -oN 'a b'"));
}

#[test]
fn ignores_trashed_group() {
    let (c, p, _, _) = setup();
    let old = generate_service_scans(&c, p, &[], "").unwrap().group_id;
    cl::delete_group(&c, old, false).unwrap();
    let ScanResult { group_id: new, item_ids: ids, .. } = generate_service_scans(&c, p, &[], "").unwrap();
    assert_ne!(new, old);
    assert!(!cl::get_group(&c, new).unwrap().is_trashed);
    assert_eq!(ids.len(), 2);
    assert!(cl::get_group(&c, old).unwrap().is_trashed);
    assert_eq!(cl::list_items(&c, old).unwrap().len(), 2);
}

/// UDP services get their own `nmap -sU` run; `-p` alone would only scan them over TCP.
#[test]
fn host_scan_udp_services_get_a_separate_su_scan() {
    let (c, _, h1, h2) = setup();
    hosts::add_service(&c, h1, &json!({"port": 161, "protocol": "udp", "name": "snmp", "state": "open"})).unwrap();
    hosts::add_service(&c, h1, &json!({"port": 53, "protocol": "udp", "name": "domain", "state": "open"})).unwrap();
    assert_eq!(
        cmd(&c, h1, "-v").unwrap(),
        "nmap -sV --script '(http* or ssh* or ssl*) and not dos' -p 22,80,443 10.0.0.1 -T4 -v \
         && nmap -sU -sV --script '(dns* or snmp*) and not dos' -p 53,161 10.0.0.1 -T4 -v"
    );
    // Only UDP services: only the UDP run.
    c.execute("DELETE FROM services WHERE host_id = ?1", [h2]).unwrap();
    hosts::add_service(&c, h2, &json!({"port": 161, "protocol": "udp", "name": "snmp", "state": "open"})).unwrap();
    assert_eq!(cmd(&c, h2, "").unwrap(), "nmap -sU -sV --script '(snmp*) and not dos' -p 161 10.0.0.2 -T4");
}
