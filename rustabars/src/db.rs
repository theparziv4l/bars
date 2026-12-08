//! Database open, pragmas, schema, and the app's on-disk paths. Owned by the orchestrator.

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

const SCHEMA: &str = include_str!("schema.sql");

/// Where the app keeps its data and where project folders live.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub projects: PathBuf,
}

impl Paths {
    /// data: $RUSTABARS_DATA, else $XDG_DATA_HOME/rustabars, else ~/.local/share/rustabars.
    /// projects: $PROJECTS_BASE_PATH, else ~/Pentests (same default as Python).
    pub fn from_env() -> Paths {
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = env("HOME").unwrap_or_else(|| PathBuf::from("."));
        let data = env("RUSTABARS_DATA")
            .or_else(|| env("XDG_DATA_HOME").map(|d| d.join("rustabars")))
            .unwrap_or_else(|| home.join(".local/share/rustabars"));
        let projects = env("PROJECTS_BASE_PATH").unwrap_or_else(|| home.join("Pentests"));
        Paths { data, projects }
    }

    /// Test layout: data = root/data, projects = root/projects.
    pub fn under(root: &Path) -> Paths {
        Paths { data: root.join("data"), projects: root.join("projects") }
    }

    pub fn db_file(&self) -> PathBuf {
        self.data.join("rustabars.db")
    }
    pub fn evidence_dir(&self) -> PathBuf {
        self.data.join("storage/evidence")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.data.join("storage/tmp")
    }
    pub fn reports_dir(&self) -> PathBuf {
        self.data.join("reports")
    }

    pub fn ensure(&self) -> Result<()> {
        for d in [self.data.clone(), self.projects.clone(), self.evidence_dir(), self.tmp_dir(), self.reports_dir()] {
            std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(())
    }
}

/// Opens (creating if needed) the database file and applies pragmas and schema.
pub fn open(path: &Path) -> Result<Connection> {
    let c = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    c.pragma_update(None, "synchronous", "NORMAL")?;
    init(c)
}

/// In-memory database with the full schema (tests).
pub fn open_memory() -> Result<Connection> {
    init(Connection::open_in_memory()?)
}

fn init(c: Connection) -> Result<Connection> {
    c.pragma_update(None, "foreign_keys", "ON")?;
    c.busy_timeout(std::time::Duration::from_millis(5000))?;
    // Only a new database needs the schema; re-running the DDL (and writing user_version)
    // on every open would take the write lock and stall behind any running writer.
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 0 {
        c.execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA}; PRAGMA user_version = 1; COMMIT;")).context("apply schema")?;
    }
    Ok(c)
}
