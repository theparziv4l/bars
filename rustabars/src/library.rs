//! Whole-library JSON import/export: checklist templates, flow templates and library variables
//! in one file (`{checklists:{groups}, flows:{flows}, variables:{variables}}`).
//!
//! Import appends in one transaction: a bad entry rolls everything back and the error names the
//! JSON path of the culprit (F6). The per-checklist `{groups: [...]}` format is accepted too (F4).

use crate::checklists;
use crate::flows;
use crate::variables;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};

/// What an import added. Counts include variable updates and flows whose steps were all skipped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImportReport {
    pub groups: usize,
    pub items: usize,
    pub flows: usize,
    pub variables: usize,
    /// One entry per flow step skipped because its item is not a library item.
    pub warnings: Vec<String>,
}

// ------------------------------------------------------------------ export

/// The whole library: library groups (trashed included), library flows and variables ordered by key.
pub fn export(c: &Connection) -> Result<Value> {
    let ids = checklists::export_group_ids(c, None)?;
    let groups = checklists::export_checklists(c, &ids)?;
    let flows = flows::export_flows(c, None, None)?;
    let vars: Vec<Value> = variables::library_list(c)?
        .into_iter()
        .map(|v| {
            json!({
                "key": v.key,
                "value": v.value,
                "var_type": v.var_type,
                "description": v.description,
                "is_default_import": v.is_default_import,
            })
        })
        .collect();
    Ok(json!({"checklists": groups, "flows": flows, "variables": {"variables": vars}}))
}

// ------------------------------------------------------------------ import

/// Imports a library file. Any subset of the three sections may be present.
pub fn import(c: &mut Connection, data: &Value) -> Result<ImportReport> {
    if !data.is_object() {
        bail!("Invalid library file: expected a JSON object");
    }
    let tx = crate::db::write_tx(c)?;
    let mut report = ImportReport::default();
    import_groups(&tx, data, &mut report)?;
    import_flows(&tx, data, &mut report)?;
    import_variables(&tx, data, &mut report)?;
    tx.commit()?;
    Ok(report)
}

/// `data[outer][inner]` as a list; a missing or null section is empty.
fn section<'a>(data: &'a Value, outer: &str, inner: &str) -> Result<&'a [Value]> {
    let obj = match data.get(outer) {
        None | Some(Value::Null) => return Ok(&[]),
        Some(o @ Value::Object(_)) => o,
        Some(_) => bail!("{outer} must be an object"),
    };
    list(obj, inner, &format!("{outer}.{inner}"))
}

fn list<'a>(obj: &'a Value, key: &str, path: &str) -> Result<&'a [Value]> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => bail!("{path} must be a list"),
    }
}

fn as_entry<'a>(v: &'a Value, path: &str) -> Result<&'a Map<String, Value>> {
    v.as_object().ok_or_else(|| anyhow!("{path} must be an object"))
}

fn need_name(entry: &Map<String, Value>, path: &str) -> Result<()> {
    match entry.get("name") {
        None | Some(Value::Null) => bail!("{path}.name missing"),
        Some(Value::String(s)) if s.is_empty() => bail!("{path}.name missing"),
        Some(_) => Ok(()),
    }
}

