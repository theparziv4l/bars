//! Database open, pragmas, schema, and the app's on-disk paths. Owned by the orchestrator.

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

const SCHEMA: &str = include_str!("schema.sql");
const SCHEMA_VERSION: i64 = 3;

/// v1 -> v2: the findings, evidence and alerts features were removed. Dropping `findings` takes its
/// indexes and `trg_findings_updated` with it; nothing else references `alerts_triggered`.
const V1_TO_V2: &str = "DROP TABLE IF EXISTS evidence;
    DROP TABLE IF EXISTS findings;
    ALTER TABLE executions DROP COLUMN alerts_triggered;
    PRAGMA user_version = 2;";

/// v2 -> v3: 0 means "use global default_timeout setting"; migrate items on the old hardcoded 3600 default.
const V2_TO_V3: &str = "UPDATE checklist_items SET timeout = 0 WHERE timeout = 3600;
    PRAGMA user_version = 3;";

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
    pub fn tmp_dir(&self) -> PathBuf {
        self.data.join("storage/tmp")
    }

    pub fn ensure(&self) -> Result<()> {
        for d in [self.data.clone(), self.projects.clone(), self.tmp_dir()] {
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

/// Busy retries on top of the connection's busy timeout (so up to ~15 s of waiting in all).
const BUSY_RETRIES: u32 = 2;

/// True when `e` is (or wraps) SQLITE_BUSY or SQLITE_LOCKED.
pub fn is_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(f, _))
                if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    })
}

/// Runs `f`, retrying a few times when it fails with SQLITE_BUSY. `f` must have no effect when it
/// fails (a single statement, or a transaction that rolled back). Blocks the calling thread.
pub fn retry_busy<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 0;
    loop {
        match f() {
            Err(e) if is_busy(&e) && attempt < BUSY_RETRIES => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100 * u64::from(attempt)));
            }
            r => return r,
        }
    }
}

/// Runs `f` all-or-nothing and takes the write lock up front. Outside a transaction that is
/// `BEGIN IMMEDIATE` (retried on busy), so no other connection can commit between the first read
/// and the first write: a plain deferred transaction or savepoint would fail such a write at once
/// with BUSY_SNAPSHOT, which the busy timeout does not retry. Inside a transaction it is a
/// savepoint called `name`, so `atomic` calls nest.
pub fn atomic<T>(c: &Connection, name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let outer = c.is_autocommit();
    if outer {
        retry_busy(|| Ok(c.execute_batch("BEGIN IMMEDIATE")?))?;
    } else {
        c.execute_batch(&format!("SAVEPOINT {name}"))?;
    }
    let (commit, rollback) = if outer {
        ("COMMIT".to_string(), "ROLLBACK".to_string())
    } else {
        (format!("RELEASE {name}"), format!("ROLLBACK TO {name}; RELEASE {name}"))
    };
    let result = f().and_then(|v| c.execute_batch(&commit).map(|()| v).map_err(Into::into));
    if result.is_err() {
        let _ = c.execute_batch(&rollback);
    }
    result
}

/// A write transaction that takes the write lock when it starts (retried when busy), for code
/// that reads and then writes: see [`atomic`] for why a deferred transaction is not enough.
/// Commit with `tx.commit()`; dropping it rolls back.
pub fn write_tx(c: &Connection) -> Result<rusqlite::Transaction<'_>> {
    retry_busy(|| Ok(rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?))
}

/// In-memory database with the full schema (tests).
pub fn open_memory() -> Result<Connection> {
    init(Connection::open_in_memory()?)
}

