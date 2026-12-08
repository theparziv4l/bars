//! Checklist groups and items, bulk ops, export/import, clone. Owned by Task 4.
//!
//! Ports `api/checklists.py` and the checklist part of `core/project_setup.py`.
//! `fields` / `patch` arguments are JSON objects using the Python schema field
//! names (`schemas/checklist.py`). Errors are plain `anyhow` messages meant to be
//! shown to the user. Multi-row operations run inside a savepoint, so they are
//! all-or-nothing and also work when the caller already has a transaction open.
//!
//! Fixes applied: F3 (finding_template returned and updatable), F4 (both import
//! formats, export keeps variables and target_filter), F5 (manual import keeps
//! speed_profile, input_definitions, storage_policy), F6 (clean validation errors),
//! F10 (order_index = max + 1), F11 (trashed template items are not copied),
//! F25 (id tiebreak on every list).

use crate::model::{ChecklistGroup, ChecklistItem, ExecStatus};
use anyhow::{Result, anyhow, bail};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value};

/// A checklist item plus its run statistics (soft-deleted runs excluded).
#[derive(Debug, Clone)]
pub struct ItemView {
    pub item: ChecklistItem,
    /// Status of the run with the highest version (ties: highest id).
    pub last_status: Option<ExecStatus>,
    pub last_execution_id: Option<i64>,
    pub last_at: Option<String>,
    pub execution_count: i64,
    /// At least one run completed with exit code 0.
    pub has_successful: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompletionStats {
    pub total: i64,
    pub completed: i64,
    pub percentage: f64,
}

/// Progress of a group: non-trashed items only, percentage rounded to 1 decimal.
pub fn completion_stats(items: &[ItemView]) -> CompletionStats {
    let live: Vec<_> = items.iter().filter(|v| !v.item.is_trashed).collect();
    let total = live.len() as i64;
    let completed = live.iter().filter(|v| v.has_successful).count() as i64;
    let percentage = if total == 0 { 0.0 } else { (completed as f64 / total as f64 * 1000.0).round_ties_even() / 10.0 };
    CompletionStats { total, completed, percentage }
}

/// Domain name for a group's `ad_domain_id`; None when unset or the domain is gone.
pub fn ad_domain_name(c: &Connection, ad_domain_id: Option<i64>) -> Result<Option<String>> {
    let Some(id) = ad_domain_id else { return Ok(None) };
    Ok(c.query_row("SELECT name FROM ad_domains WHERE id = ?1", [id], |r| r.get(0)).optional()?)
}

// ------------------------------------------------------------------ reads

const ITEM_VIEW_SQL: &str = "SELECT i.*,
    (SELECT COUNT(*) FROM executions e WHERE e.item_id = i.id AND e.deleted_at IS NULL) AS execution_count,
    EXISTS (SELECT 1 FROM executions e WHERE e.item_id = i.id AND e.deleted_at IS NULL
            AND e.status = 'completed' AND e.exit_code = 0) AS has_successful,
    l.id AS last_execution_id, l.status AS last_status, l.completed_at AS last_at
  FROM checklist_items i
  LEFT JOIN executions l ON l.id = (SELECT e.id FROM executions e WHERE e.item_id = i.id AND e.deleted_at IS NULL
                                    ORDER BY e.version DESC, e.id DESC LIMIT 1)";

fn item_view(r: &rusqlite::Row) -> rusqlite::Result<ItemView> {
    Ok(ItemView {
        item: ChecklistItem::from_row(r)?,
        last_status: r.get("last_status")?,
        last_execution_id: r.get("last_execution_id")?,
        last_at: r.get("last_at")?,
        execution_count: r.get("execution_count")?,
        has_successful: r.get("has_successful")?,
    })
}

fn views(c: &Connection, group_id: i64, hide_trashed: bool) -> Result<Vec<ItemView>> {
    let sql = format!(
        "{ITEM_VIEW_SQL} WHERE i.group_id = ?1 {} ORDER BY i.order_index, i.id",
        if hide_trashed { "AND i.is_trashed = 0" } else { "" }
    );
    let rows = c.prepare(&sql)?.query_map([group_id], item_view)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Groups with their items. `Some(project)`: that project's non-trashed groups and
/// items. `None`: library groups (project NULL), trashed ones included (library
/// "template mode"; callers use `completion_stats`, which skips trashed items).
pub fn list_groups(c: &Connection, project_id: Option<i64>) -> Result<Vec<(ChecklistGroup, Vec<ItemView>)>> {
    let sql = if project_id.is_some() {
        "SELECT * FROM checklist_groups WHERE project_id = ?1 AND is_trashed = 0 ORDER BY order_index, id"
    } else {
        "SELECT * FROM checklist_groups WHERE project_id IS ?1 ORDER BY order_index, id"
    };
    let groups: Vec<ChecklistGroup> =
        c.prepare(sql)?.query_map([project_id], ChecklistGroup::from_row)?.collect::<rusqlite::Result<_>>()?;
    groups
        .into_iter()
        .map(|g| {
            let items = views(c, g.id, project_id.is_some())?;
            Ok((g, items))
        })
        .collect()
}

pub fn get_group(c: &Connection, id: i64) -> Result<ChecklistGroup> {
    c.query_row("SELECT * FROM checklist_groups WHERE id = ?1", [id], ChecklistGroup::from_row)
        .optional()?
        .ok_or_else(|| anyhow!("Group not found"))
}

/// Non-trashed items of a group.
pub fn list_items(c: &Connection, group_id: i64) -> Result<Vec<ItemView>> {
    get_group(c, group_id)?;
    views(c, group_id, true)
}

pub fn get_item(c: &Connection, id: i64) -> Result<ItemView> {
    c.query_row(&format!("{ITEM_VIEW_SQL} WHERE i.id = ?1"), [id], item_view)
        .optional()?
        .ok_or_else(|| anyhow!("Item not found"))
}

// ------------------------------------------------------------------ field validation

#[derive(Clone, Copy)]
enum Kind {
    /// Required string, 1..=255 characters.
    Name,
    /// String, may be empty.
    Text,
    /// Nullable string (null clears); max length checked on create only (0 = unlimited).
    Opt(usize),
    Bool,
    /// Integer, null means "not provided".
    Order,
    /// Integer >= 1.
    Timeout,
    /// stealth | default | fast.
    Speed,
    /// JSON object.
    Obj,
    /// JSON object of strings.
    ObjStr,
    /// JSON object of string arrays.
    ObjStrList,
    /// JSON array of strings.
    StrList,
}
use Kind::*;

const GROUP_FIELDS: &[(&str, Kind)] = &[
    ("name", Name),
    ("description", Opt(0)),
    ("icon", Opt(50)),
    ("color", Opt(20)),
    ("collapsed", Bool),
    ("is_template", Bool),
    ("is_default_import", Bool),
    ("requires_auth", Bool),
    ("speed_profile", Speed),
    ("order_index", Order),
];

const ITEM_FIELDS: &[(&str, Kind)] = &[
    ("name", Name),
    ("description", Opt(0)),
    ("command_template", Text),
    ("output_regex", ObjStr),
    ("variables", Obj),
    ("input_definitions", Obj),
    ("storage_policy", Obj),
    ("parameter_schema", Obj),
    ("target_filter", Obj),
    ("timeout", Timeout),
    ("alert_patterns", ObjStrList),
    ("finding_template", Obj),
    ("tags", StrList),
    ("enabled", Bool),
    ("order_index", Order),
];

fn check(kind: Kind, key: &str, v: &Value, create: bool) -> Result<Sql> {
    let bad = |what: &str| anyhow!("Invalid {key}: expected {what}");
    let strs = |v: &Value| v.as_array().is_some_and(|a| a.iter().all(Value::is_string));
    Ok(match kind {
        Name | Text | Opt(_) => {
            let s = v.as_str().ok_or_else(|| bad("a string"))?;
            let len = s.chars().count();
            match kind {
                Name if !(1..=255).contains(&len) => bail!("Invalid {key}: must be 1 to 255 characters"),
                Opt(max) if create && max > 0 && len > max => bail!("Invalid {key}: at most {max} characters"),
                _ => {}
            }
            Sql::Text(s.to_owned())
        }
        Bool => Sql::Integer(v.as_bool().ok_or_else(|| bad("true or false"))? as i64),
        Order => Sql::Integer(v.as_i64().ok_or_else(|| bad("an integer"))?),
        Timeout => match v.as_i64() {
            Some(t) if t >= 1 => Sql::Integer(t),
            _ => return Err(bad("an integer of at least 1")),
        },
        Speed => match v.as_str() {
            Some(s @ ("stealth" | "default" | "fast")) => Sql::Text(s.to_owned()),
            _ => return Err(bad("stealth, default or fast")),
        },
        Obj | ObjStr | ObjStrList | StrList => {
            let ok = match kind {
                Obj => v.is_object(),
                ObjStr => v.as_object().is_some_and(|m| m.values().all(Value::is_string)),
                ObjStrList => v.as_object().is_some_and(|m| m.values().all(strs)),
                _ => strs(v),
            };
            if !ok {
                return Err(bad(match kind {
                    Obj => "an object",
                    ObjStr => "an object of strings",
                    ObjStrList => "an object of string lists",
                    _ => "a list of strings",
                }));
            }
            Sql::Text(serde_json::to_string(v)?)
        }
    })
}

/// Validated `(column, value)` pairs for the known keys present in `fields`.
/// Null is ignored (update) or rejected (create), except for nullable text columns,
/// where it clears the value, and `order_index`, where it means "not provided".
fn columns(spec: &[(&'static str, Kind)], fields: &Value, create: bool) -> Result<Vec<(&'static str, Sql)>> {
    let obj = fields.as_object().ok_or_else(|| anyhow!("Expected a JSON object"))?;
    let mut out = Vec::new();
    for &(key, kind) in spec {
        match obj.get(key) {
            None => {}
            Some(Value::Null) => match kind {
                Opt(_) => out.push((key, Sql::Null)),
                Order => {}
                _ if !create => {}
                _ => bail!("Invalid {key}: must not be null"),
            },
            Some(v) => out.push((key, check(kind, key, v, create)?)),
        }
    }
    Ok(out)
}

fn insert(c: &Connection, table: &str, cols: &[(&str, Sql)]) -> Result<i64> {
    let names = cols.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ");
    let marks = (1..=cols.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
    c.execute(&format!("INSERT INTO {table} ({names}) VALUES ({marks})"), params_from_iter(cols.iter().map(|(_, v)| v)))?;
    Ok(c.last_insert_rowid())
}

fn update(c: &Connection, table: &str, id: i64, cols: &[(&str, Sql)]) -> Result<()> {
    if cols.is_empty() {
        return Ok(());
    }
    let sets = cols.iter().enumerate().map(|(i, (k, _))| format!("{k} = ?{}", i + 1)).collect::<Vec<_>>().join(", ");
    let sql = format!("UPDATE {table} SET {sets} WHERE id = ?{}", cols.len() + 1);
    let args = cols.iter().map(|(_, v)| v.clone()).chain([Sql::Integer(id)]);
    c.execute(&sql, params_from_iter(args))?;
    Ok(())
}

/// Runs `f` in a savepoint: commits on Ok, rolls back on Err.
fn atomic<T>(c: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    c.execute_batch("SAVEPOINT checklists")?;
    match f() {
        Ok(v) => {
            c.execute_batch("RELEASE checklists")?;
            Ok(v)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK TO checklists; RELEASE checklists");
            Err(e)
        }
    }
}

// ------------------------------------------------------------------ groups

/// F10: next group order_index in a scope (project, or library for None) = max + 1.
fn next_group_order(c: &Connection, project_id: Option<i64>) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COALESCE(MAX(order_index), -1) + 1 FROM checklist_groups WHERE project_id IS ?1",
        [project_id],
        |r| r.get(0),
    )?)
}

/// F10: next item order_index in a group = max + 1 (trashed items count).
fn next_item_order(c: &Connection, group_id: i64) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COALESCE(MAX(order_index), -1) + 1 FROM checklist_items WHERE group_id = ?1",
        [group_id],
        |r| r.get(0),
    )?)
}

