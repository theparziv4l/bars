mod common;

use rusqlite::{Connection, params};
use rustabars::db::Paths;
use rustabars::report;
use serde_json::Value;

/// Seeds a database from a golden fixture `input` (see tests/fixtures/gen/report.py).
/// Hosts, findings and so on are referenced by list index; ids follow insertion order.
fn seed(c: &Connection, input: &Value) -> i64 {
    let p = &input["project"];
    let scope = serde_json::to_string(&p["scope"]).unwrap();
    c.execute(
        "INSERT INTO projects (name, status, scope, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![p["name"].as_str().unwrap(), p["status"].as_str().unwrap(), scope, format!("{}.000", p["created_at"].as_str().unwrap())],
    )
    .unwrap();
    let pid = c.last_insert_rowid();
    let item = common::seed_item(c, Some(pid), "true");
    let del = |v: &Value| v["deleted"].as_bool().unwrap_or(false).then_some("2026-01-15 12:00:00.000");
    let s = |v: &Value, k: &str| v[k].as_str().map(str::to_string);
    let idx = |v: &Value, k: &str| v[k].as_i64().map(|i| i + 1); // list index -> row id

    for h in input["hosts"].as_array().unwrap() {
        c.execute(
            "INSERT INTO hosts (project_id, ip_address, hostname, fqdn, os_info, status, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![pid, s(h, "ip_address"), s(h, "hostname"), s(h, "fqdn"), s(h, "os_info"), s(h, "status"), del(h)],
        )
        .unwrap();
    }
    for v in input["services"].as_array().unwrap() {
        c.execute(
            "INSERT INTO services (host_id, port, protocol, name, version) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![idx(v, "host"), v["port"].as_i64(), s(v, "protocol"), s(v, "name"), s(v, "version")],
        )
        .unwrap();
    }
    for f in input["findings"].as_array().unwrap() {
        c.execute(
            "INSERT INTO findings (project_id, title, severity, status, host_id, cvss_score, cwe, cve, description,
                                   evidence_text, remediation, \"references\", occurrences, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                pid, s(f, "title"), s(f, "severity"), s(f, "status"), idx(f, "host"), f["cvss_score"].as_f64(),
                s(f, "cwe"), s(f, "cve"), s(f, "description"), s(f, "evidence_text"), s(f, "remediation"),
                serde_json::to_string(f.get("references").unwrap_or(&Value::Array(vec![]))).unwrap(),
                f["occurrences"].as_i64().unwrap_or(1), del(f)
            ],
        )
        .unwrap();
    }
    for e in input["evidence"].as_array().unwrap() {
        c.execute(
            "INSERT INTO evidence (project_id, finding_id, kind, caption, local_path, content, filename, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![pid, idx(e, "finding"), s(e, "kind"), s(e, "caption"), s(e, "local_path"), s(e, "content"), s(e, "filename"), del(e)],
        )
        .unwrap();
    }
    for x in input["executions"].as_array().unwrap() {
        let alerts = serde_json::to_string(x.get("alerts").unwrap_or(&Value::Array(vec![]))).unwrap();
        c.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, exit_code, created_at, alerts_triggered, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                item, idx(x, "host"), x["version"].as_i64(), s(x, "status"), s(x, "command"), x["exit_code"].as_i64(),
                format!("{}.000", x["created_at"].as_str().unwrap()), alerts, del(x)
            ],
        )
        .unwrap();
    }
    pid
}

