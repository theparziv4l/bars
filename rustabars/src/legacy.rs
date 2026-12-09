//! `--old-version-db`: copy a Bars (Python) database into an empty Rustabars database.
//!
//! Only the tables Rustabars has are read, and only the columns both sides share. Users, project
//! members, checklist claims, findings, evidence and the sync tables (sync_events, sync_cursors,
//! sync_peers) are left behind, as are public ids, user ids and alerts. Ids are kept, so every
//! reference stays as it was. Rows Rustabars cannot hold are skipped and counted: soft-deleted
//! groups, items and variables (Rustabars deletes those for real) and a second live host with the
//! same IP (its rows move to the host kept). Anything left pointing at a skipped row is treated as
//! if that row had been deleted, following the schema's ON DELETE rule.

use crate::db;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use std::path::Path;

/// Parents before children.
const TABLES: [&str; 14] = [
    "projects",
    "ad_domains",
    "hosts",
    "services",
    "checklist_groups",
    "checklist_items",
    "flows",
    "flow_steps",
    "flow_executions",
    "executions",
    "execution_outputs",
    "discovered_files",
    "project_variables",
    "library_variables",
];

/// Columns where Bars stored SQLAlchemy enum names (`ACTIVE`); Rustabars stores the values.
const ENUMS: [&str; 5] = ["status", "protocol", "on_failure", "target_mode", "speed_profile"];

#[derive(Debug)]
pub struct TableReport {
    pub table: &'static str,
    pub copied: i64,
    /// Rows in the old table that did not make it (soft-deleted, duplicate or orphaned).
    pub skipped: i64,
}

/// Copies `old` (opened read-only) into `c`, which must hold no projects, checklists, flows or
/// library variables. All or nothing.
pub fn import(c: &Connection, old: &Path) -> Result<Vec<TableReport>> {
    let path = old.canonicalize().with_context(|| format!("open {}", old.display()))?;
    let Some(text) = path.to_str() else { bail!("{}: path is not UTF-8", path.display()) };
    let uri = format!("file:{}?mode=ro", text.replace('%', "%25").replace('?', "%3f").replace('#', "%23"));
    c.execute("ATTACH DATABASE ?1 AS old", [uri]).with_context(|| format!("open {}", path.display()))?;
    let r = copy(c);
    let _ = c.execute_batch("DETACH DATABASE old");
    r.with_context(|| format!("import {}", path.display()))
}

fn copy(c: &Connection) -> Result<Vec<TableReport>> {
    let has = |t: &str| -> Result<bool> {
        Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM old.sqlite_master WHERE type = 'table' AND name = ?1)", [t], |r| {
            r.get(0)
        })?)
    };
    if !has("projects")? || !has("checklist_items")? {
        bail!("not a Bars database (no projects or checklist_items table)");
    }
    let tx = db::write_tx(c)?;
    let empty: bool = c.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM main.projects) AND NOT EXISTS (SELECT 1 FROM main.checklist_groups)
            AND NOT EXISTS (SELECT 1 FROM main.flows) AND NOT EXISTS (SELECT 1 FROM main.library_variables)",
        [],
        |r| r.get(0),
    )?;
    if !empty {
        bail!("the Rustabars database already has data; point RUSTABARS_DATA at an empty folder to import an old Bars database");
    }
    // References are checked at commit, after orphans are dealt with.
    c.execute_batch("PRAGMA defer_foreign_keys = ON")?;
    let mut old_counts = Vec::new();
    for t in TABLES {
        if !has(t)? {
            old_counts.push(0);
            continue;
        }
        let old_cols = columns(c, "old", t)?;
        let new_cols = columns(c, "main", t)?;
        let shared: Vec<&Col> = new_cols.iter().filter(|n| old_cols.iter().any(|o| o.name == n.name)).collect();
        let names: Vec<String> = shared.iter().map(|k| quote(&k.name)).collect();
        let exprs: Vec<String> = shared.iter().map(|k| expr(k)).collect();
        let soft = |cols: &[Col]| cols.iter().any(|k| k.name == "deleted_at");
        let filter = if soft(&old_cols) && !soft(&new_cols) { " WHERE deleted_at IS NULL" } else { "" };
        c.execute(
            &format!("INSERT OR IGNORE INTO main.{t} ({}) SELECT {} FROM old.{t}{filter}", names.join(", "), exprs.join(", ")),
            [],
        )
        .with_context(|| format!("copy {t}"))?;
        old_counts.push(count(c, "old", t)?);
    }
    if has("hosts")? {
        merge_duplicate_hosts(c)?;
    }
    drop_orphans(c)?;
    let mut report = Vec::new();
    for (t, old) in TABLES.into_iter().zip(old_counts) {
        let copied = count(c, "main", t)?;
        report.push(TableReport { table: t, copied, skipped: old - copied });
    }
    tx.commit()?;
    Ok(report)
}

