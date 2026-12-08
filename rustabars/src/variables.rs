//! Variable CRUD (Task 5); resolution and output injection (Task 19). Owned by Task 5/19.
//!
//! Values are stored as JSON text. Project variables live in three scopes (global, host, AD
//! domain) that may all hold the same key; deletes are hard.

use crate::model::{LibraryVariable, ProjectVariable};
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

const PROJECT_COLS: &str = "id, project_id, \"key\", value, var_type, host_id, ad_domain_id, created_at, updated_at";
const LIBRARY_COLS: &str = "id, \"key\", value, var_type, description, is_default_import, created_at";

fn json_text(value: &Value) -> String {
    // Value never fails to serialize: all map keys are strings.
    serde_json::to_string(value).expect("serialize JSON value")
}

/// Insert or update the variable for exactly this (project, key, host, domain) scope; returns its id.
/// Rows in other scopes are never touched.
pub fn upsert(
    c: &Connection,
    project_id: i64,
    key: &str,
    value: &Value,
    var_type: &str,
    host_id: Option<i64>,
    ad_domain_id: Option<i64>,
) -> Result<i64> {
    if key.is_empty() {
        bail!("Key required");
    }
    if value.is_null() {
        bail!("Value required");
    }
    let text = json_text(value);
    let existing: Option<i64> = c
        .query_row(
            "SELECT id FROM project_variables
             WHERE project_id = ?1 AND \"key\" = ?2 AND host_id IS ?3 AND ad_domain_id IS ?4",
            params![project_id, key, host_id, ad_domain_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        c.execute("UPDATE project_variables SET value = ?1, var_type = ?2 WHERE id = ?3", params![text, var_type, id])?;
        return Ok(id);
    }
    c.execute(
        "INSERT INTO project_variables (project_id, \"key\", value, var_type, host_id, ad_domain_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![project_id, key, text, var_type, host_id, ad_domain_id],
    )?;
    Ok(c.last_insert_rowid())
}

/// All variables of the project in every scope (F25), ordered by key then id.
pub fn list(c: &Connection, project_id: i64) -> Result<Vec<ProjectVariable>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {PROJECT_COLS} FROM project_variables WHERE project_id = ?1 ORDER BY \"key\", id"
    ))?;
    Ok(stmt.query_map(params![project_id], ProjectVariable::from_row)?.collect::<rusqlite::Result<_>>()?)
}

/// Variables of one AD domain, ordered by key then id.
pub fn list_in_domain(c: &Connection, project_id: i64, ad_domain_id: i64) -> Result<Vec<ProjectVariable>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {PROJECT_COLS} FROM project_variables
         WHERE project_id = ?1 AND ad_domain_id = ?2 ORDER BY \"key\", id"
    ))?;
    Ok(stmt.query_map(params![project_id, ad_domain_id], ProjectVariable::from_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn delete(c: &Connection, id: i64) -> Result<()> {
    if c.execute("DELETE FROM project_variables WHERE id = ?1", params![id])? == 0 {
        bail!("Variable not found");
    }
    Ok(())
}

/// Library variables ordered by key.
pub fn library_list(c: &Connection) -> Result<Vec<LibraryVariable>> {
    let mut stmt = c.prepare(&format!("SELECT {LIBRARY_COLS} FROM library_variables ORDER BY \"key\""))?;
    Ok(stmt.query_map([], LibraryVariable::from_row)?.collect::<rusqlite::Result<_>>()?)
}

/// Create or update by key; returns the id. A missing description is stored as "".
/// `is_default_import` only applies when creating; an existing row keeps its flag
/// (change it with `library_update`).
pub fn library_upsert(
    c: &Connection,
    key: &str,
    value: &Value,
    var_type: &str,
    description: Option<&str>,
    is_default_import: bool,
) -> Result<i64> {
    if key.is_empty() {
        bail!("Key is required");
    }
    let text = json_text(value);
    let description = description.unwrap_or("");
    let existing: Option<i64> =
        c.query_row("SELECT id FROM library_variables WHERE \"key\" = ?1", params![key], |r| r.get(0)).optional()?;
    if let Some(id) = existing {
        c.execute(
            "UPDATE library_variables SET value = ?1, var_type = ?2, description = ?3 WHERE id = ?4",
            params![text, var_type, description, id],
        )?;
        return Ok(id);
    }
    c.execute(
        "INSERT INTO library_variables (\"key\", value, var_type, description, is_default_import)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![key, text, var_type, description, is_default_import],
    )?;
    Ok(c.last_insert_rowid())
}

/// Partial update by id. `patch` is a JSON object; only the keys present
/// (`key`, `value`, `var_type`, `description`, `is_default_import`) change.
/// Renaming onto another variable's key is an error.
pub fn library_update(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    let mut v = c
        .query_row(&format!("SELECT {LIBRARY_COLS} FROM library_variables WHERE id = ?1"), params![id], LibraryVariable::from_row)
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("Variable not found"))?;
    if let Some(k) = patch.get("key").and_then(Value::as_str) {
        let taken: Option<i64> = c
            .query_row("SELECT id FROM library_variables WHERE \"key\" = ?1 AND id != ?2", params![k, id], |r| r.get(0))
            .optional()?;
        if taken.is_some() {
            bail!("Variable key '{k}' already exists");
        }
        v.key = k.to_string();
    }
    if let Some(x) = patch.get("value") {
        v.value = x.clone();
    }
    if let Some(t) = patch.get("var_type").and_then(Value::as_str) {
        v.var_type = t.to_string();
    }
    if let Some(d) = patch.get("description") {
        v.description = d.as_str().map(str::to_string);
    }
    if let Some(b) = patch.get("is_default_import") {
        v.is_default_import = b.as_bool().unwrap_or(false);
    }
    c.execute(
        "UPDATE library_variables SET \"key\" = ?1, value = ?2, var_type = ?3, description = ?4, is_default_import = ?5
         WHERE id = ?6",
        params![v.key, json_text(&v.value), v.var_type, v.description, v.is_default_import, id],
    )?;
    Ok(())
}

pub fn library_delete(c: &Connection, id: i64) -> Result<()> {
    if c.execute("DELETE FROM library_variables WHERE id = ?1", params![id])? == 0 {
        bail!("Variable not found");
    }
    Ok(())
}
