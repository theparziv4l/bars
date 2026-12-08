mod common;

use rusqlite::{Connection, params};
use rustabars::findings;
use rustabars::model::{Alert, FindingStatus, Severity};
use serde_json::{Value, json};

fn alert(severity: Severity, matched: &str) -> Alert {
    Alert { severity, pattern: "p".into(), matched_text: matched.into(), context_line: (!matched.is_empty()).then(|| format!("line: {matched}")) }
}

/// Project plus one item (named 'Item') with an optional finding template.
struct Fx {
    c: Connection,
    project: i64,
    item: i64,
}

fn fx(template: Option<Value>) -> Fx {
    let c = common::db();
    let project = common::seed_project(&c, "p");
    let item = common::seed_item(&c, Some(project), "echo hi");
    if let Some(t) = template {
        c.execute("UPDATE checklist_items SET finding_template = ?1 WHERE id = ?2", params![t.to_string(), item]).unwrap();
    }
    Fx { c, project, item }
}

fn execution(f: &Fx, host: Option<i64>) -> i64 {
    f.c.execute("INSERT INTO executions (item_id, host_id, command) VALUES (?1, ?2, 'x')", params![f.item, host]).unwrap();
    f.c.last_insert_rowid()
}

/// One run: a fresh execution, template read from the item.
fn ingest(f: &Fx, host: Option<i64>, alerts: &[Alert]) -> Vec<i64> {
    let t = f
        .c
        .query_row("SELECT finding_template FROM checklist_items WHERE id = ?1", [f.item], |r| r.get::<_, Option<String>>(0))
        .unwrap();
    let tmpl = t.map(|s| serde_json::from_str(&s).unwrap()).unwrap_or(Value::Null);
    let ex = execution(f, host);
    findings::ingest_alerts(&f.c, f.project, f.item, host, ex, alerts, &tmpl).unwrap()
}

fn live_count(c: &Connection) -> i64 {
    c.query_row("SELECT COUNT(*) FROM findings WHERE deleted_at IS NULL", [], |r| r.get(0)).unwrap()
}

#[test]
fn ingest_template_and_fallback() {
    let f = fx(Some(json!({
        "title": "  Anonymous FTP  ", "severity": "high", "description": "d", "cwe": "CWE-287",
        "cve": "CVE-1", "cvss_vector": "AV:N", "cvss_score": 7.5, "remediation": "fix", "references": ["http://x"],
    })));
    let ids = ingest(&f, None, &[alert(Severity::Low, "ftp anon")]);
    assert_eq!(ids.len(), 1);
    let fd = findings::get(&f.c, ids[0]).unwrap();
    assert_eq!(fd.title, "Anonymous FTP");
    assert_eq!(fd.severity, Severity::High); // template beats alert
    assert_eq!(fd.status, FindingStatus::Open);
    assert_eq!(fd.source, "alert");
    assert_eq!(fd.cwe.as_deref(), Some("CWE-287"));
    assert_eq!(fd.cve.as_deref(), Some("CVE-1"));
    assert_eq!(fd.cvss_vector.as_deref(), Some("AV:N"));
    assert_eq!(fd.cvss_score, Some(7.5));
    assert_eq!(fd.remediation.as_deref(), Some("fix"));
    assert_eq!(fd.description.as_deref(), Some("d"));
    assert_eq!(fd.references, json!(["http://x"]));
    assert_eq!(fd.evidence_text.as_deref(), Some("ftp anon"));
    assert_eq!(fd.item_id, Some(f.item));
    assert_eq!(fd.occurrences, 1);

    // No template: item name and alert severity.
    let g = fx(None);
    let ids = ingest(&g, None, &[alert(Severity::Critical, "boom")]);
    let fd = findings::get(&g.c, ids[0]).unwrap();
    assert_eq!(fd.title, "Item");
    assert_eq!(fd.severity, Severity::Critical);
    assert_eq!(fd.references, json!([]));
}