fn import_groups(c: &Connection, data: &Value, report: &mut ImportReport) -> Result<()> {
    // F4: the per-checklist file has `groups` at the top level.
    let (groups, path) = if data.get("checklists").is_none_or(Value::is_null) && data.get("groups").is_some() {
        (list(data, "groups", "groups")?, "groups")
    } else {
        (section(data, "checklists", "groups")?, "checklists.groups")
    };
    for (n, g) in groups.iter().enumerate() {
        let p = format!("{path}[{n}]");
        let obj = as_entry(g, &p)?;
        need_name(obj, &p)?;
        if let Some(sp) = obj.get("speed_profile")
            && !matches!(sp.as_str(), Some("stealth" | "default" | "fast"))
        {
            bail!("{p}.speed_profile must be stealth, default or fast");
        }
        let items = list(g, "items", &format!("{p}.items"))?;
        for (j, i) in items.iter().enumerate() {
            let ip = format!("{p}.items[{j}]");
            let item = as_entry(i, &ip)?;
            need_name(item, &ip)?;
            if let Some(t) = item.get("timeout")
                && !t.as_i64().is_some_and(|t| t >= 1)
            {
                bail!("{ip}.timeout must be an integer of at least 1");
            }
        }
        // Everything else (types, lengths, null handling) is checked by the checklist importer.
        checklists::import_checklists(c, None, &json!({"groups": [g]})).map_err(|e| {
            let msg = e.to_string();
            anyhow!("{p}: {}", msg.strip_prefix("Group 1: ").unwrap_or(&msg))
        })?;
        report.groups += 1;
        report.items += items.len();
    }
    Ok(())
}

// ------------------------------------------------------------------ flows

/// Fails with a path-named error unless `obj[key]` is missing, null or satisfies `ok`.
fn check(obj: &Map<String, Value>, key: &str, path: &str, what: &str, ok: impl Fn(&Value) -> bool) -> Result<()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(v) if ok(v) => Ok(()),
        Some(_) => bail!("{path}.{key} must be {what}"),
    }
}

/// F6: strict shape checks by JSON path. The flows module does the actual insert, leniently.
fn validate_flow(f: &Value, p: &str) -> Result<()> {
    let obj = as_entry(f, p)?;
    need_name(obj, p)?;
    check(obj, "name", p, "text", Value::is_string)?;
    check(obj, "description", p, "text", Value::is_string)?;
    check(obj, "is_default_import", p, "true or false", Value::is_boolean)?;
    check(obj, "requires_auth", p, "true or false", Value::is_boolean)?;
    check(obj, "flow_definition", p, "an object", Value::is_object)?;
    check(obj, "tags", p, "a list", Value::is_array)?;
    for (si, s) in list(f, "steps", &format!("{p}.steps"))?.iter().enumerate() {
        let sp = format!("{p}.steps[{si}]");
        as_entry(s, &sp)?;
        flows::parse_step(s, 0).map_err(|e| anyhow!("{sp}: {e}"))?;
    }
    Ok(())
}

fn import_flows(c: &Connection, data: &Value, report: &mut ImportReport) -> Result<()> {
    for (n, f) in section(data, "flows", "flows")?.iter().enumerate() {
        validate_flow(f, &format!("flows.flows[{n}]"))?;
        flows::import_one_in(c, None, f, &mut report.warnings)?;
        report.flows += 1;
    }
    Ok(())
}

// ------------------------------------------------------------------ variables

fn import_variables(c: &Connection, data: &Value, report: &mut ImportReport) -> Result<()> {
    for (n, v) in section(data, "variables", "variables")?.iter().enumerate() {
        let p = format!("variables.variables[{n}]");
        let obj = as_entry(v, &p)?;
        let Some(key) = obj.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()) else { continue };
        let value = match obj.get("value") {
            None | Some(Value::Null) => json!(""),
            Some(x) => x.clone(),
        };
        let var_type = obj.get("var_type").and_then(Value::as_str).unwrap_or("string");
        let description = obj.get("description").and_then(Value::as_str);
        let given = match obj.get("is_default_import") {
            None | Some(Value::Null) => None,
            Some(b) => Some(b.as_bool().ok_or_else(|| anyhow!("{p}.is_default_import must be true or false"))?),
        };
        let existed: Option<i64> =
            c.query_row("SELECT id FROM library_variables WHERE \"key\" = ?1", [key], |r| r.get(0)).optional()?;
        let id = variables::library_upsert(c, key, &value, var_type, description, given.unwrap_or(false))?;
        // Upsert keeps an existing row's flag; the file's explicit flag wins, as in Python.
        if let (Some(_), Some(flag)) = (existed, given) {
            variables::library_update(c, id, &json!({"is_default_import": flag}))?;
        }
        report.variables += 1;
    }
    Ok(())
}
