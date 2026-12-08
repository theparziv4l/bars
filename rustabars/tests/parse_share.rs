mod common;

use rustabars::parse::share::*;
use serde_json::{Value, json};

fn cases(file: &str) -> Vec<Value> {
    common::fixture(&format!("parse_share/{file}.json")).as_array().expect("array of cases").clone()
}

fn opt(v: &Value) -> Option<&str> {
    v.as_str()
}

/// Run every golden case of every function against the Python output. Failures
/// are collected so one run shows all mismatches.
#[test]
fn share_goldens() {
    let mut failures: Vec<String> = Vec::new();
    let mut total = 0;
    let mut check = |name: &str, case: &Value, got: Value| {
        total += 1;
        if got != case["output"] {
            failures.push(format!("{name}: input {} -> got {got}, want {}", case["input"], case["output"]));
        }
    };

    for c in cases("detect_tool") {
        check("detect_tool", &c, json!(detect_tool(c["input"]["output"].as_str().unwrap())));
    }
    for c in cases("parse_shares") {
        let i = &c["input"];
        let got = parse_shares(i["output"].as_str().unwrap(), opt(&i["tool"]), i["host_ip"].as_str().unwrap());
        check("parse_shares", &c, serde_json::to_value(got).unwrap());
    }
    for c in cases("parse_files") {
        let i = &c["input"];
        let got = parse_files(i["output"].as_str().unwrap(), opt(&i["tool"]));
        check("parse_files", &c, serde_json::to_value(got).unwrap());
    }
    for c in cases("parse_smbmap_files") {
        let got = parse_smbmap_files(c["input"]["output"].as_str().unwrap());
        // A JSON object compares order-insensitively; first-appearance order is behavior too.
        let keys_case = json!({"input": c["input"], "output": c["output"].as_object().unwrap().keys().collect::<Vec<_>>()});
        check("parse_smbmap_files key order", &keys_case, json!(got.iter().map(|(k, _)| k).collect::<Vec<_>>()));
        let obj: serde_json::Map<String, Value> =
            got.into_iter().map(|(k, v)| (k, serde_json::to_value(v).unwrap())).collect();
        check("parse_smbmap_files", &c, Value::Object(obj));
    }
    for c in cases("to_discovered_file_data") {
        let i = &c["input"];
        let out = i["output"].as_str().unwrap();
        let share = i["share_name"].as_str().unwrap();
        let path = i["path"].as_str().unwrap();
        let entries = if i["tool"] == "smbmap_files" {
            parse_smbmap_files(out).into_iter().find(|(k, _)| k == share).map(|(_, v)| v).unwrap()
        } else {
            parse_files(out, opt(&i["tool"]))
        };
        let got: Vec<DiscoveredFileData> = entries.iter().map(|e| to_discovered_file_data(e, share, path)).collect();
        check("to_discovered_file_data", &c, serde_json::to_value(got).unwrap());
    }
    for c in cases("is_interesting_file") {
        let (yes, reason) = is_interesting_file(c["input"]["name"].as_str().unwrap());
        check("is_interesting_file", &c, json!([yes, reason]));
    }
    for c in cases("parse") {
        let got = parse(c["input"]["command"].as_str().unwrap(), c["input"]["output"].as_str().unwrap());
        check("parse", &c, serde_json::to_value(got).unwrap());
    }

    assert!(total > 150, "fixtures missing? only {total} cases");
    assert!(failures.is_empty(), "{} of {total} golden cases failed:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn most_permissive_wins() {
    // Orchestrator._ACCESS_PRIORITY: no_access 0 < unknown 1 < read 2 < read_write 3.
    let order = ["no_access", "unknown", "read", "read_write"];
    for (i, existing) in order.iter().enumerate() {
        for (j, new) in order.iter().enumerate() {
            assert_eq!(escalates(existing, new), j > i, "existing {existing}, new {new}");
        }
    }
    assert_eq!(AccessLevel::NoAccess.as_str(), "no_access");
    assert_eq!(AccessLevel::Read.as_str(), "read");
    assert_eq!(AccessLevel::ReadWrite.as_str(), "read_write");
    assert_eq!(AccessLevel::Unknown.as_str(), "unknown");
    // Python `.get(x, 0)`: an unrecognised stored value ranks below everything.
    assert_eq!(access_priority("garbage"), 0);
    assert!(!escalates("garbage", "no_access"));
    assert!(escalates("garbage", "unknown"));
    assert!(!escalates("read", "garbage"));
    assert!(!escalates("read", "read"));
}

#[test]
fn f17_routing_by_executable_name() {
    let nxc = "SMB  10.0.0.1 445  H1  [*] Enumerated shares\nSMB  10.0.0.1 445  H1  Share  Permissions  Remark\nSMB  10.0.0.1 445  H1  data   READ\n";
    let ls = "-rw-r--r--  1 user group    123 Jan 20 10:00 a.txt\n";
    let names = |p: &ShareParse| p.shares.iter().map(|s| s.share_name.clone()).collect::<Vec<_>>();

    assert_eq!(names(&parse("nxc smb 10.0.0.1 --shares", nxc)), ["data"]);
    assert_eq!(names(&parse("sudo proxychains4 netexec smb 10.0.0.1 --shares", nxc)), ["data"]);
    assert_eq!(names(&parse("cd /tmp && nxc smb 10.0.0.1 --shares", nxc)), ["data"]);
    // Python matched the substring anywhere in the command line; F17 does not.
    assert!(parse("echo nxc smb", nxc).shares.is_empty());
    assert!(parse("cat nxc_hosts.txt", nxc).shares.is_empty());
    assert!(parse("echo smbmap -r", nxc).files_by_share.is_empty());

    // "ls", "ftp", "dir" are executables here, not substrings of other words.
    assert_eq!(parse("ls -la /mnt", ls).files.len(), 1);
    assert_eq!(parse("ftp -n 192.0.2.40", ls).files.len(), 1);
    assert_eq!(parse("dir", ls).files.len(), 1);
    assert!(parse("curl ftp://192.0.2.40/", ls).files.is_empty());
    assert!(parse("tools --list", ls).files.is_empty());
    assert!(parse("nmap --script ls 192.0.2.1", ls).files.is_empty());

    // smbclient: -L lists shares, anything else lists files.
    let l = parse("smbclient -L //192.0.2.50 -N", "\tSharename       Type      Comment\n\tdocs            Disk      Docs\n");
    assert_eq!(names(&l), ["docs"]);
    assert!(l.files.is_empty());
    let f = parse("smbclient //192.0.2.50/docs -N -c ls", "  a.txt        A      123  Mon Jan 20 10:00:00 2025\n");
    assert!(f.shares.is_empty());
    assert_eq!(f.files.len(), 1);

    // A smbmap run with -R/-r parses shares and files; the plain run has no files.
    let smbmap = "[+] IP: 192.0.2.10:445\tName: dc01\n    Disk  Permissions  Comment\n    t  READ ONLY\n    ./t\n    fr--r--r--  5 Sun Feb  8 00:28:11 2026\ta.txt\n";
    let rec = parse("smbmap -H 192.0.2.10 -r t", smbmap);
    assert_eq!(rec.shares.len(), 1);
    assert_eq!(rec.files_by_share[0].0, "t");
    assert!(parse("smbmap -H 192.0.2.10", smbmap).files_by_share.is_empty());
    // Unbalanced quotes: Python falls back to whitespace split.
    assert_eq!(names(&parse("nxc smb 10.0.0.1 -p 'x --shares", nxc)), ["data"]);
}

#[test]
fn interesting_file_rules_order() {
    // First match wins: "key" substring beats the .key crypto rule.
    assert_eq!(is_interesting_file("tls.key"), (true, Some("password_file")));
    assert_eq!(is_interesting_file("server.pem"), (true, Some("crypto_key")));
    assert_eq!(is_interesting_file("SAM"), (true, Some("windows_secrets")));
    assert_eq!(is_interesting_file("readme.txt"), (false, None));
}

#[test]
fn serialized_shape_matches_python_dict() {
    let shares = parse_shares("/exports/one   *\n", Some("showmount"), "");
    assert_eq!(
        serde_json::to_value(&shares).unwrap(),
        json!([{
            "share_name": "/exports/one", "share_type": "nfs", "access_level": "unknown",
            "comment": "", "host_ip": "", "allowed_hosts": "*", "extra_data": {}
        }])
    );
}