/// Replaces the volatile Generated line so two renders compare equal.
fn mask_generated(md: &str) -> String {
    md.lines()
        .map(|l| if l.starts_with("**Generated:** ") { "**Generated:** <masked>" } else { l })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Turns the Python golden output into what the Rust port must produce. The four F26 rules are the
/// only differences, each applied below.
fn apply_f26(input: &Value, python: &str) -> String {
    let mut md = python.to_string();

    // F26 rule 1: Generated, Project Created and Status sit on their own lines (Python merged them into
    // one paragraph); the port separates them with blank lines.
    md = md.replacen("\n**Project Created:**", "\n\n**Project Created:**", 1);
    md = md.replacen("\n**Status:**", "\n\n**Status:**", 1);

    // F26 rule 2: soft-deleted executions are not listed (Python included them, with their alerts).
    // F26 rule 3: "..." only follows a command that was actually cut at 50 chars (Python always added it).
    let mut lines: Vec<String> = md.lines().map(str::to_string).collect();
    for x in input["executions"].as_array().unwrap() {
        let cmd = x["command"].as_str().unwrap();
        let shown: String = cmd.chars().take(50).collect();
        let needle = format!("**{shown}...** (v{})", x["version"]);
        let Some(pos) = lines.iter().position(|l| l.contains(&needle) && (l.starts_with("- ✅") || l.starts_with("- ❌"))) else {
            continue; // global or deleted-host execution: never listed
        };
        if x["deleted"].as_bool().unwrap_or(false) {
            lines.remove(pos);
            while lines.get(pos).is_some_and(|l| l.starts_with("  - ⚠️")) {
                lines.remove(pos);
            }
        } else if cmd.chars().count() <= 50 {
            lines[pos] = lines[pos].replacen(&format!("**{shown}...**"), &format!("**{shown}**"), 1);
        }
    }

    // F26 rule 4: within one severity the findings run title A-Z (Python ran Z-A), so each run of
    // equal-severity blocks is reversed. Titles in the fixtures are unique.
    let first = lines.iter().position(|l| l.starts_with("### ["));
    let end = lines.iter().position(|l| l == "## Discovered Hosts").unwrap() - 2; // the "---" before it
    if let Some(first) = first {
        let sev = |l: &str| l[..l.find(']').unwrap()].to_string();
        let mut blocks: Vec<Vec<String>> = Vec::new();
        for l in &lines[first..end] {
            if l.starts_with("### [") {
                blocks.push(Vec::new());
            }
            blocks.last_mut().unwrap().push(l.clone());
        }
        let mut reordered: Vec<Vec<String>> = Vec::new();
        let mut run: Vec<Vec<String>> = Vec::new();
        for b in blocks {
            if run.last().is_some_and(|p| sev(&p[0]) != sev(&b[0])) {
                run.reverse();
                reordered.append(&mut run);
            }
            run.push(b);
        }
        run.reverse();
        reordered.append(&mut run);
        let tail = lines.split_off(end);
        lines.truncate(first);
        lines.extend(reordered.into_iter().flatten());
        lines.extend(tail);
    }
    lines.join("\n")
}

#[test]
fn report_golden() {
    let cases = common::fixture_dir("report");
    assert_eq!(cases.len(), 3, "mixed, empty and single");
    for (name, case) in cases {
        let c = common::db();
        let pid = seed(&c, &case["input"]);
        let got = mask_generated(&report::markdown(&c, pid).unwrap());
        let want = mask_generated(&apply_f26(&case["input"], case["output"].as_str().unwrap()));
        assert_eq!(got, want, "golden {name}");
    }
}

#[test]
fn generated_line_is_utc_timestamp_on_its_own_line() {
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    let md = report::markdown(&c, pid).unwrap();
    let line = md.lines().nth(2).unwrap();
    let ts = line.strip_prefix("**Generated:** ").unwrap().strip_suffix(" UTC").unwrap();
    let b = ts.as_bytes();
    assert_eq!(b.len(), 19, "{ts}");
    assert!(b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':' && b[16] == b':', "{ts}");
    assert_eq!(md.lines().nth(3), Some(""));
    assert!(md.lines().nth(4).unwrap().starts_with("**Project Created:** "));
    assert!(md.ends_with(&format!("*Report generated by Bars v{}*", env!("CARGO_PKG_VERSION"))));
    assert!(!md.ends_with('\n'));
}

#[test]
fn report_excludes_deleted_hosts_and_executions() {
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    let live = common::seed_host(&c, pid, "10.0.0.1");
    let gone = common::seed_host(&c, pid, "10.6.6.6");
    c.execute("UPDATE hosts SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", [gone]).unwrap();
    let item = common::seed_item(&c, Some(pid), "true");
    for (host, cmd, deleted) in [(live, "nmap live-run", false), (live, "nmap deleted-run", true), (gone, "nmap gone-host-run", false)] {
        c.execute(
            "INSERT INTO executions (item_id, host_id, command, status, exit_code, deleted_at)
             VALUES (?1, ?2, ?3, 'completed', 0, ?4)",
            params![item, host, cmd, deleted.then_some("2026-01-01 00:00:00.000")],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO findings (project_id, title, host_id) VALUES (?1, 'On gone host', ?2)",
        params![pid, gone],
    )
    .unwrap();

    let md = report::markdown(&c, pid).unwrap();
    assert!(md.contains("10.0.0.1") && md.contains("nmap live-run"));
    assert!(!md.contains("10.6.6.6"), "soft-deleted host listed");
    assert!(!md.contains("deleted-run"), "soft-deleted execution listed");
    assert!(!md.contains("gone-host-run"));
    assert!(!md.contains("**Affected:**"), "finding on a deleted host has no Affected");
}

#[test]
fn findings_sorted_severity_then_title_az() {
    // F26: Python sorted (severity, title) in reverse, so titles ran Z-A within a severity.
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    for (title, sev) in [
        ("Bravo", "high"), ("Zulu", "low"), ("alpha lowercase", "high"), ("Alpha", "high"),
        ("Charlie", "critical"), ("Delta", "medium"), ("Echo", "info"),
    ] {
        c.execute("INSERT INTO findings (project_id, title, severity) VALUES (?1, ?2, ?3)", params![pid, title, sev]).unwrap();
    }
    let md = report::markdown(&c, pid).unwrap();
    let order: Vec<&str> = md.lines().filter_map(|l| l.strip_prefix("### [")).collect();
    assert_eq!(
        order,
        ["Critical] Charlie", "High] Alpha", "High] Bravo", "High] alpha lowercase", "Medium] Delta", "Low] Zulu", "Informational] Echo"]
    );
}

#[test]
fn false_positive_and_deleted_findings_are_not_reported() {
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    c.execute("INSERT INTO findings (project_id, title, severity) VALUES (?1, 'Real', 'high')", [pid]).unwrap();
    c.execute("INSERT INTO findings (project_id, title, severity, status) VALUES (?1, 'FP', 'high', 'false_positive')", [pid]).unwrap();
    c.execute("INSERT INTO findings (project_id, title, severity, deleted_at) VALUES (?1, 'Del', 'high', '2026-01-01 00:00:00.000')", [pid]).unwrap();
    let md = report::markdown(&c, pid).unwrap();
    assert!(md.contains("identified **1** findings (1 high)."), "{md}");
    assert!(md.contains("| 0 | 1 | 0 | 0 | 0 | 1 |"));
    assert!(!md.contains("FP") && !md.contains("Del"));
}

#[test]
fn include_logs_toggle() {
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    let host = common::seed_host(&c, pid, "10.0.0.1");
    let item = common::seed_item(&c, Some(pid), "true");
    c.execute("INSERT INTO executions (item_id, host_id, command, status) VALUES (?1, ?2, 'whoami', 'completed')", [item, host]).unwrap();
    assert!(report::markdown(&c, pid).unwrap().contains("#### Execution History"));
    let off = report::markdown_with(&c, pid, false).unwrap();
    assert!(!off.contains("Execution History") && !off.contains("whoami"));
}

#[test]
fn alert_text_is_matched_text_else_unknown() {
    let c = common::db();
    let pid = common::seed_project(&c, "Corp");
    let host = common::seed_host(&c, pid, "10.0.0.1");
    let item = common::seed_item(&c, Some(pid), "true");
    c.execute(
        "INSERT INTO executions (item_id, host_id, command, status, alerts_triggered) VALUES (?1, ?2, 'x', 'completed', ?3)",
        params![item, host, r#"[{"matched_text":"M"},{"line":"L"},{"pattern":"p"}]"#],
    )
    .unwrap();
    let md = report::markdown(&c, pid).unwrap();
    assert!(md.contains("  - ⚠️ Alert: M\n  - ⚠️ Alert: Unknown\n  - ⚠️ Alert: Unknown"), "{md}");
}

#[test]
fn missing_project_is_an_error() {
    let c = common::db();
    assert!(report::markdown(&c, 99).is_err());
    let paths = Paths::under(&common::tmp("missing"));
    assert!(report::generate(&c, &paths, 99).is_err());
}

#[test]
fn file_name_pattern_and_traversal_safe() {
    let c = common::db();
    let paths = Paths::under(&common::tmp("filename"));
    let cases = [
        ("Corp Internal", "Corp_Internal"),
        ("../../etc/passwd", "______etc_passwd"),
        ("", "project"),
        ("ok-name_1", "ok-name_1"),
        (&"a".repeat(80), &"a".repeat(60)),
    ];
    for (name, safe) in cases {
        let pid = common::seed_project(&c, name);
        let path = report::generate(&c, &paths, pid).unwrap();
        assert_eq!(path.parent().unwrap(), paths.reports_dir(), "written outside the reports dir: {path:?}");
        let file = path.file_name().unwrap().to_str().unwrap();
        let rest = file.strip_prefix(&format!("report_p{pid}_{safe}_")).unwrap_or_else(|| panic!("{file}"));
        let ts = rest.strip_suffix(".md").unwrap();
        let b = ts.as_bytes();
        assert!(b.len() == 15 && b[8] == b'_' && ts.bytes().filter(|c| *c != b'_').all(|c| c.is_ascii_digit()), "{ts}");
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("# Penetration Test Report: "));
    }
}

#[test]
fn list_scoped_to_project() {
    let paths = Paths::under(&common::tmp("list"));
    let (p1, p12) = (1, 12); // list only reads file names, so no project rows are needed
    assert!(report::list(&paths, p1).unwrap().is_empty(), "no reports dir yet");

    let dir = paths.reports_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for name in [
        "report_p1_One_20260101_000000.md",
        "report_p1_One_20260102_000000.md",
        "report_p12_Twelve_20260101_000000.md",
        "report_p1_One_20260103_000000.pdf",
        "report_legacy_20260101_000000.md",
        "notes.txt",
    ] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let names = |ps: Vec<std::path::PathBuf>| -> Vec<String> {
        ps.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(
        names(report::list(&paths, p1).unwrap()),
        ["report_p1_One_20260102_000000.md", "report_p1_One_20260101_000000.md"],
        "newest first, only this project's .md files"
    );
    assert_eq!(names(report::list(&paths, p12).unwrap()), ["report_p12_Twelve_20260101_000000.md"]);
}

#[test]
fn generate_then_list_roundtrip() {
    let c = common::db();
    let paths = Paths::under(&common::tmp("roundtrip"));
    let pid = common::seed_project(&c, "Corp");
    let path = report::generate(&c, &paths, pid).unwrap();
    assert_eq!(report::list(&paths, pid).unwrap(), [path]);
}