#[test]
fn ingest_dedupes_and_counts() {
    let f = fx(None);
    let host = common::seed_host(&f.c, f.project, "10.0.0.1");
    let first = ingest(&f, Some(host), &[alert(Severity::Medium, "one")]);
    assert_eq!(first.len(), 1);
    let again = ingest(&f, Some(host), &[alert(Severity::Medium, "two")]);
    assert!(again.is_empty());
    assert_eq!(live_count(&f.c), 1);
    let fd = findings::get(&f.c, first[0]).unwrap();
    assert_eq!(fd.occurrences, 2);
    assert_eq!(fd.evidence_text.as_deref(), Some("two"));
    let ex_latest: i64 = f.c.query_row("SELECT MAX(id) FROM executions", [], |r| r.get(0)).unwrap();
    assert_eq!(fd.execution_id, Some(ex_latest));
    // An empty match and no context line keeps the previous evidence.
    ingest(&f, Some(host), &[alert(Severity::Medium, "")]);
    let fd = findings::get(&f.c, first[0]).unwrap();
    assert_eq!(fd.occurrences, 3);
    assert_eq!(fd.evidence_text.as_deref(), Some("two"));
    // An empty match falls back to the context line (findings.py: matched_text or context_line).
    let mut a = alert(Severity::Medium, "");
    a.context_line = Some("whole line".into());
    ingest(&f, Some(host), &[a]);
    let fd = findings::get(&f.c, first[0]).unwrap();
    assert_eq!(fd.occurrences, 4);
    assert_eq!(fd.evidence_text.as_deref(), Some("whole line"));
}

#[test]
fn ingest_one_finding_per_title_per_run() {
    let f = fx(None);
    let ids = ingest(&f, None, &[alert(Severity::Low, "a"), alert(Severity::Low, "b"), alert(Severity::Low, "c")]);
    assert_eq!(ids.len(), 1);
    assert_eq!(findings::get(&f.c, ids[0]).unwrap().occurrences, 1);
}

#[test]
fn ingest_null_host_matches_null_host() {
    let f = fx(None);
    ingest(&f, None, &[alert(Severity::Low, "a")]);
    let again = ingest(&f, None, &[alert(Severity::Low, "a")]);
    assert!(again.is_empty());
    assert_eq!(live_count(&f.c), 1);
}

#[test]
fn per_host_distinct() {
    let f = fx(None);
    let h1 = common::seed_host(&f.c, f.project, "10.0.0.1");
    let h2 = common::seed_host(&f.c, f.project, "10.0.0.2");
    ingest(&f, Some(h1), &[alert(Severity::Low, "a")]);
    ingest(&f, Some(h2), &[alert(Severity::Low, "a")]);
    ingest(&f, None, &[alert(Severity::Low, "a")]);
    assert_eq!(live_count(&f.c), 3);
}

#[test]
fn ingest_worst_alert_wins() {
    let f = fx(None);
    let ids = ingest(&f, None, &[alert(Severity::Low, "weak"), alert(Severity::Critical, "bad"), alert(Severity::High, "mid")]);
    assert_eq!(ids.len(), 1);
    let fd = findings::get(&f.c, ids[0]).unwrap();
    assert_eq!(fd.severity, Severity::Critical);
    assert_eq!(fd.evidence_text.as_deref(), Some("bad"));
}

#[test]
fn ingest_escalates_only_open() {
    let f = fx(None);
    let ids = ingest(&f, None, &[alert(Severity::Medium, "a")]);
    let id = ids[0];
    // Worse run raises, milder run never lowers.
    ingest(&f, None, &[alert(Severity::Critical, "a")]);
    assert_eq!(findings::get(&f.c, id).unwrap().severity, Severity::Critical);
    ingest(&f, None, &[alert(Severity::Low, "a")]);
    assert_eq!(findings::get(&f.c, id).unwrap().severity, Severity::Critical);

    // Triaged: operator severity sticks, occurrences still count.
    findings::update(&f.c, id, &json!({"status": "accepted", "severity": "low"})).unwrap();
    ingest(&f, None, &[alert(Severity::Critical, "a")]);
    ingest(&f, None, &[alert(Severity::Critical, "a")]);
    let fd = findings::get(&f.c, id).unwrap();
    assert_eq!(fd.severity, Severity::Low);
    assert_eq!(fd.occurrences, 5);
}

#[test]
fn ingest_soft_deleted_is_not_matched() {
    let f = fx(None);
    let first = ingest(&f, None, &[alert(Severity::Low, "a")]);
    findings::delete(&f.c, first[0]).unwrap();
    let second = ingest(&f, None, &[alert(Severity::Low, "a")]);
    assert_eq!(second.len(), 1);
    assert_ne!(second[0], first[0]);
}

