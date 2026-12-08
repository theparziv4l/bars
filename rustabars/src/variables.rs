//! Variable CRUD (Task 5); resolution and output injection (Task 19). Owned by Task 5/19.
//!
//! Values are stored as JSON text. Project variables live in three scopes (global, host, AD
//! domain) that may all hold the same key; deletes are hard.

use crate::model::{ChecklistItem, LibraryVariable, ProjectVariable};
use crate::parse::output::Extracted;
use crate::templating::{Placeholder, Seg, navigate};
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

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
    upsert_unchecked(c, project_id, key, value, var_type, host_id, ad_domain_id)
}

/// [`upsert`] without the input checks (library values may be JSON null; the key must not be empty).
pub fn upsert_unchecked(
    c: &Connection,
    project_id: i64,
    key: &str,
    value: &Value,
    var_type: &str,
    host_id: Option<i64>,
    ad_domain_id: Option<i64>,
) -> Result<i64> {
    let text = json_text(value);
    let find = || -> Result<Option<i64>> {
        Ok(c.query_row(
            "SELECT id FROM project_variables
             WHERE project_id = ?1 AND \"key\" = ?2 AND host_id IS ?3 AND ad_domain_id IS ?4",
            params![project_id, key, host_id, ad_domain_id],
            |r| r.get(0),
        )
        .optional()?)
    };
    let update = |id: i64| -> Result<i64> {
        c.execute("UPDATE project_variables SET value = ?1, var_type = ?2 WHERE id = ?3", params![text, var_type, id])?;
        Ok(id)
    };
    if let Some(id) = find()? {
        return update(id);
    }
    // Another connection may insert the same scope between the lookup and the insert; the
    // unique index then turns this insert into a no-op and the row it made is updated instead.
    let inserted = c.execute(
        "INSERT INTO project_variables (project_id, \"key\", value, var_type, host_id, ad_domain_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
        params![project_id, key, text, var_type, host_id, ad_domain_id],
    )?;
    if inserted > 0 {
        return Ok(c.last_insert_rowid());
    }
    match find()? {
        Some(id) => update(id),
        None => bail!("variable {key} could not be stored"),
    }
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

/// Python `export_library_variables_json` body: `{"variables": [{key, value, var_type, description}]}` by key.
pub fn library_export(c: &Connection) -> Result<Value> {
    let vars: Vec<Value> = library_list(c)?
        .into_iter()
        .map(|v| json!({"key": v.key, "value": v.value, "var_type": v.var_type, "description": v.description}))
        .collect();
    Ok(json!({ "variables": vars }))
}

/// Python `import_library_variables_file`: upsert by key from an export file's JSON. Entries
/// without a key (or not objects) are skipped; missing fields default to value "",
/// var_type "string", description "". An existing row keeps `is_default_import`. All or nothing.
/// Returns how many entries were imported.
pub fn library_import(c: &Connection, data: &Value) -> Result<usize> {
    let Some(vars) = data.get("variables") else { bail!("Invalid export file format. Expected a \"variables\" key.") };
    let tx = crate::db::write_tx(c)?;
    let mut count = 0;
    for entry in vars.as_array().into_iter().flatten() {
        let Some(key) = entry.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()) else { continue };
        let value = entry.get("value").cloned().unwrap_or_else(|| json!(""));
        let var_type = entry.get("var_type").and_then(Value::as_str).unwrap_or("string");
        let description = entry.get("description").map_or(Some(""), Value::as_str);
        let id = library_upsert(&tx, key, &value, var_type, description, false)?;
        if description.is_none() {
            tx.execute("UPDATE library_variables SET description = NULL WHERE id = ?1", params![id])?;
        }
        count += 1;
    }
    tx.commit()?;
    Ok(count)
}