fn insert_group(c: &Connection, project_id: Option<i64>, ad_domain_id: Option<i64>, mut cols: Vec<(&'static str, Sql)>) -> Result<i64> {
    if !cols.iter().any(|(k, _)| *k == "order_index") {
        cols.push(("order_index", Sql::Integer(next_group_order(c, project_id)?)));
    }
    let id_or_null = |id: Option<i64>| id.map_or(Sql::Null, Sql::Integer);
    cols.push(("project_id", id_or_null(project_id)));
    cols.push(("ad_domain_id", id_or_null(ad_domain_id)));
    insert(c, "checklist_groups", &cols)
}

/// Creates a group. `project_id` None means a library group; the library UI also
/// sends `is_template: true`. `name` is required.
pub fn create_group(c: &Connection, project_id: Option<i64>, fields: &Value) -> Result<i64> {
    let cols = columns(GROUP_FIELDS, fields, true)?;
    if !cols.iter().any(|(k, _)| *k == "name") {
        bail!("Invalid name: required");
    }
    insert_group(c, project_id, None, cols)
}

/// Updates only the provided fields. project_id, ad_domain_id and is_trashed are not updatable.
pub fn update_group(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    get_group(c, id)?;
    update(c, "checklist_groups", id, &columns(GROUP_FIELDS, patch, false)?)
}

/// Soft: sets is_trashed. Hard: deletes the group, its items, their runs and flow steps.
pub fn delete_group(c: &Connection, id: i64, hard: bool) -> Result<()> {
    let sql = if hard { "DELETE FROM checklist_groups WHERE id = ?1" } else { "UPDATE checklist_groups SET is_trashed = 1 WHERE id = ?1" };
    if c.execute(sql, [id])? == 0 {
        bail!("Group not found");
    }
    Ok(())
}

/// Deletes each group like `delete_group`; missing ids are skipped. Returns how many were deleted.
pub fn bulk_delete(c: &Connection, ids: &[i64], hard: bool) -> Result<usize> {
    atomic(c, || Ok(ids.iter().filter(|&&id| delete_group(c, id, hard).is_ok()).count()))
}

// ------------------------------------------------------------------ items

/// Creates an item. `name` and `command_template` (may be empty) are required.
pub fn create_item(c: &Connection, group_id: i64, fields: &Value) -> Result<i64> {
    let mut cols = columns(ITEM_FIELDS, fields, true)?;
    for key in ["name", "command_template"] {
        if !cols.iter().any(|(k, _)| *k == key) {
            bail!("Invalid {key}: required");
        }
    }
    get_group(c, group_id)?;
    if !cols.iter().any(|(k, _)| *k == "order_index") {
        cols.push(("order_index", Sql::Integer(next_item_order(c, group_id)?)));
    }
    cols.push(("group_id", Sql::Integer(group_id)));
    insert(c, "checklist_items", &cols)
}

/// Updates only the provided fields (F3: includes finding_template). group_id and is_trashed are not updatable.
pub fn update_item(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    get_item(c, id)?;
    update(c, "checklist_items", id, &columns(ITEM_FIELDS, patch, false)?)
}

/// Soft: sets is_trashed (runs kept). Hard: deletes the item with its runs and flow steps.
pub fn delete_item(c: &Connection, id: i64, hard: bool) -> Result<()> {
    let sql = if hard { "DELETE FROM checklist_items WHERE id = ?1" } else { "UPDATE checklist_items SET is_trashed = 1 WHERE id = ?1" };
    if c.execute(sql, [id])? == 0 {
        bail!("Item not found");
    }
    Ok(())
}

/// Like `bulk_delete`, for items.
pub fn bulk_delete_items(c: &Connection, ids: &[i64], hard: bool) -> Result<usize> {
    atomic(c, || Ok(ids.iter().filter(|&&id| delete_item(c, id, hard).is_ok()).count()))
}

// ------------------------------------------------------------------ clone and import from library

const EM_DASH: char = '\u{2014}';

/// Copies a group into a project (F5, F11): description, icon, color, speed_profile and
/// every item field, skipping trashed items. The copy is never a template and has the
/// default-import/auth flags cleared. With a domain the name gets " <em dash> <domain>".
/// order_index = max + 1 in the project; items keep their own order_index.
pub fn clone_group(c: &Connection, group_id: i64, project_id: i64, ad_domain_id: Option<i64>) -> Result<i64> {
    let tmpl = get_group(c, group_id)?;
    let name = match ad_domain_name(c, ad_domain_id)? {
        Some(d) => format!("{} {EM_DASH} {d}", tmpl.name),
        None => tmpl.name.clone(),
    };
    atomic(c, || {
        let order = next_group_order(c, Some(project_id))?;
        c.execute(
            "INSERT INTO checklist_groups (project_id, ad_domain_id, name, description, icon, color, order_index, speed_profile)
             SELECT ?1, ?2, ?3, description, icon, color, ?4, speed_profile FROM checklist_groups WHERE id = ?5",
            params![project_id, ad_domain_id, name, order, group_id],
        )?;
        let new_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO checklist_items (group_id, name, description, command_template, output_regex, variables,
                 input_definitions, storage_policy, parameter_schema, target_filter, order_index, enabled, timeout,
                 alert_patterns, finding_template, tags)
             SELECT ?1, name, description, command_template, output_regex, variables, input_definitions,
                 storage_policy, parameter_schema, target_filter, order_index, enabled, timeout,
                 alert_patterns, finding_template, tags
             FROM checklist_items WHERE group_id = ?2 AND is_trashed = 0 ORDER BY order_index, id",
            params![new_id, group_id],
        )?;
        Ok(new_id)
    })
}