#[test]
fn ingest_severity_aliases_and_unknown_template() {
    let f = fx(Some(json!({"severity": "warning"})));
    let ids = ingest(&f, None, &[alert(Severity::Critical, "a")]);
    assert_eq!(findings::get(&f.c, ids[0]).unwrap().severity, Severity::Medium);
    let g = fx(Some(json!({"severity": "bogus"})));
    let ids = ingest(&g, None, &[alert(Severity::Critical, "a")]);
    assert_eq!(findings::get(&g.c, ids[0]).unwrap().severity, Severity::Info);
    // Empty template severity falls through to the alert's.
    let h = fx(Some(json!({"severity": ""})));
    let ids = ingest(&h, None, &[alert(Severity::High, "a")]);
    assert_eq!(findings::get(&h.c, ids[0]).unwrap().severity, Severity::High);
}

#[test]
fn ingest_no_alerts_is_noop() {
    let f = fx(None);
    assert!(ingest(&f, None, &[]).is_empty());
    assert_eq!(live_count(&f.c), 0);
}

#[test]
fn ingest_rolls_back_on_error() {
    let f = fx(None);
    let ex = execution(&f, None);
    // A missing item breaks the FK on insert: nothing may remain.
    let r = findings::ingest_alerts(&f.c, f.project, 9999, None, ex, &[alert(Severity::Low, "a")], &Value::Null);
    assert!(r.is_err());
    assert_eq!(live_count(&f.c), 0);
}

#[test]
fn create_manual_finding() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let id = findings::create(&c, p, &json!({"title": "XSS", "host_id": h, "cvss_score": 5.5, "references": ["a", "b"]})).unwrap();
    let f = findings::get(&c, id).unwrap();
    assert_eq!(f.title, "XSS");
    assert_eq!(f.severity, Severity::Info);
    assert_eq!(f.status, FindingStatus::Open);
    assert_eq!(f.source, "manual");
    assert_eq!(f.occurrences, 1);
    assert_eq!(f.host_id, Some(h));
    assert_eq!(f.cvss_score, Some(5.5));
    assert_eq!(f.references, json!(["a", "b"]));

    let id2 = findings::create(&c, p, &json!({"title": "T", "severity": "high", "status": "confirmed", "source": "alert"})).unwrap();
    let f2 = findings::get(&c, id2).unwrap();
    assert_eq!((f2.severity, f2.status), (Severity::High, FindingStatus::Confirmed));
    assert_eq!(f2.source, "manual"); // forced
}

#[test]
fn create_validates() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    assert!(findings::create(&c, p, &json!({})).is_err());
    assert!(findings::create(&c, p, &json!({"title": ""})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "x".repeat(501)})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "x".repeat(500)})).is_ok());
    assert!(findings::create(&c, p, &json!({"title": "t", "severity": "nope"})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "t", "status": "nope"})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "t", "host_id": 999})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "t", "service_id": 999})).is_err());
    assert!(findings::create(&c, p, &json!({"title": "t", "references": "x"})).is_err());
    assert!(findings::create(&c, 999, &json!({"title": "t"})).is_err());
    assert_eq!(live_count(&c), 1);
}

#[test]
fn get_hides_deleted() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    assert!(findings::get(&c, 1).is_err());
    let id = findings::create(&c, p, &json!({"title": "t"})).unwrap();
    findings::delete(&c, id).unwrap();
    assert!(findings::get(&c, id).is_err());
}

#[test]
fn delete_soft_idempotent() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = findings::create(&c, p, &json!({"title": "t"})).unwrap();
    findings::delete(&c, id).unwrap();
    let first: String = c.query_row("SELECT deleted_at FROM findings WHERE id = ?1", [id], |r| r.get(0)).unwrap();
    findings::delete(&c, id).unwrap();
    findings::delete(&c, 9999).unwrap();
    let second: String = c.query_row("SELECT deleted_at FROM findings WHERE id = ?1", [id], |r| r.get(0)).unwrap();
    assert_eq!(first, second);
    assert!(findings::list(&c, p).unwrap().is_empty());
}

#[test]
fn update_provided_fields_only() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let id = findings::create(&c, p, &json!({"title": "t", "description": "d", "cwe": "CWE-1", "host_id": h})).unwrap();
    findings::update(&c, id, &json!({"severity": "high", "notes": "n", "cwe": null, "host_id": null, "references": ["r"]})).unwrap();
    let f = findings::get(&c, id).unwrap();
    assert_eq!(f.severity, Severity::High);
    assert_eq!(f.notes.as_deref(), Some("n"));
    assert_eq!(f.cwe, None); // nullable: explicit null clears
    assert_eq!(f.host_id, None);
    assert_eq!(f.references, json!(["r"]));
    assert_eq!(f.title, "t");
    assert_eq!(f.description.as_deref(), Some("d")); // untouched

    // Not editable.
    findings::update(&c, id, &json!({"source": "alert", "occurrences": 9, "evidence_text": "e", "item_id": 1, "execution_id": 1})).unwrap();
    let f = findings::get(&c, id).unwrap();
    assert_eq!((f.source.as_str(), f.occurrences, f.evidence_text, f.item_id, f.execution_id), ("manual", 1, None, None, None));
}