/// Python `import_library_variables`: copy the library variables with these ids into the project,
/// in the AD domain scope when `ad_domain_id` is given, else the global scope (never a host
/// scope). An existing variable of that scope with the same key gets the library value and
/// var_type. Unknown ids are skipped, a repeated id counts once. Returns how many were copied.
pub fn import_library_into_project(
    c: &Connection,
    project_id: i64,
    variable_ids: &[i64],
    ad_domain_id: Option<i64>,
) -> Result<usize> {
    let tx = crate::db::write_tx(c)?;
    let mut count = 0;
    for id in variable_ids.iter().collect::<std::collections::BTreeSet<_>>() {
        let found = tx
            .query_row("SELECT \"key\", value, var_type FROM library_variables WHERE id = ?1", params![id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .optional()?;
        let Some((key, value, var_type)) = found else { continue };
        upsert_unchecked(&tx, project_id, &key, &serde_json::from_str(&value)?, &var_type, None, ad_domain_id)?;
        count += 1;
    }
    tx.commit()?;
    Ok(count)
}

// ------------------------------------------------------------------ resolution (Task 19)

/// Python `is_unset`: null, "", [] and {} carry no content; 0 and false are real values.
pub fn is_unset(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Everything `{placeholder}` rendering looks up for one run, built by [`build_ctx`] (flow
/// engines add `stage_outputs`). Pass `|p| ctx.resolve(p)` to `templating::render`.
///
/// Lookup order of [`VarCtx::resolve`]:
/// 1. `{name}`: `vars[name]`, unresolved when missing, null or empty (F8).
/// 2. `{N.path}` where the scope is all digits: `stage_outputs[N]` when that stage exists
///    (a stage without the key is unresolved, there is no fall-through), else
///    `outputs_by_execution[N]`, else nothing. Stage indexes and execution ids are separate
///    key spaces (F7); a flow run is the only place where both are present, and a stage
///    index wins there. An id that does not fit an `i64` is unresolved.
/// 3. `{Item Name.path}` and `{latest:Item Name.path}`: `outputs_by_item[name]`, the outputs
///    of that item's newest execution. Python's `latest:` map falls back to the plain name
///    map and here both are the same map, so `latest:` changes nothing.
///
/// For 2 and 3 the first path key is looked up in the output map. A value that is a
/// `{value, data_type}` wrapper (flow `parsed_output`) is unwrapped before a following
/// Key/Index/`[*]` is applied (F7); with no further path it is returned as is and `render`
/// unwraps it. Item ids are not a key space: Python's `{item_id.key}` alias is dropped (F7).
#[derive(Clone, Debug, Default)]
pub struct VarCtx {
    /// Merged by precedence: caller > host > domain > global > stored outputs. Empty is unset (F8).
    pub vars: Map<String, Value>,
    /// Typed stored outputs of live executions, by execution id.
    pub outputs_by_execution: HashMap<i64, Map<String, Value>>,
    /// Outputs of the newest execution per item name.
    pub outputs_by_item: HashMap<String, Map<String, Value>>,
    /// Outputs of finished flow stages by stage index. Filled by the flow engine.
    pub stage_outputs: HashMap<i64, Map<String, Value>>,
}

impl VarCtx {
    pub fn resolve(&self, p: &Placeholder) -> Option<Value> {
        let Some(scope) = &p.scope else {
            let Some(Seg::Key(k)) = p.path.first() else { return None };
            return self.vars.get(k).filter(|v| !is_unset(v)).cloned();
        };
        let outputs = if !scope.is_empty() && scope.bytes().all(|b| b.is_ascii_digit()) {
            let id: i64 = scope.parse().ok()?;
            self.stage_outputs.get(&id).or_else(|| self.outputs_by_execution.get(&id))?
        } else {
            self.outputs_by_item.get(scope)?
        };
        lookup(outputs, &p.path)
    }
}

/// `navigate` over an output map, unwrapping a `{value, data_type}` wrapper at the first key
/// when a deeper path follows.
fn lookup(outputs: &Map<String, Value>, path: &[Seg]) -> Option<Value> {
    let Some((Seg::Key(k), rest)) = path.split_first() else {
        return navigate(&Value::Object(outputs.clone()), path);
    };
    let v = outputs.get(k)?;
    match v {
        Value::Object(o) if !rest.is_empty() && o.contains_key("value") && o.contains_key("data_type") => {
            navigate(&o["value"], rest)
        }
        _ => navigate(v, rest),
    }
}

/// `ExecutionOutput.get_typed_value`. A value that does not parse as its type stays a string.
fn typed_output(value: &str, data_type: &str) -> Value {
    let as_string = || Value::String(value.to_string());
    match data_type {
        "int" => value.parse::<i64>().map_or_else(|_| as_string(), Value::from),
        "float" => {
            value.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or_else(as_string, Value::Number)
        }
        "bool" => Value::Bool(matches!(value.to_lowercase().as_str(), "true" | "1" | "yes")),
        "list" | "json" | "dict" => serde_json::from_str(value)
            .ok()
            // Python repr lists written by old versions: ['a', 'b']
            .or_else(|| {
                if value.contains('"') { None } else { serde_json::from_str(&value.replace('\'', "\"")).ok() }
            })
            .unwrap_or_else(as_string),
        _ => as_string(),
    }
}

/// The AD domain whose variables apply: the given one, else the live domain of the project
/// named exactly like the host's `extra_data.domain`.
fn effective_domain(
    c: &Connection,
    project_id: i64,
    host_id: Option<i64>,
    ad_domain_id: Option<i64>,
) -> Result<Option<i64>> {
    if ad_domain_id.is_some() {
        return Ok(ad_domain_id);
    }
    let Some(host_id) = host_id else { return Ok(None) };
    let name: Option<String> = c
        .query_row(
            // a non-text domain (number, object, ...) never matches a domain name
            "SELECT CASE json_type(extra_data, '$.domain') WHEN 'text' THEN json_extract(extra_data, '$.domain') END
             FROM hosts WHERE id = ?1",
            params![host_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(name) = name.filter(|n| !n.is_empty()) else { return Ok(None) };
    Ok(c.query_row(
        "SELECT id FROM ad_domains WHERE project_id = ?1 AND name = ?2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
        params![project_id, name],
        |r| r.get(0),
    )
    .optional()?)
}

/// Load everything a run of this project can reference. Variables merge as caller > host >
/// domain > global > stored outputs, skipping empty values in every layer (F8). Stored
/// outputs are those of live executions of the project's items on this host or on no host
/// (only no host when `host_id` is None), oldest first so the newest wins. Error-typed
/// outputs are skipped (F15).
pub fn build_ctx(
    c: &Connection,
    project_id: i64,
    host_id: Option<i64>,
    ad_domain_id: Option<i64>,
    caller: &Map<String, Value>,
) -> Result<VarCtx> {
    let domain = effective_domain(c, project_id, host_id, ad_domain_id)?;
    let all = list(c, project_id)?;
    let layers = [
        all.iter().filter(|v| v.host_id.is_none() && v.ad_domain_id.is_none()).collect::<Vec<_>>(),
        all.iter().filter(|v| domain.is_some() && v.ad_domain_id == domain).collect(),
        all.iter().filter(|v| host_id.is_some() && v.host_id == host_id).collect(),
    ];
    let mut vars = Map::new();
    for v in layers.into_iter().flatten().filter(|v| !is_unset(&v.value)) {
        vars.insert(v.key.clone(), v.value.clone());
    }
    for (k, v) in caller.iter().filter(|(_, v)| !is_unset(v)) {
        vars.insert(k.clone(), v.clone());
    }

    let mut stmt = c.prepare(
        "SELECT o.execution_id, i.name, o.\"key\", o.value, o.data_type
         FROM execution_outputs o
         JOIN executions e ON e.id = o.execution_id
         JOIN checklist_items i ON i.id = e.item_id
         JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id = ?1 AND e.deleted_at IS NULL AND (e.host_id IS NULL OR e.host_id IS ?2)
           AND o.data_type <> 'error'
         ORDER BY e.created_at, e.id, o.id",
    )?;
    let rows = stmt.query_map(params![project_id, host_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
    })?;
    let mut ctx = VarCtx::default();
    let mut newest_by_item: HashMap<String, i64> = HashMap::new();
    let mut from_outputs: HashSet<String> = HashSet::new();
    for row in rows {
        let (exec_id, item_name, key, value, data_type) = row?;
        let typed = typed_output(&value, &data_type);
        // Python rule: a newer output (even an empty one) replaces an older output; it never
        // replaces a caller or project value. Empty results are dropped after the loop.
        if !vars.contains_key(&key) || from_outputs.contains(&key) {
            vars.insert(key.clone(), typed.clone());
            from_outputs.insert(key.clone());
        }
        ctx.outputs_by_execution.entry(exec_id).or_default().insert(key, typed);
        let newest = newest_by_item.entry(item_name).or_insert(exec_id);
        *newest = (*newest).max(exec_id);
    }
    for (name, exec_id) in newest_by_item {
        ctx.outputs_by_item.insert(name, ctx.outputs_by_execution[&exec_id].clone());
    }
    vars.retain(|_, v| !is_unset(v));
    ctx.vars = vars;
    Ok(ctx)
}

/// Write mapped extraction results to project variables (`storage_policy.variable_mapping`:
/// output key -> variable key). Writes go to the host scope when `host_id` is set, else
/// global; never to a domain. Error-typed (F15) and empty results are skipped so they cannot
/// overwrite a good value; an existing variable keeps its `var_type` (new ones are
/// "string"). `{host_id}` in a target key is replaced when the host is known. Returns the
/// variable keys written, in extraction order; the caller sends `VariableUpdated` events
/// after its commit.
pub fn inject_outputs(
    c: &Connection,
    project_id: i64,
    host_id: Option<i64>,
    item: &ChecklistItem,
    ex: &[Extracted],
) -> Result<Vec<String>> {
    let Some(mapping) = item.storage_policy.get("variable_mapping").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let group_project: Option<i64> =
        c.query_row("SELECT project_id FROM checklist_groups WHERE id = ?1", params![item.group_id], |r| r.get(0))?;
    let Some(group_project) = group_project else { return Ok(Vec::new()) };
    if mapping.is_empty() {
        return Ok(Vec::new());
    }
    if group_project != project_id {
        bail!("Item {} belongs to project {group_project}, not project {project_id}", item.id);
    }
    let mut written = Vec::new();
    for e in ex {
        let Some(target) = mapping.get(&e.key).and_then(Value::as_str) else { continue };
        if e.data_type == "error" || is_unset(&e.value) {
            continue;
        }
        let key = match host_id {
            Some(h) => target.replace("{host_id}", &h.to_string()),
            None => target.to_string(),
        };
        let var_type: Option<String> = c
            .query_row(
                "SELECT var_type FROM project_variables
                 WHERE project_id = ?1 AND \"key\" = ?2 AND host_id IS ?3 AND ad_domain_id IS NULL",
                params![project_id, key, host_id],
                |r| r.get(0),
            )
            .optional()?;
        upsert(c, project_id, &key, &e.value, var_type.as_deref().unwrap_or("string"), host_id, None)?;
        written.push(key);
    }
    Ok(written)
}
