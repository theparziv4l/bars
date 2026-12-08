mod common;

use rustabars::model::Service;
use rustabars::parse::service::{
    OrderedMap, ServiceFind, command_executables, merge_duplicate_services, merge_service, parse, scan_ipv4,
    should_update_service_name,
};
use serde_json::{Value, json};

const NMAP_REPORT: &str = "Nmap scan report for 192.0.2.4\n22/tcp open ssh OpenSSH 8.9\n";

/// Compare as serialized text so key order (dict insertion order) is checked too.
fn same(actual: &impl serde::Serialize, expected: &Value, what: &str) {
    assert_eq!(serde_json::to_string(actual).unwrap(), serde_json::to_string(expected).unwrap(), "{what}");
}

fn cases(name: &str) -> Vec<Value> {
    common::fixture(&format!("parse_service/{name}.json")).as_array().expect("array of cases").clone()
}

fn find_from_json(v: &Value) -> ServiceFind {
    let opt = |k: &str| v[k].as_str().map(String::from);
    let mut script_output = OrderedMap::default();
    for (k, val) in v["script_output"].as_object().unwrap() {
        script_output.insert(k.clone(), val.as_str().unwrap().to_string());
    }
    ServiceFind {
        port: v["port"].as_i64().unwrap(),
        protocol: v["protocol"].as_str().unwrap().into(),
        state: v["state"].as_str().unwrap().into(),
        name: opt("name"),
        product: opt("product"),
        version: opt("version"),
        extra_info: opt("extra_info"),
        script_output,
    }
}

fn row(port: i64, name: Option<&str>, extra: Value) -> Service {
    let c = common::db();
    let project = common::seed_project(&c, "p");
    let host = common::seed_host(&c, project, "192.0.2.4");
    c.execute("INSERT INTO services (host_id, port, protocol, name, state) VALUES (?1, ?2, 'tcp', ?3, 'open')", rusqlite::params![host, port, name]).unwrap();
    c.execute("UPDATE services SET extra_data = ?1", [extra.to_string()]).unwrap();
    c.query_row("SELECT * FROM services", [], Service::from_row).unwrap()
}

#[test]
fn service_goldens() {
    let all = cases("parse");
    assert!(all.len() > 50);
    for case in all {
        let i = &case["input"];
        let command = i["command"].as_str().unwrap();
        let out = parse(command, i["output"].as_str().unwrap(), i["default_ip"].as_str());
        same(&out, &case["output"], &format!("{command:?} / {:?}", i["output"]));
    }
}

#[test]
fn command_executables_goldens() {
    for case in cases("executables") {
        let command = case["input"].as_str().unwrap();
        let got: Vec<String> = command_executables(command).into_iter().collect();
        assert_eq!(json!(got), case["output"], "{command:?}");
    }
}

#[test]
fn dispatch_by_executable() {
    // F17: the routing looks at the executable, never at a substring.
    assert!(parse("echo nmap", NMAP_REPORT.repeat(2).as_str(), None).hosts.get("192.0.2.4").is_some(), "sniffed");
    assert!(parse("echo nmap", "", Some("192.0.2.4")).hosts.is_empty(), "echo nmap is not nmap");
    assert_eq!(parse("nmap x", "", Some("192.0.2.4")).hosts.len(), 1, "nmap pre-creates the default host");
    let nxc = "SMB 10.0.0.5 445 DC01 [*] Windows Server 2019 (name:DC01) (domain:corp.local)\n";
    let r = parse("nxc smb nmap_hosts.txt", nxc, None);
    assert_eq!(r.hosts.get("10.0.0.5").unwrap().hostname.as_deref(), Some("DC01"));
    assert_eq!(r.services.get("10.0.0.5").unwrap()[0].name.as_deref(), Some("smb"));
    // Aliases and wrappers.
    for cmd in ["cme smb x", "crackmapexec smb x", "netexec smb x", "sudo -n nxc smb x", "bash -c 'nxc smb x'"] {
        assert!(parse(cmd, nxc, None).hosts.contains_key("10.0.0.5"), "{cmd}");
    }
    // Plain tools produce nothing unless the output looks like nmap.
    assert!(parse("smbmap -H 10.0.0.5", nxc, None).hosts.is_empty());
}

#[test]
fn ipv4_scan_skips_reserved() {
    for case in cases("scan_ipv4") {
        let input = case["input"].as_str().unwrap();
        assert_eq!(json!(scan_ipv4(input)), case["output"], "{input:?}");
    }
    assert_eq!(scan_ipv4("a 10.0.0.2 b 127.0.0.1 c 224.0.0.1 d 255.255.255.255 e 0.0.0.0"), ["10.0.0.2"]);
}

#[test]
fn merge_duplicates_goldens() {
    for case in cases("merge_duplicates") {
        let input: Vec<ServiceFind> = case["input"].as_array().unwrap().iter().map(find_from_json).collect();
        same(&merge_duplicate_services(&input), &case["output"], &case["input"].to_string());
    }
}

#[test]
fn service_name_preference_goldens() {
    for case in cases("should_update_name") {
        let [a, b] = [&case["input"][0], &case["input"][1]];
        assert_eq!(
            should_update_service_name(a.as_str(), b.as_str()),
            case["output"].as_bool().unwrap(),
            "{a} -> {b}"
        );
    }
}

#[test]
fn merge_service_updates_stored_row() {
    let parsed = parse("nmap x", "Nmap scan report for 192.0.2.4\n80/tcp open http nginx 1.18\n| http-title: Home\n|_second line\n", None);
    let mut new = parsed.services.get("192.0.2.4").unwrap()[0].clone();
    new.product = Some("nginx".into());

    let mut stored = row(80, Some("unknown"), json!({"keep": 1, "nse_scripts": {"old": "x", "http-title": "Old"}}));
    assert!(merge_service(&mut stored, &new));
    assert_eq!(stored.name.as_deref(), Some("http"));
    assert_eq!(stored.version.as_deref(), Some("nginx 1.18"));
    assert_eq!(stored.product.as_deref(), Some("nginx"));
    assert_eq!(
        serde_json::to_string(&stored.extra_data).unwrap(),
        r#"{"keep":1,"nse_scripts":{"old":"x","http-title":"Home\nsecond line"}}"#
    );

    // Same data again: only the script merge counts as a change.
    new.script_output = OrderedMap::default();
    assert!(!merge_service(&mut stored, &new));

    // Generic name, state change and empty product/version.
    let mut generic = ServiceFind { name: Some("tcpwrapped".into()), state: "filtered".into(), product: None, version: Some(String::new()), ..new.clone() };
    assert!(merge_service(&mut stored, &generic));
    assert_eq!((stored.name.as_deref(), stored.state.as_str()), (Some("http"), "filtered"));
    assert_eq!(stored.version.as_deref(), Some("nginx 1.18"));
    generic.state = "filtered".into();
    assert!(!merge_service(&mut stored, &generic));

    // Missing or non-object extra_data is replaced by an object.
    let mut bare = row(80, None, Value::Null);
    let mut with_scripts = new.clone();
    with_scripts.script_output.insert("s".into(), "v".into());
    assert!(merge_service(&mut bare, &with_scripts));
    assert_eq!(bare.extra_data, json!({"nse_scripts": {"s": "v"}}));
}
