//! Shared test helpers. Owned by the orchestrator (Task 1).
#![allow(dead_code)]

use rusqlite::{Connection, params};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Fresh in-memory database with the full schema.
pub fn db() -> Connection {
    rustabars::db::open_memory().expect("open memory db")
}

/// Fresh, empty directory under the system temp dir, unique per call.
pub fn tmp(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rustabars-test-{}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create tmp dir");
    dir
}

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Parse `tests/fixtures/<rel>` as JSON.
pub fn fixture(rel: &str) -> Value {
    let path = fixtures_root().join(rel);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every `*.json` file in `tests/fixtures/<rel>`, sorted by file name.
pub fn fixture_dir(rel: &str) -> Vec<(String, Value)> {
    let dir = fixtures_root().join(rel);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|n| {
            let v = fixture(&format!("{rel}/{n}"));
            (n, v)
        })
        .collect()
}

pub fn seed_project(c: &Connection, name: &str) -> i64 {
    c.execute("INSERT INTO projects (name) VALUES (?1)", params![name]).unwrap();
    c.last_insert_rowid()
}

/// Creates a checklist group (library when project_id is None) and one item in it.
pub fn seed_item(c: &Connection, project_id: Option<i64>, command: &str) -> i64 {
    c.execute(
        "INSERT INTO checklist_groups (project_id, name, is_template) VALUES (?1, 'Group', ?2)",
        params![project_id, project_id.is_none()],
    )
    .unwrap();
    let group_id = c.last_insert_rowid();
    c.execute(
        "INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Item', ?2)",
        params![group_id, command],
    )
    .unwrap();
    c.last_insert_rowid()
}

pub fn seed_host(c: &Connection, project_id: i64, ip: &str) -> i64 {
    c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, ?2)", params![project_id, ip]).unwrap();
    c.last_insert_rowid()
}
