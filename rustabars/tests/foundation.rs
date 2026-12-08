mod common;

use rusqlite::params;
use rustabars::model::{ExecStatus, FindingStatus, FlowStatus, OnFailure, ProjectStatus, Severity, TargetMode, ip_sort_key};
use std::str::FromStr;

#[test]
fn schema_applies_twice() {
    let dir = common::tmp("schema");
    let path = dir.join("t.db");
    drop(rustabars::db::open(&path).unwrap());
    let c = rustabars::db::open(&path).unwrap();
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 1);
    let fk: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
    assert_eq!(fk, 1);
    let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn host_unique_live_ip() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    assert!(c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.1')", [p]).is_err());
    c.execute("UPDATE hosts SET deleted_at = 'x' WHERE id = ?1", [h]).unwrap();
    c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.1')", [p]).unwrap();
    c.execute("INSERT INTO hosts (project_id) VALUES (?1)", [p]).unwrap();
    c.execute("INSERT INTO hosts (project_id) VALUES (?1)", [p]).unwrap();
}

#[test]
fn project_delete_cascades() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let item = common::seed_item(&c, Some(p), "echo hi");
    c.execute(
        "INSERT INTO executions (item_id, host_id, command) VALUES (?1, ?2, 'echo hi')",
        params![item, h],
    )
    .unwrap();
    c.execute("DELETE FROM projects WHERE id = ?1", [p]).unwrap();
    for t in ["hosts", "checklist_groups", "checklist_items", "executions"] {
        let n: i64 = c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{t}");
    }
}

#[test]
fn fts_trigram_substring() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let item = common::seed_item(&c, Some(p), "nmap");
    c.execute(
        "INSERT INTO executions (item_id, command, stdout) VALUES (?1, 'nmap', '10.10.14.200 open')",
        [item],
    )
    .unwrap();
    let n: i64 = c
        .query_row("SELECT COUNT(*) FROM executions_fts WHERE executions_fts MATCH '\"0.14.2\"'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

fn roundtrip<T: FromStr + PartialEq + std::fmt::Debug + Copy>(all: &[T], s: impl Fn(T) -> &'static str) {
    for &v in all {
        assert_eq!(T::from_str(s(v)).ok(), Some(v));
    }
}

#[test]
fn enum_roundtrip() {
    use ExecStatus as E;
    roundtrip(&[E::Pending, E::Running, E::Completed, E::Failed, E::Timeout, E::Cancelled], E::as_str);
    use FlowStatus as F;
    roundtrip(&[F::Pending, F::Running, F::Paused, F::Completed, F::Failed, F::Cancelled], F::as_str);
    use ProjectStatus as P;
    roundtrip(&[P::Planning, P::Active, P::Paused, P::Completed, P::Archived], P::as_str);
    use Severity as S;
    roundtrip(&[S::Info, S::Low, S::Medium, S::High, S::Critical], S::as_str);
    use FindingStatus as FS;
    roundtrip(&[FS::Open, FS::Confirmed, FS::Remediated, FS::Accepted, FS::FalsePositive], FS::as_str);
    roundtrip(&[OnFailure::Stop, OnFailure::Continue, OnFailure::SkipRemaining], OnFailure::as_str);
    roundtrip(&[TargetMode::Inherit, TargetMode::All, TargetMode::Filtered, TargetMode::Single], TargetMode::as_str);
    assert_eq!(FS::FalsePositive.as_str(), "false_positive");
    assert!(S::Critical > S::High && S::Low > S::Info);
    assert!(E::Timeout.is_terminal() && !E::Running.is_terminal());
}

#[test]
fn enum_sql_roundtrip() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    c.execute("UPDATE projects SET status = ?1 WHERE id = ?2", params![ProjectStatus::Active, p]).unwrap();
    let s: ProjectStatus = c.query_row("SELECT status FROM projects WHERE id = ?1", [p], |r| r.get(0)).unwrap();
    assert_eq!(s, ProjectStatus::Active);
}

#[test]
fn ip_sort_numeric() {
    let mut v = vec!["10.0.0.10", "host", "10.0.0.9", "::1"];
    v.sort_by_key(|s| ip_sort_key(s));
    assert_eq!(v, vec!["10.0.0.9", "10.0.0.10", "::1", "host"]);
}

#[test]
fn row_structs_load() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let item = common::seed_item(&c, Some(p), "echo");
    let project = c
        .query_row("SELECT * FROM projects WHERE id = ?1", [p], rustabars::model::Project::from_row)
        .unwrap();
    assert_eq!(project.name, "p");
    assert_eq!(project.status, ProjectStatus::Planning);
    let host = c.query_row("SELECT * FROM hosts WHERE id = ?1", [h], rustabars::model::Host::from_row).unwrap();
    assert_eq!(host.ip_address.as_deref(), Some("10.0.0.1"));
    assert!(host.tags.is_array());
    let it = c
        .query_row("SELECT * FROM checklist_items WHERE id = ?1", [item], rustabars::model::ChecklistItem::from_row)
        .unwrap();
    assert_eq!(it.command_template, "echo");
    assert_eq!(it.timeout, 3600);
}

#[test]
fn paths_under_root() {
    let root = common::tmp("paths");
    let p = rustabars::db::Paths::under(&root);
    p.ensure().unwrap();
    assert!(p.evidence_dir().is_dir() && p.tmp_dir().is_dir() && p.reports_dir().is_dir());
    assert!(p.db_file().starts_with(&p.data));
}

#[test]
fn open_existing_db_does_not_need_write_lock() {
    let dir = common::tmp("openlock");
    let path = dir.join("t.db");
    drop(rustabars::db::open(&path).unwrap());
    let writer = rustabars::db::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO projects (name) VALUES ('p');").unwrap();
    let t = std::time::Instant::now();
    let second = rustabars::db::open(&path).expect("open while another connection holds the write lock");
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "open waited on the write lock");
    let v: i64 = second.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, 1);
    writer.execute_batch("COMMIT").unwrap();
}