fn clone_all(c: &Connection, ids: Vec<i64>, project_id: i64, ad_domain_id: Option<i64>) -> Result<Vec<i64>> {
    atomic(c, || ids.into_iter().map(|id| clone_group(c, id, project_id, ad_domain_id)).collect())
}

/// Manual "Import Selected": clones the given library groups (project NULL only,
/// missing ids ignored, no dedupe) into a project, in library order.
pub fn import_templates(c: &Connection, project_id: i64, template_group_ids: &[i64], ad_domain_id: Option<i64>) -> Result<Vec<i64>> {
    let marks = vec!["?"; template_group_ids.len()].join(",");
    let sql = format!("SELECT id FROM checklist_groups WHERE project_id IS NULL AND id IN ({marks}) ORDER BY order_index, id");
    let ids = c.prepare(&sql)?.query_map(params_from_iter(template_group_ids), |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
    clone_all(c, ids, project_id, ad_domain_id)
}

/// Imports every library template (project NULL, is_template). Empty when there are none.
pub fn import_all_templates(c: &Connection, project_id: i64, ad_domain_id: Option<i64>) -> Result<Vec<i64>> {
    let ids = c
        .prepare("SELECT id FROM checklist_groups WHERE project_id IS NULL AND is_template = 1 ORDER BY order_index, id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    clone_all(c, ids, project_id, ad_domain_id)
}

// ------------------------------------------------------------------ export

/// Ids of the groups a scope exports: a project's groups, or the library's for None
/// (trashed ones included), in display order.
pub fn export_group_ids(c: &Connection, project_id: Option<i64>) -> Result<Vec<i64>> {
    Ok(c.prepare("SELECT id FROM checklist_groups WHERE project_id IS ?1 ORDER BY order_index, id")?
        .query_map([project_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// `checklists_export_<UTC timestamp>.json`
pub fn export_filename(c: &Connection) -> Result<String> {
    let ts: String = c.query_row("SELECT strftime('%Y%m%d_%H%M%S', 'now')", [], |r| r.get(0))?;
    Ok(format!("checklists_export_{ts}.json"))
}

/// `{groups: [...]}` in the library item layout (F4: keeps variables and target_filter).
/// Trashed items are included; unknown group ids are skipped.
pub fn export_checklists(c: &Connection, group_ids: &[i64]) -> Result<Value> {
    let mut groups = Vec::new();
    for &id in group_ids {
        let Ok(g) = get_group(c, id) else { continue };
        let items: Vec<Value> = views(c, id, false)?.into_iter().map(|v| export_item(&v.item)).collect();
        let mut m = Map::new();
        m.insert("name".into(), g.name.into());
        m.insert("description".into(), g.description.into());
        m.insert("is_default_import".into(), g.is_default_import.into());
        m.insert("requires_auth".into(), g.requires_auth.into());
        m.insert("speed_profile".into(), g.speed_profile.into());
        m.insert("items".into(), items.into());
        groups.push(Value::Object(m));
    }
    Ok(serde_json::json!({ "groups": groups }))
}

fn export_item(i: &ChecklistItem) -> Value {
    serde_json::json!({
        "name": i.name,
        "description": i.description,
        "command_template": i.command_template,
        "output_regex": i.output_regex,
        "variables": i.variables,
        "input_definitions": i.input_definitions,
        "storage_policy": i.storage_policy,
        "parameter_schema": i.parameter_schema,
        "target_filter": i.target_filter,
        "timeout": i.timeout,
        "alert_patterns": i.alert_patterns,
        "finding_template": i.finding_template,
        "tags": i.tags,
        "enabled": i.enabled,
    })
}

// ------------------------------------------------------------------ import file

/// Imports a checklist file into a project (project_id Some) or the library (None).
/// Accepts both formats (F4): `{groups: [...]}` and `{checklists: {groups: [...]}}`.
/// Returns the new group ids. Same as `import_checklists_into_domain` without a domain.
pub fn import_checklists(c: &Connection, project_id: Option<i64>, json: &Value) -> Result<Vec<i64>> {
    import_checklists_into_domain(c, project_id, None, json)
}

/// As `import_checklists`; for a project target the groups are scoped to `ad_domain_id`
/// and their names get the domain suffix. The domain is ignored for the library.
///
/// Project target: groups are never templates and default/auth flags are cleared.
/// Library target: the file's flags are honored and groups are templates.
/// Everything is validated before anything is written (F6); new groups get order_index
/// max + 1 + position, items their position in the file.
pub fn import_checklists_into_domain(
    c: &Connection,
    project_id: Option<i64>,
    ad_domain_id: Option<i64>,
    json: &Value,
) -> Result<Vec<i64>> {
    let groups = json
        .get("groups")
        .or_else(|| json.get("checklists").and_then(|v| v.get("groups")))
        .ok_or_else(|| anyhow!("Invalid export file format."))?
        .as_array()
        .ok_or_else(|| anyhow!("Invalid export file format: groups must be a list"))?;
    let plan = groups.iter().enumerate().map(|(n, g)| plan_group(g, project_id.is_none()).map_err(|e| anyhow!("Group {}: {e}", n + 1))).collect::<Result<Vec<_>>>()?;
    let domain = if project_id.is_some() { ad_domain_id } else { None };
    let domain_name = ad_domain_name(c, domain)?;

    atomic(c, || {
        let first = next_group_order(c, project_id)?;
        let mut ids = Vec::new();
        for (pos, (mut cols, items)) in plan.into_iter().enumerate() {
            if let Some(d) = &domain_name {
                for (k, v) in cols.iter_mut() {
                    if *k == "name"
                        && let Sql::Text(n) = v
                    {
                        *n = format!("{n} {EM_DASH} {d}");
                    }
                }
            }
            cols.push(("order_index", Sql::Integer(first + pos as i64)));
            let gid = insert_group(c, project_id, domain, cols)?;
            for (j, mut item) in items.into_iter().enumerate() {
                item.push(("order_index", Sql::Integer(j as i64)));
                item.push(("group_id", Sql::Integer(gid)));
                insert(c, "checklist_items", &item)?;
            }
            ids.push(gid);
        }
        Ok(ids)
    })
}

type Cols = Vec<(&'static str, Sql)>;

/// Validates one file group into insertable columns (without order_index).
fn plan_group(g: &Value, library: bool) -> Result<(Cols, Vec<Cols>)> {
    let obj = g.as_object().ok_or_else(|| anyhow!("expected an object"))?;
    // Absent keys take column defaults; nulls count as absent, except speed_profile (F6).
    let mut norm = pick(obj, GROUP_FIELDS, &["order_index", "is_template"]);
    if obj.get("speed_profile").is_some_and(Value::is_null) {
        bail!("Invalid speed_profile: must not be null");
    }
    if !library {
        norm.remove("is_default_import");
        norm.remove("requires_auth");
    }
    norm.insert("is_template".into(), library.into());
    let cols = columns(GROUP_FIELDS, &Value::Object(norm), true)?;
    if !cols.iter().any(|(k, _)| *k == "name") {
        bail!("Invalid name: required");
    }

    let items = match obj.get("items") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) => a,
        Some(_) => bail!("Invalid items: expected a list"),
    };
    let items = items
        .iter()
        .enumerate()
        .map(|(n, i)| plan_item(i).map_err(|e| anyhow!("item {}: {e}", n + 1)))
        .collect::<Result<Vec<_>>>()?;
    Ok((cols, items))
}

fn plan_item(i: &Value) -> Result<Cols> {
    let obj = i.as_object().ok_or_else(|| anyhow!("expected an object"))?;
    if obj.get("timeout").is_some_and(Value::is_null) {
        bail!("Invalid timeout: must not be null");
    }
    let mut norm = pick(obj, ITEM_FIELDS, &["order_index"]);
    norm.entry("command_template").or_insert_with(|| "".into());
    let cols = columns(ITEM_FIELDS, &Value::Object(norm), true)?;
    if !cols.iter().any(|(k, _)| *k == "name") {
        bail!("Invalid name: required");
    }
    Ok(cols)
}

/// Known keys with non-null values, minus `skip`.
fn pick(obj: &Map<String, Value>, spec: &[(&str, Kind)], skip: &[&str]) -> Map<String, Value> {
    spec.iter()
        .filter(|(k, _)| !skip.contains(k))
        .filter_map(|(k, _)| obj.get(*k).filter(|v| !v.is_null()).map(|v| (k.to_string(), v.clone())))
        .collect()
}
