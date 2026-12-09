//! `--old-version-db`: copying a Bars (Python) database into a fresh Rustabars one.

mod common;

use common::{db, tmp};
use rusqlite::Connection;
use rustabars::legacy;
use std::path::PathBuf;

fn old_db() -> PathBuf {
    let path = tmp("legacy").join("pentest_toolbox.db");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(include_str!("fixtures/bars_old.sql")).unwrap();
    path
}

fn ids(c: &Connection, sql: &str) -> Vec<i64> {
    c.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn one<T: rusqlite::types::FromSql>(c: &Connection, sql: &str) -> T {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn copies_the_needed_tables_and_leaves_sync_and_auth_behind() {
    let old = old_db();
    let before = std::fs::read(&old).unwrap();
    let c = db();
    let report = legacy::import(&c, &old).unwrap();

    // The old file is opened read-only.
    assert_eq!(std::fs::read(&old).unwrap(), before);
    for t in ["users", "sync_events", "sync_cursors", "sync_peers", "checklist_claims", "project_members", "findings"] {
        let n: i64 = one(&c, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name = '{t}'"));
        assert_eq!(n, 0, "{t} must not be created");
    }

    // Ids are kept, enums lower-cased, timestamps in Rustabars' millisecond form.
    assert_eq!(one::<String>(&c, "SELECT status FROM projects WHERE id = 7"), "active");
    assert_eq!(one::<String>(&c, "SELECT created_at FROM projects WHERE id = 7"), "2026-05-13 20:49:49.129");
    assert_eq!(one::<String>(&c, "SELECT status FROM executions WHERE id = 100"), "completed");
    assert_eq!(one::<String>(&c, "SELECT name FROM ad_domains WHERE id = 3"), "corp.local");
    assert_eq!(one::<String>(&c, "SELECT \"key\" FROM library_variables"), "wordlist");
    assert_eq!(one::<String>(&c, "SELECT value FROM execution_outputs WHERE execution_id = 100"), "[\"445\"]");
    assert_eq!(one::<i64>(&c, "SELECT execution_id FROM discovered_files WHERE id = 1"), 100);
    assert_eq!(one::<String>(&c, "SELECT flow_execution_id FROM executions WHERE id = 100"), "11111111-2222-3333-4444-555555555555");

    // Soft-deleted groups, items and variables are gone, and so is everything that hung off them.
    assert_eq!(ids(&c, "SELECT id FROM checklist_groups ORDER BY id"), [5, 6]);
    assert_eq!(ids(&c, "SELECT id FROM checklist_items ORDER BY id"), [20]);
    assert_eq!(ids(&c, "SELECT id FROM flow_steps"), [1]);
    // A variable on a host that is gone goes with it rather than turning global.
    assert_eq!(ids(&c, "SELECT id FROM project_variables ORDER BY id"), [1, 3]);

    // The duplicate live host is merged into the one kept: its services, runs and variables move.
    assert_eq!(ids(&c, "SELECT id FROM hosts"), [11]);
    assert_eq!(ids(&c, "SELECT host_id FROM services ORDER BY id"), [11, 11]);
    assert_eq!(ids(&c, "SELECT id FROM executions ORDER BY id"), [100, 102]);
    assert_eq!(one::<i64>(&c, "SELECT host_id FROM executions WHERE id = 102"), 11);
    assert_eq!(one::<i64>(&c, "SELECT host_id FROM project_variables WHERE id = 3"), 11);

    // Search indexes are filled, and new rows get ids above the copied ones.
    assert_eq!(ids(&c, "SELECT rowid FROM executions_fts WHERE executions_fts MATCH 'microsoft'"), [100]);
    c.execute("INSERT INTO projects (name) VALUES ('new')", []).unwrap();
    assert_eq!(c.last_insert_rowid(), 8);

    let hosts = report.iter().find(|r| r.table == "hosts").unwrap();
    assert_eq!((hosts.copied, hosts.skipped), (1, 1));
    let items = report.iter().find(|r| r.table == "checklist_items").unwrap();
    assert_eq!((items.copied, items.skipped), (1, 2));
}

#[test]
fn refuses_a_database_that_already_has_data() {
    let old = old_db();
    let c = db();
    common::seed_project(&c, "mine");
    let e = legacy::import(&c, &old).expect_err("must refuse");
    assert!(format!("{e:#}").contains("already has data"), "{e:#}");
    assert_eq!(one::<i64>(&c, "SELECT COUNT(*) FROM projects"), 1);
    assert_eq!(one::<i64>(&c, "SELECT COUNT(*) FROM hosts"), 0);
}

#[test]
fn refuses_a_missing_file_without_creating_it() {
    let path = tmp("legacy-missing").join("nope.db");
    let e = legacy::import(&db(), &path).expect_err("must refuse");
    assert!(format!("{e:#}").contains("nope.db"), "{e:#}");
    assert!(!path.exists());
}

#[test]
fn refuses_a_file_that_is_not_a_bars_database() {
    let path = tmp("legacy-other").join("other.db");
    Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (x)").unwrap();
    let e = legacy::import(&db(), &path).expect_err("must refuse");
    assert!(format!("{e:#}").contains("not a Bars database"), "{e:#}");
}

/// A path with URI-special characters still opens.
#[test]
fn opens_paths_with_uri_characters() {
    let src = old_db();
    let path = tmp("legacy-uri").join("odd ?#%name.db");
    std::fs::copy(&src, &path).unwrap();
    legacy::import(&db(), &path).unwrap();
}