struct Col {
    name: String,
    notnull: bool,
    default: Option<String>,
}

fn columns(c: &Connection, schema: &str, table: &str) -> Result<Vec<Col>> {
    let mut st = c.prepare("SELECT name, \"notnull\", dflt_value FROM pragma_table_info(?1, ?2)")?;
    let cols = st.query_map([table, schema], |r| Ok(Col { name: r.get(0)?, notnull: r.get(1)?, default: r.get(2)? }))?;
    Ok(cols.collect::<rusqlite::Result<_>>()?)
}

/// The old value converted to Rustabars' form: enum values lower-cased, timestamps as
/// `YYYY-MM-DD HH:MM:SS.SSS` UTC, and NULL in a column Rustabars requires replaced by its default.
fn expr(k: &Col) -> String {
    let q = quote(&k.name);
    let e = if ENUMS.contains(&k.name.as_str()) {
        format!("lower({q})")
    } else if k.name.ends_with("_at") || k.name.ends_with("_date") {
        format!("COALESCE(strftime('%Y-%m-%d %H:%M:%f', {q}), {q})")
    } else {
        q
    };
    match (&k.default, k.notnull) {
        (Some(d), true) => format!("COALESCE({e}, {d})"),
        _ => e,
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn count(c: &Connection, schema: &str, table: &str) -> Result<i64> {
    Ok(c.query_row(&format!("SELECT COUNT(*) FROM {schema}.{table}"), [], |r| r.get(0))?)
}

/// Bars allowed a second live host with the same IP in a project; Rustabars keeps the first. Rows
/// that pointed at a skipped one move to the host kept (a variable whose key that host already has
/// stays behind and is dropped as an orphan).
fn merge_duplicate_hosts(c: &Connection) -> Result<()> {
    let kept = "(SELECT k.id FROM old.hosts o JOIN main.hosts k ON k.project_id = o.project_id
        AND k.ip_address = o.ip_address AND k.deleted_at IS NULL WHERE o.id = t.host_id)";
    for t in ["services", "executions", "flow_executions", "discovered_files", "project_variables"] {
        c.execute(
            &format!(
                "UPDATE OR IGNORE main.{t} AS t SET host_id = {kept}
                 WHERE host_id NOT IN (SELECT id FROM main.hosts) AND {kept} IS NOT NULL"
            ),
            [],
        )
        .with_context(|| format!("merge hosts in {t}"))?;
    }
    Ok(())
}

/// Does to every reference to a row that was not copied what the schema does when that row is
/// deleted: delete the referencing row (ON DELETE CASCADE, or a required column) or clear the
/// reference (ON DELETE SET NULL; deleted instead if clearing breaks a unique index). Repeats until
/// none are left, as deleting a row can orphan its own children.
fn drop_orphans(c: &Connection) -> Result<()> {
    loop {
        let mut st = c.prepare("PRAGMA main.foreign_key_check")?;
        let bad: Vec<(String, i64, i64)> =
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        if bad.is_empty() {
            return Ok(());
        }
        for (table, rowid, fk) in bad {
            let (col, clear): (String, bool) = c.query_row(
                "SELECT f.\"from\", f.on_delete = 'SET NULL' AND NOT i.\"notnull\"
                 FROM pragma_foreign_key_list(?1, 'main') f
                 JOIN pragma_table_info(?1, 'main') i ON i.name = f.\"from\" WHERE f.id = ?2",
                params![table, fk],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let t = quote(&table);
            let cleared = clear
                && c.execute(&format!("UPDATE OR IGNORE main.{t} SET {} = NULL WHERE rowid = ?1", quote(&col)), [rowid])? == 1;
            if !cleared {
                c.execute(&format!("DELETE FROM main.{t} WHERE rowid = ?1"), [rowid])?;
            }
        }
    }
}