#[test]
fn update_null_title_errors() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = findings::create(&c, p, &json!({"title": "t", "severity": "low"})).unwrap();
    for patch in [json!({"title": null}), json!({"severity": null}), json!({"status": null}), json!({"references": null})] {
        assert!(findings::update(&c, id, &patch).is_err(), "{patch}");
    }
    assert!(findings::update(&c, id, &json!({"title": ""})).is_err());
    assert!(findings::update(&c, id, &json!({"severity": "nope"})).is_err());
    assert!(findings::update(&c, 9999, &json!({"notes": "x"})).is_err());
    // A failed patch changes nothing.
    assert!(findings::update(&c, id, &json!({"notes": "kept?", "title": null})).is_err());
    let f = findings::get(&c, id).unwrap();
    assert_eq!((f.title.as_str(), f.severity, f.notes), ("t", Severity::Low, None));
}

#[test]
fn update_bumps_updated_at() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = findings::create(&c, p, &json!({"title": "t"})).unwrap();
    c.execute("UPDATE findings SET updated_at = '2000-01-01 00:00:00.000'", []).unwrap();
    findings::update(&c, id, &json!({"notes": "n"})).unwrap();
    assert!(findings::get(&c, id).unwrap().updated_at.as_str() > "2000-01-01 00:00:00.000");
}

#[test]
fn f27_list_not_capped_and_sorted() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let q = common::seed_project(&c, "q");
    for i in 0..250 {
        findings::create(&c, p, &json!({"title": format!("f{i}"), "severity": "low"})).unwrap();
    }
    let crit = findings::create(&c, p, &json!({"title": "old critical", "severity": "critical"})).unwrap();
    findings::create(&c, q, &json!({"title": "other project"})).unwrap();
    c.execute("UPDATE findings SET updated_at = '2001-01-01 00:00:00.000' WHERE id = ?1", [crit]).unwrap();
    let all = findings::list(&c, p).unwrap();
    assert_eq!(all.len(), 251);
    assert_eq!(all[0].id, crit); // severity beats recency
}

#[test]
fn list_order_ties_and_filters() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let a = findings::create(&c, p, &json!({"title": "a", "severity": "high"})).unwrap();
    let b = findings::create(&c, p, &json!({"title": "b", "severity": "high", "host_id": h})).unwrap();
    let m = findings::create(&c, p, &json!({"title": "m", "severity": "medium", "status": "confirmed"})).unwrap();
    let gone = findings::create(&c, p, &json!({"title": "gone"})).unwrap();
    findings::delete(&c, gone).unwrap();
    c.execute("UPDATE findings SET updated_at = '2020-01-01 00:00:00.000'", []).unwrap();
    // Same severity, same updated_at: id descending.
    let ids: Vec<i64> = findings::list(&c, p).unwrap().iter().map(|f| f.id).collect();
    assert_eq!(ids, vec![b, a, m]);
    let by = |s, st, host| findings::list_filtered(&c, p, s, st, host).unwrap().iter().map(|f| f.id).collect::<Vec<_>>();
    assert_eq!(by(Some(Severity::High), None, None), vec![b, a]);
    assert_eq!(by(None, Some(FindingStatus::Confirmed), None), vec![m]);
    assert_eq!(by(None, None, Some(h)), vec![b]);
}

#[test]
fn summary_excludes_false_positive() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let mk = |sev: &str, st: &str| findings::create(&c, p, &json!({"title": "t", "severity": sev, "status": st})).unwrap();
    mk("critical", "open");
    mk("high", "remediated");
    mk("high", "accepted");
    mk("low", "confirmed");
    mk("critical", "false_positive");
    let gone = mk("info", "open");
    findings::delete(&c, gone).unwrap();
    let s = findings::summary(&c, p).unwrap();
    assert_eq!((s.critical, s.high, s.medium, s.low, s.info, s.total), (1, 2, 0, 1, 0, 4));
    let empty = findings::summary(&c, p + 1).unwrap();
    assert_eq!(empty.total, 0);
}
