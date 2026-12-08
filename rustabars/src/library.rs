//! Whole-library JSON import/export: checklist templates, flow templates and library variables
//! in one file (`{checklists:{groups}, flows:{flows}, variables:{variables}}`).
//!
//! Import appends in one transaction: a bad entry rolls everything back and the error names the
//! JSON path of the culprit (F6). The per-checklist `{groups: [...]}` format is accepted too (F4).

use crate::checklists;
use crate::flows;
use crate::model::{OnFailure, TargetMode};
use crate::variables;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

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
    let tx = c.transaction()?;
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

/// Item ids by name among library items; on duplicate names the highest id wins.
fn library_items(c: &Connection) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare(
        "SELECT i.name, i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id IS NULL ORDER BY i.id",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `obj[key]` as a bool; missing or null gives `default`.
fn flag(obj: &Map<String, Value>, key: &str, default: bool, path: &str) -> Result<bool> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| anyhow!("{path}.{key} must be true or false")),
    }
}

/// `obj[key]` as JSON text of the expected kind; missing or null gives `empty` (`{}` or `[]`).
fn json_field(obj: &Map<String, Value>, key: &str, empty: Value, path: &str) -> Result<String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(empty.to_string()),
        Some(v) if v.is_object() == empty.is_object() && v.is_array() == empty.is_array() => Ok(v.to_string()),
        Some(_) => bail!("{path}.{key} must be {}", if empty.is_object() { "an object" } else { "a list" }),
    }
}

fn import_flows(c: &Connection, data: &Value, report: &mut ImportReport) -> Result<()> {
    let flows = section(data, "flows", "flows")?;
    if flows.is_empty() {
        return Ok(());
    }
    let items = library_items(c)?;
    for (n, f) in flows.iter().enumerate() {
        let p = format!("flows.flows[{n}]");
        let obj = as_entry(f, &p)?;
        need_name(obj, &p)?;
        let name = obj.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("{p}.name must be text"))?;
        let description = match obj.get("description") {
            None | Some(Value::Null) => None,
            Some(d) => Some(d.as_str().ok_or_else(|| anyhow!("{p}.description must be text"))?),
        };
        c.execute(
            "INSERT INTO flows (project_id, name, description, is_template, is_default_import, requires_auth, flow_definition, tags)
             VALUES (NULL, ?1, ?2, 1, ?3, ?4, ?5, ?6)",
            params![
                name,
                description,
                flag(obj, "is_default_import", false, &p)?,
                flag(obj, "requires_auth", false, &p)?,
                json_field(obj, "flow_definition", json!({}), &p)?,
                json_field(obj, "tags", json!([]), &p)?,
            ],
        )?;
        let flow_id = c.last_insert_rowid();
        for (si, s) in list(f, "steps", &format!("{p}.steps"))?.iter().enumerate() {
            let sp = format!("{p}.steps[{si}]");
            let step = as_entry(s, &sp)?;
            let item_name = step.get("checklist_item_name").and_then(Value::as_str).filter(|n| !n.is_empty());
            let Some(item_id) = item_name.and_then(|n| items.get(n).copied()) else {
                report.warnings.push(format!("Flow '{name}': Step {} skipped. Item '{}' not found.", si + 1, item_name.unwrap_or("None")));
                continue;
            };
            insert_step(c, flow_id, si as i64, item_id, step, &sp)?;
        }
        report.flows += 1;
    }
    Ok(())
}

fn insert_step(c: &Connection, flow_id: i64, position: i64, item_id: i64, step: &Map<String, Value>, p: &str) -> Result<()> {
    let on_failure = match step.get("on_failure") {
        None | Some(Value::Null) => OnFailure::Stop,
        Some(v) => v.as_str().unwrap_or_default().parse().map_err(|_| anyhow!("{p}.on_failure must be stop, continue or skip_remaining"))?,
    };
    let target_mode = match step.get("target_mode") {
        None | Some(Value::Null) => TargetMode::Inherit,
        Some(v) => v.as_str().unwrap_or_default().parse().map_err(|_| anyhow!("{p}.target_mode must be inherit, all, filtered or single"))?,
    };
    let timeout_override = match step.get("timeout_override") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|&t| t >= 1).ok_or_else(|| anyhow!("{p}.timeout_override must be an integer of at least 1"))?),
    };
    let condition = match step.get("condition") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| anyhow!("{p}.condition must be text"))?),
    };
    let order = step.get("order_index").and_then(Value::as_i64).unwrap_or(position);
    c.execute(
        "INSERT INTO flow_steps (flow_id, checklist_item_id, order_index, input_mapping, condition, on_failure,
                                 timeout_override, target_mode, target_filter, ui_position)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            flow_id,
            item_id,
            order,
            json_field(step, "input_mapping", json!({}), p)?,
            condition,
            on_failure,
            timeout_override,
            target_mode,
            json_field(step, "target_filter", json!({}), p)?,
            json_field(step, "ui_position", json!({}), p)?,
        ],
    )?;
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
