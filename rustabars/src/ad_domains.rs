//! AD domain CRUD. Owned by Task 9.
//!
//! Domains are soft-deleted. Deleting one also deletes its domain-scoped
//! variables (F12) and unlinks the checklist groups and flows that used it.

use crate::model::AdDomain;
use anyhow::{Result, bail};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;

const TEXT_FIELDS: [&str; 5] = ["netbios_name", "dc_ip", "dc_fqdn", "description", "trust_type"];

/// Live domains of a project, oldest first (id breaks ties).
pub fn list(c: &Connection, project_id: i64) -> Result<Vec<AdDomain>> {
    let mut st = c.prepare(
        "SELECT * FROM ad_domains WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY created_at, id",
    )?;
    let rows = st.query_map([project_id], AdDomain::from_row)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// One live domain; an error when missing or deleted.
pub fn get(c: &Connection, id: i64) -> Result<AdDomain> {
    match c
        .query_row("SELECT * FROM ad_domains WHERE id = ?1 AND deleted_at IS NULL", [id], AdDomain::from_row)
        .optional()?
    {
        Some(d) => Ok(d),
        None => bail!("AD domain not found"),
    }
}

/// Creates a domain in the project. `fields` may carry name (required), netbios_name, dc_ip,
/// dc_fqdn, description, trust_type, parent_domain_id and extra_data.
pub fn create(c: &Connection, project_id: i64, fields: &Value) -> Result<i64> {
    let cols = parse(fields)?;
    if !cols.iter().any(|(k, _)| *k == "name") {
        bail!("name is required");
    }
    let live: Option<i64> = c
        .query_row("SELECT 1 FROM projects WHERE id = ?1 AND deleted_at IS NULL", [project_id], |r| r.get(0))
        .optional()?;
    if live.is_none() {
        bail!("project not found");
    }
    check_parent(c, project_id, None, &cols)?;
    let names: Vec<&str> = cols.iter().map(|(k, _)| *k).collect();
    let sql = format!(
        "INSERT INTO ad_domains (project_id, {}) VALUES (?, {})",
        names.join(", "),
        vec!["?"; cols.len()].join(", ")
    );
    let args = std::iter::once(Sql::Integer(project_id)).chain(cols.into_iter().map(|(_, v)| v));
    c.execute(&sql, params_from_iter(args))?;
    Ok(c.last_insert_rowid())
}

/// Applies the provided fields; absent fields stay. A null name or extra_data is ignored,
/// any other null clears the column. extra_data is replaced, not merged.
pub fn update(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    let domain = get(c, id)?;
    let cols = parse(patch)?;
    if cols.is_empty() {
        return Ok(());
    }
    // The edit form resends the current parent; it may have been deleted since, and that must not
    // block editing the child. Only a changed parent is validated.
    let changed = |(k, v): &&(&str, Sql)| {
        *k != "parent_domain_id" || *v != domain.parent_domain_id.map_or(Sql::Null, Sql::Integer)
    };
    let to_check: Vec<_> = cols.iter().filter(changed).cloned().collect();
    check_parent(c, domain.project_id, Some(id), &to_check)?;
    let sets: Vec<String> = cols.iter().map(|(k, _)| format!("{k} = ?")).collect();
    let sql = format!("UPDATE ad_domains SET {} WHERE id = ?", sets.join(", "));
    let args = cols.into_iter().map(|(_, v)| v).chain(std::iter::once(Sql::Integer(id)));
    c.execute(&sql, params_from_iter(args))?;
    Ok(())
}

/// Soft-deletes the domain, deletes its domain-scoped variables (F12), and unlinks its
/// checklist groups and flows. Child domains keep their parent id.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    get(c, id)?;
    let tx = c.unchecked_transaction()?;
    tx.execute("UPDATE ad_domains SET deleted_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = ?1", [id])?;
    tx.execute("DELETE FROM project_variables WHERE ad_domain_id = ?1", [id])?;
    tx.execute("UPDATE checklist_groups SET ad_domain_id = NULL WHERE ad_domain_id = ?1", [id])?;
    tx.execute("UPDATE flows SET ad_domain_id = NULL WHERE ad_domain_id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

/// Column/value pairs for the fields present in `v`, type-checked.
fn parse(v: &Value) -> Result<Vec<(&'static str, Sql)>> {
    let mut cols = Vec::new();
    match v.get("name") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if !s.trim().is_empty() => cols.push(("name", Sql::Text(s.clone()))),
        Some(_) => bail!("name must be a non-empty string"),
    }
    for key in TEXT_FIELDS {
        match v.get(key) {
            None => {}
            Some(Value::Null) => cols.push((key, Sql::Null)),
            Some(Value::String(s)) => cols.push((key, Sql::Text(s.clone()))),
            Some(_) => bail!("{key} must be a string"),
        }
    }
    match v.get("parent_domain_id") {
        None => {}
        Some(Value::Null) => cols.push(("parent_domain_id", Sql::Null)),
        Some(n) => match n.as_i64() {
            Some(n) => cols.push(("parent_domain_id", Sql::Integer(n))),
            None => bail!("parent_domain_id must be an integer"),
        },
    }
    match v.get("extra_data") {
        None | Some(Value::Null) => {}
        Some(x) => cols.push(("extra_data", Sql::Text(x.to_string()))),
    }
    Ok(cols)
}

/// A parent must be a live domain of the same project and not the domain itself.
fn check_parent(c: &Connection, project_id: i64, own_id: Option<i64>, cols: &[(&str, Sql)]) -> Result<()> {
    let Some((_, Sql::Integer(parent))) = cols.iter().find(|(k, _)| *k == "parent_domain_id") else {
        return Ok(());
    };
    if Some(*parent) == own_id {
        bail!("a domain cannot be its own parent");
    }
    let parent_project: Option<i64> = c
        .query_row(
            "SELECT project_id FROM ad_domains WHERE id = ?1 AND deleted_at IS NULL",
            params![parent],
            |r| r.get(0),
        )
        .optional()?;
    if parent_project != Some(project_id) {
        bail!("parent domain not found in this project");
    }
    Ok(())
}