fn init(c: Connection) -> Result<Connection> {
    c.pragma_update(None, "foreign_keys", "ON")?;
    c.busy_timeout(std::time::Duration::from_millis(5000))?;
    // Only a new or outdated database needs any DDL; re-running it (and writing user_version) on
    // every open would take the write lock and stall behind any running writer.
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        bail!("database was created by a newer Rustabars (schema version {version}; this build reads up to {SCHEMA_VERSION})");
    }
    if version == 0 {
        c.execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA}; PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"))
            .context("apply schema")?;
    } else {
        if version == 1 {
            // All-or-nothing; re-check under the write lock in case another process upgraded first.
            atomic(&c, "upgrade_v2", || {
                let now: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                if now == 1 {
                    c.execute_batch(V1_TO_V2)?;
                }
                Ok(())
            })
            .context("upgrade schema to v2")?;
        }
        if version <= 2 {
            atomic(&c, "upgrade_v3", || {
                let now: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                if now == 2 {
                    c.execute_batch(V2_TO_V3)?;
                }
                Ok(())
            })
            .context("upgrade schema to v3")?;
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_db(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustabars-db-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("t.db")
    }

    #[test]
    fn a_database_from_a_newer_build_is_refused() {
        let path = file_db("newer");
        drop(open(&path).unwrap());
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        }
        let e = open(&path).expect_err("must refuse");
        assert!(format!("{e:#}").contains("database was created by a newer Rustabars"), "{e:#}");
        // The version it knows still opens, and nothing was changed.
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION).unwrap();
        }
        open(&path).unwrap();
    }

    /// An outermost `atomic` holds the write lock from its first statement on.
    #[test]
    fn atomic_takes_the_write_lock_before_reading() {
        let path = file_db("lock");
        let (a, b) = (open(&path).unwrap(), open(&path).unwrap());
        b.busy_timeout(std::time::Duration::ZERO).unwrap();
        let other_writer_blocked = atomic(&a, "t", || {
            let _: i64 = a.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
            Ok(b.execute_batch("BEGIN IMMEDIATE").is_err())
        })
        .unwrap();
        assert!(other_writer_blocked);
        b.execute_batch("BEGIN IMMEDIATE; COMMIT").expect("lock released after atomic");
    }

    #[test]
    fn write_tx_takes_the_write_lock_at_once() {
        let path = file_db("tx");
        let (a, b) = (open(&path).unwrap(), open(&path).unwrap());
        b.busy_timeout(std::time::Duration::ZERO).unwrap();
        let tx = write_tx(&a).unwrap();
        assert!(b.execute_batch("BEGIN IMMEDIATE").is_err());
        tx.commit().unwrap();
        b.execute_batch("BEGIN IMMEDIATE; COMMIT").expect("lock released after commit");
    }

    #[test]
    fn atomic_rolls_back_on_error_and_nests_as_a_savepoint() {
        let c = open_memory().unwrap();
        let r: Result<()> = atomic(&c, "outer", || {
            c.execute("INSERT INTO projects (name) VALUES ('kept')", [])?;
            let inner: Result<()> = atomic(&c, "inner", || {
                c.execute("INSERT INTO projects (name) VALUES ('lost')", [])?;
                anyhow::bail!("boom")
            });
            assert!(inner.is_err());
            Ok(())
        });
        r.unwrap();
        let names: Vec<String> =
            c.prepare("SELECT name FROM projects").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(names, ["kept"]);
        assert!(c.is_autocommit());
    }

    #[test]
    fn retry_busy_retries_only_busy_errors() {
        let busy = || -> Result<()> {
            Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None).into())
        };
        let mut calls = 0;
        let r = retry_busy(|| {
            calls += 1;
            if calls < 3 { busy().map(|()| 0) } else { Ok(calls) }
        });
        assert_eq!(r.unwrap(), 3);
        let mut calls = 0;
        let r: Result<()> = retry_busy(|| {
            calls += 1;
            anyhow::bail!("not busy")
        });
        assert!(r.is_err());
        assert_eq!(calls, 1);
        let mut calls = 0;
        let r: Result<()> = retry_busy(|| {
            calls += 1;
            busy()
        });
        assert!(is_busy(&r.unwrap_err()));
        assert_eq!(calls, 1 + BUSY_RETRIES);
    }

    #[test]
    fn v2_upgrades_to_v3_and_converts_default_timeout() {
        let path = file_db("v2_to_v3");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(&format!("BEGIN IMMEDIATE; {SCHEMA}; PRAGMA user_version = 2; COMMIT;")).unwrap();
            c.execute("INSERT INTO checklist_groups (name) VALUES ('G')", []).unwrap();
            let gid = c.last_insert_rowid();
            c.execute("INSERT INTO checklist_items (group_id, name, command_template, timeout) VALUES (?1, 'def', 'echo 1', 3600)", [gid]).unwrap();
            c.execute("INSERT INTO checklist_items (group_id, name, command_template, timeout) VALUES (?1, 'custom', 'echo 2', 600)", [gid]).unwrap();
        }
        let c = open(&path).unwrap();
        let ver: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(ver, 3);
        let def_t: i64 = c.query_row("SELECT timeout FROM checklist_items WHERE name = 'def'", [], |r| r.get(0)).unwrap();
        let custom_t: i64 = c.query_row("SELECT timeout FROM checklist_items WHERE name = 'custom'", [], |r| r.get(0)).unwrap();
        assert_eq!(def_t, 0);
        assert_eq!(custom_t, 600);
        let gid: i64 = c.query_row("SELECT id FROM checklist_groups WHERE name = 'G'", [], |r| r.get(0)).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'new', 'echo 3')", [gid]).unwrap();
        let new_t: i64 = c.query_row("SELECT timeout FROM checklist_items WHERE name = 'new'", [], |r| r.get(0)).unwrap();
        assert_eq!(new_t, 0);
    }
}
