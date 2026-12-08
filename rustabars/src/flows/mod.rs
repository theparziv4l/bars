//! Flow CRUD and JSON import/export. Owned by Task 10.
//!
//! A flow is a list of steps (checklist items to run). `order_index` is the stage number:
//! steps sharing one value run in parallel. Library templates have `project_id` NULL.

pub mod cond;
pub mod engine;

use crate::model::{ChecklistItem, Flow, FlowStep, OnFailure, TargetMode};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Stage number given to steps that sit in a cycle (the editor's fallback).
const CYCLE_ORDER: i64 = 999;

/// A flow with its steps (ordered by stage, then id) and each step's checklist item.
pub struct FlowFull {
    pub flow: Flow,
    pub steps: Vec<(FlowStep, ChecklistItem)>,
}

/// One step as the editor or an import supplies it.
#[derive(Debug, Clone)]
pub struct StepInput {
    pub checklist_item_id: i64,
    pub input_mapping: Value,
    pub condition: Option<String>,
    pub on_failure: OnFailure,
    pub timeout_override: Option<i64>,
    pub target_mode: TargetMode,
    pub target_filter: Value,
    pub ui_position: Value,
}

/// Result of a flows-file import: flows that got at least one step, and what was skipped.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportReport {
    pub count: usize,
    pub warnings: Vec<String>,
}

fn load_flow(c: &Connection, id: i64) -> Result<Flow> {
    c.query_row("SELECT * FROM flows WHERE id = ?1", [id], Flow::from_row)
        .optional()?
        .ok_or_else(|| anyhow!("Flow not found"))
}

/// A project's flows, or the library templates when `project_id` is None. Ordered by name, then id.
pub fn list(c: &Connection, project_id: Option<i64>) -> Result<Vec<Flow>> {
    let mut st = c.prepare("SELECT * FROM flows WHERE project_id IS ?1 ORDER BY name, id")?;
    let rows = st.query_map([project_id], Flow::from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Name of the flow's AD domain, if it has one.
pub fn ad_domain_name(c: &Connection, flow: &Flow) -> Result<Option<String>> {
    let Some(id) = flow.ad_domain_id else { return Ok(None) };
    Ok(c.query_row("SELECT name FROM ad_domains WHERE id = ?1", [id], |r| r.get(0)).optional()?)
}

fn load_steps(c: &Connection, flow_id: i64) -> Result<Vec<(FlowStep, ChecklistItem)>> {
    let mut st = c.prepare("SELECT * FROM flow_steps WHERE flow_id = ?1 ORDER BY order_index, id")?;
    let steps: Vec<FlowStep> = st.query_map([flow_id], FlowStep::from_row)?.collect::<rusqlite::Result<_>>()?;
    steps
        .into_iter()
        .map(|s| {
            let item = c.query_row("SELECT * FROM checklist_items WHERE id = ?1", [s.checklist_item_id], ChecklistItem::from_row)?;
            Ok((s, item))
        })
        .collect()
}

pub fn get(c: &Connection, id: i64) -> Result<FlowFull> {
    let flow = load_flow(c, id)?;
    let steps = load_steps(c, id)?;
    Ok(FlowFull { flow, steps })
}

fn to_text(v: &Value) -> String {
    serde_json::to_string(v).expect("a Value always serializes")
}

/// `v[key]` as a JSON object; missing or null gives `{}`.
fn object_or_empty(v: &Value, key: &str) -> Result<Value> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(json!({})),
        Some(o @ Value::Object(_)) => Ok(o.clone()),
        Some(_) => bail!("{key} must be an object"),
    }
}

fn parse_name(v: &Value) -> Result<&str> {
    match v.as_str() {
        Some(s) if !s.is_empty() && s.chars().count() <= 255 => Ok(s),
        _ => bail!("Flow name must be 1 to 255 characters"),
    }
}

fn parse_tags(v: &Value) -> Result<Value> {
    match v {
        Value::Array(a) if a.iter().all(Value::is_string) => Ok(v.clone()),
        _ => bail!("tags must be a list of strings"),
    }
}

fn parse_bool(v: &Value, key: &str) -> Result<bool> {
    v.as_bool().ok_or_else(|| anyhow!("{key} must be true or false"))
}

/// Step fields other than the item and the order. Missing or null fields take the defaults.
pub(crate) fn parse_step(v: &Value, checklist_item_id: i64) -> Result<StepInput> {
    let on_failure = match v.get("on_failure") {
        None | Some(Value::Null) => OnFailure::Stop,
        Some(x) => x.as_str().unwrap_or_default().parse()?,
    };
    let target_mode = match v.get("target_mode") {
        None | Some(Value::Null) => TargetMode::Inherit,
        Some(x) => x.as_str().unwrap_or_default().parse()?,
    };
    let timeout_override = match v.get("timeout_override") {
        None | Some(Value::Null) => None,
        Some(x) => match x.as_i64() {
            Some(n) if n >= 1 => Some(n),
            _ => bail!("timeout_override must be at least 1"),
        },
    };
    let condition = match v.get("condition") {
        None | Some(Value::Null) => None,
        Some(x) => Some(x.as_str().ok_or_else(|| anyhow!("condition must be text"))?.to_string()),
    };
    Ok(StepInput {
        checklist_item_id,
        input_mapping: object_or_empty(v, "input_mapping")?,
        condition,
        on_failure,
        timeout_override,
        target_mode,
        target_filter: object_or_empty(v, "target_filter")?,
        ui_position: object_or_empty(v, "ui_position")?,
    })
}

/// Steps may only run items of the flow's own project or library template items.
fn validate_items(c: &Connection, project_id: Option<i64>, item_ids: &[i64]) -> Result<()> {
    for &id in item_ids {
        let owner: Option<Option<i64>> = c
            .query_row(
                "SELECT g.project_id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE i.id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        match owner {
            None => bail!("Checklist item {id} not found"),
            Some(Some(p)) if Some(p) != project_id => bail!("Checklist item {id} belongs to another project"),
            Some(_) => {}
        }
    }
    Ok(())
}

struct NewFlow<'a> {
    project_id: Option<i64>,
    ad_domain_id: Option<i64>,
    name: &'a str,
    description: Option<&'a str>,
    is_template: bool,
    is_default_import: bool,
    requires_auth: bool,
    tags: &'a Value,
    flow_definition: &'a Value,
}

fn insert_flow(c: &Connection, f: &NewFlow) -> Result<i64> {
    c.execute(
        "INSERT INTO flows (project_id, ad_domain_id, name, description, is_template, is_default_import, requires_auth, flow_definition, tags)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            f.project_id,
            f.ad_domain_id,
            f.name,
            f.description,
            f.is_template,
            f.is_default_import,
            f.requires_auth,
            to_text(f.flow_definition),
            to_text(f.tags)
        ],
    )?;
    Ok(c.last_insert_rowid())
}

fn insert_step(c: &Connection, flow_id: i64, order_index: i64, s: &StepInput) -> Result<()> {
    c.execute(
        "INSERT INTO flow_steps (flow_id, checklist_item_id, order_index, input_mapping, condition, on_failure,
                                 timeout_override, target_mode, target_filter, ui_position)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            flow_id,
            s.checklist_item_id,
            order_index,
            to_text(&s.input_mapping),
            s.condition,
            s.on_failure,
            s.timeout_override,
            s.target_mode,
            to_text(&s.target_filter),
            to_text(&s.ui_position)
        ],
    )?;
    Ok(())
}

/// Creates a flow in the project (or the library when None). `fields`: name (required), description,
/// is_template, is_default_import, requires_auth, tags, and optional `steps` (each with
/// `checklist_item_id` and the usual step fields; `order_index` defaults to the array position).
/// Like Python, the new flow's `flow_definition` is `{"steps": <the steps as given>}`.
pub fn create(c: &Connection, project_id: Option<i64>, fields: &Value) -> Result<i64> {
    let name = parse_name(fields.get("name").unwrap_or(&Value::Null))?;
    let flag = |key: &str| match fields.get(key) {
        None => Ok(false),
        Some(v) => parse_bool(v, key),
    };
    let tags = match fields.get("tags") {
        None => json!([]),
        Some(t) => parse_tags(t)?,
    };
    let description = match fields.get("description") {
        None | Some(Value::Null) => None,
        Some(d) => Some(d.as_str().ok_or_else(|| anyhow!("description must be text"))?),
    };
    let raw_steps = match fields.get("steps") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => bail!("steps must be a list"),
    };
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (i, raw) in raw_steps.iter().enumerate() {
        let item = raw.get("checklist_item_id").and_then(Value::as_i64).ok_or_else(|| anyhow!("Step {} needs checklist_item_id", i + 1))?;
        let order = raw.get("order_index").and_then(Value::as_i64).unwrap_or(i as i64);
        steps.push((order, parse_step(raw, item)?));
    }

    let tx = crate::db::write_tx(c)?;
    let item_ids: Vec<i64> = steps.iter().map(|(_, s)| s.checklist_item_id).collect();
    validate_items(&tx, project_id, &item_ids)?;
    let id = insert_flow(
        &tx,
        &NewFlow {
            project_id,
            ad_domain_id: None,
            name,
            description,
            is_template: flag("is_template")?,
            is_default_import: flag("is_default_import")?,
            requires_auth: flag("requires_auth")?,
            tags: &tags,
            flow_definition: &json!({"steps": raw_steps}),
        },
    )?;
    for (order, s) in &steps {
        insert_step(&tx, id, *order, s)?;
    }
    tx.commit()?;
    Ok(id)
}

/// Updates scalar fields that are present in `fields`: name, description, is_template,
/// is_default_import, requires_auth, tags, flow_definition. Steps change through `save`.
pub fn update(c: &Connection, id: i64, fields: &Value) -> Result<()> {
    load_flow(c, id)?;
    let tx = crate::db::write_tx(c)?;
    let set = |col: &str, v: &dyn rusqlite::ToSql| tx.execute(&format!("UPDATE flows SET {col} = ?1 WHERE id = ?2"), params![v, id]);
    if let Some(v) = fields.get("name") {
        set("name", &parse_name(v)?)?;
    }
    match fields.get("description") {
        None => {}
        Some(Value::Null) => {
            set("description", &Option::<String>::None)?;
        }
        Some(d) => {
            set("description", &d.as_str().ok_or_else(|| anyhow!("description must be text"))?)?;
        }
    }
    for key in ["is_template", "is_default_import", "requires_auth"] {
        if let Some(v) = fields.get(key) {
            set(key, &parse_bool(v, key)?)?;
        }
    }
    if let Some(v) = fields.get("tags") {
        set("tags", &to_text(&parse_tags(v)?))?;
    }
    if let Some(v) = fields.get("flow_definition") {
        if !v.is_object() {
            bail!("flow_definition must be an object");
        }
        set("flow_definition", &to_text(v))?;
    }
    tx.commit()?;
    Ok(())
}

/// Longest-path depth of every node (Kahn). Nodes on a cycle stay None.
pub fn depths(n: usize, edges: &[(usize, usize)]) -> Result<Vec<Option<i64>>> {
    let mut indegree = vec![0usize; n];
    let mut next = vec![Vec::new(); n];
    for &(from, to) in edges {
        if from >= n || to >= n {
            bail!("Edge {from} -> {to} refers to a step that does not exist");
        }
        next[from].push(to);
        indegree[to] += 1;
    }
    let mut depth = vec![0i64; n];
    let mut seen = vec![false; n];
    let mut queue: std::collections::VecDeque<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    while let Some(i) = queue.pop_front() {
        seen[i] = true;
        for &j in &next[i] {
            depth[j] = depth[j].max(depth[i] + 1);
            indegree[j] -= 1;
            if indegree[j] == 0 {
                queue.push_back(j);
            }
        }
    }
    Ok((0..n).map(|i| seen[i].then_some(depth[i])).collect())
}

/// Editor save. Replaces all steps of the flow; `order_index` is each step's longest-path depth
/// through `edges` (indexes into `steps`), 999 for steps in a cycle. `flow_definition.edges` becomes
/// the depth pairs of edges between steps that got a depth; other keys stay. Input mappings are stored
/// exactly as given, so `{Item Name.key}`, literal and multi-placeholder mappings survive (F1).
pub fn save(c: &mut Connection, id: i64, steps: &[StepInput], edges: &[(usize, usize)]) -> Result<()> {
    let flow = load_flow(c, id)?;
    let depth = depths(steps.len(), edges)?;
    let order: Vec<i64> = depth.iter().map(|d| d.unwrap_or(CYCLE_ORDER)).collect();
    let built: Vec<Value> = edges
        .iter()
        .filter_map(|&(a, b)| Some(json!({"source": depth[a]?, "target": depth[b]?})))
        .collect();
    let mut definition = match flow.flow_definition {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    definition.insert("edges".into(), Value::Array(built));

    let tx = crate::db::write_tx(c)?;
    let item_ids: Vec<i64> = steps.iter().map(|s| s.checklist_item_id).collect();
    validate_items(&tx, flow.project_id, &item_ids)?;
    tx.execute("DELETE FROM flow_steps WHERE flow_id = ?1", [id])?;
    let mut sorted: Vec<usize> = (0..steps.len()).collect();
    sorted.sort_by_key(|&i| order[i]);
    for i in sorted {
        insert_step(&tx, id, order[i], &steps[i])?;
    }
    tx.execute("UPDATE flows SET flow_definition = ?1 WHERE id = ?2", params![to_text(&Value::Object(definition)), id])?;
    tx.commit()?;
    Ok(())
}

/// Hard delete; steps and runs go with it (no guard for an active run, as in Python).
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    if c.execute("DELETE FROM flows WHERE id = ?1", [id])? == 0 {
        bail!("Flow not found");
    }
    Ok(())
}

/// First item id per name among a project's live (not trashed) non-template items in one domain scope.
fn project_clone_items(c: &Connection, project_id: i64, ad_domain_id: Option<i64>) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare(
        "SELECT i.name, i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id = ?1 AND g.is_template = 0 AND g.ad_domain_id IS ?2 AND g.is_trashed = 0 AND i.is_trashed = 0
         ORDER BY g.order_index, i.order_index, i.id",
    )?;
    let mut map = HashMap::new();
    for row in st.query_map(params![project_id, ad_domain_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (name, id) = row?;
        map.entry(name).or_insert(id);
    }
    Ok(map)
}

/// Copies a library flow into a project. Each step is re-pointed to the project's own item with the
/// same name (in the domain's scope, or outside any domain when `ad_domain_id` is None); a step with no
/// match keeps the template item. Returns the new flow id.
pub fn clone_into_project(c: &Connection, flow_id: i64, project_id: i64, ad_domain_id: Option<i64>) -> Result<i64> {
    let tmpl = get(c, flow_id)?;
    if tmpl.flow.project_id.is_some() {
        bail!("Only library flows can be copied into a project");
    }
    let tx = crate::db::write_tx(c)?;
    let items = project_clone_items(&tx, project_id, ad_domain_id)?;
    let new_id = insert_flow(
        &tx,
        &NewFlow {
            project_id: Some(project_id),
            ad_domain_id,
            name: &tmpl.flow.name,
            description: tmpl.flow.description.as_deref(),
            is_template: false,
            is_default_import: false,
            requires_auth: false,
            tags: &tmpl.flow.tags,
            flow_definition: &tmpl.flow.flow_definition,
        },
    )?;
    for (s, item) in &tmpl.steps {
        let input = StepInput {
            checklist_item_id: items.get(&item.name).copied().unwrap_or(s.checklist_item_id),
            input_mapping: s.input_mapping.clone(),
            condition: s.condition.clone(),
            on_failure: s.on_failure,
            timeout_override: s.timeout_override,
            target_mode: s.target_mode,
            target_filter: s.target_filter.clone(),
            ui_position: s.ui_position.clone(),
        };
        insert_step(&tx, new_id, s.order_index, &input)?;
    }
    tx.commit()?;
    Ok(new_id)
}

/// Item ids by name for the given owner scope; on duplicate names the highest id wins.
fn item_map(c: &Connection, project_id: Option<i64>, ad_domain_id: Option<i64>) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare(
        "SELECT i.name, i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id IS ?1 AND (?2 IS NULL OR g.ad_domain_id = ?2) ORDER BY i.id",
    )?;
    let rows = st.query_map(params![project_id, ad_domain_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Where imported steps find their items. Never another project's items.
struct Lookup {
    domain: HashMap<String, i64>,
    project: HashMap<String, i64>,
    library: HashMap<String, i64>,
}

impl Lookup {
    fn new(c: &Connection, project_id: Option<i64>, ad_domain_id: Option<i64>) -> Result<Lookup> {
        let domain = match (project_id, ad_domain_id) {
            (Some(_), Some(_)) => item_map(c, project_id, ad_domain_id)?,
            _ => HashMap::new(),
        };
        Ok(Lookup { domain, project: item_map(c, project_id, None)?, library: item_map(c, None, None)? })
    }

    fn find(&self, name: &str) -> Option<i64> {
        [&self.domain, &self.project, &self.library].iter().find_map(|m| m.get(name).copied())
    }
}

/// Imports one flow entry. Returns (flow id, warnings, steps added). Runs in the caller's transaction.
fn import_one(c: &Connection, project_id: Option<i64>, ad_domain_id: Option<i64>, lookup: &Lookup, flow: &Value) -> Result<(i64, Vec<String>, usize)> {
    let name = flow.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("Flow entry has no name"))?;
    let in_library = project_id.is_none();
    let flag = |key: &str| in_library && flow.get(key).and_then(Value::as_bool).unwrap_or(false);
    let tags = match flow.get("tags") {
        Some(t @ Value::Array(_)) => t.clone(),
        _ => json!([]),
    };
    let definition = match flow.get("flow_definition") {
        Some(d @ Value::Object(_)) => d.clone(),
        _ => json!({}),
    };
    let flow_id = insert_flow(
        c,
        &NewFlow {
            project_id,
            ad_domain_id: ad_domain_id.filter(|_| project_id.is_some()),
            name,
            description: flow.get("description").and_then(Value::as_str),
            is_template: in_library,
            is_default_import: flag("is_default_import"),
            requires_auth: flag("requires_auth"),
            tags: &tags,
            flow_definition: &definition,
        },
    )?;

    let mut warnings = Vec::new();
    let mut added = 0;
    let steps = match flow.get("steps") {
        Some(Value::Array(a)) => a.as_slice(),
        _ => &[],
    };
    for (i, raw) in steps.iter().enumerate() {
        let item_name = raw.get("checklist_item_name").and_then(Value::as_str);
        let Some(item_id) = item_name.and_then(|n| lookup.find(n)) else {
            warnings.push(format!("Flow '{name}': Step {} skipped. Item '{}' not found.", i + 1, item_name.unwrap_or("None")));
            continue;
        };
        let order = raw.get("order_index").and_then(Value::as_i64).unwrap_or(i as i64);
        insert_step(c, flow_id, order, &parse_step(raw, item_id).with_context(|| format!("Flow '{name}': step {}", i + 1))?)?;
        added += 1;
    }
    Ok((flow_id, warnings, added))
}

/// Imports one flow entry (the shape `export_json` writes): steps resolve their items by name.
/// Into the library when `project_id` is None, else into the project (project items first, then
/// library items). Steps whose item is unknown are skipped. Returns the new flow id.
pub fn import_json(c: &Connection, project_id: Option<i64>, flow: &Value) -> Result<i64> {
    let tx = crate::db::write_tx(c)?;
    let id = import_one_in(&tx, project_id, flow, &mut Vec::new())?;
    tx.commit()?;
    Ok(id)
}

/// `import_json` without a transaction of its own, for callers that already run one (whole-library
/// import). Skipped-step warnings are appended to `warnings`. Returns the new flow id.
pub(crate) fn import_one_in(c: &Connection, project_id: Option<i64>, flow: &Value, warnings: &mut Vec<String>) -> Result<i64> {
    let lookup = Lookup::new(c, project_id, None)?;
    let (id, mut w, _) = import_one(c, project_id, None, &lookup, flow)?;
    warnings.append(&mut w);
    Ok(id)
}

/// Imports a flows file (`{"flows": [...]}`) in one transaction. With a project and a domain, the
/// domain's items are looked up first. A flow with no importable step is still created, with a warning.
pub fn import_file(c: &Connection, project_id: Option<i64>, ad_domain_id: Option<i64>, data: &Value) -> Result<ImportReport> {
    let list = data.get("flows").and_then(Value::as_array).ok_or_else(|| anyhow!("Invalid export file format."))?;
    let tx = crate::db::write_tx(c)?;
    let lookup = Lookup::new(&tx, project_id, ad_domain_id)?;
    let mut report = ImportReport { count: 0, warnings: Vec::new() };
    for flow in list {
        let (_, mut warnings, added) = import_one(&tx, project_id, ad_domain_id, &lookup, flow)?;
        report.warnings.append(&mut warnings);
        if added > 0 {
            report.count += 1;
        } else {
            let name = flow.get("name").and_then(Value::as_str).unwrap_or_default();
            report.warnings.push(format!("Flow '{name}': No steps could be imported."));
        }
    }
    tx.commit()?;
    Ok(report)
}

/// One flow in the portable export shape; steps refer to items by name.
pub fn export_json(c: &Connection, id: i64) -> Result<Value> {
    let full = get(c, id)?;
    let steps: Vec<Value> = full
        .steps
        .iter()
        .map(|(s, item)| {
            json!({
                "checklist_item_name": item.name,
                "order_index": s.order_index,
                "input_mapping": s.input_mapping,
                "condition": s.condition,
                "on_failure": s.on_failure,
                "timeout_override": s.timeout_override,
                "target_mode": s.target_mode,
                "target_filter": s.target_filter,
                "ui_position": s.ui_position,
            })
        })
        .collect();
    let f = full.flow;
    Ok(json!({
        "name": f.name,
        "description": f.description,
        "is_default_import": f.is_default_import,
        "requires_auth": f.requires_auth,
        "tags": f.tags,
        "flow_definition": f.flow_definition,
        "steps": steps,
    }))
}

/// `{"flows": [...]}` for one flow, a project's flows, or (neither given) the library templates.
pub fn export_flows(c: &Connection, project_id: Option<i64>, flow_id: Option<i64>) -> Result<Value> {
    let ids: Vec<i64> = match (flow_id, project_id) {
        (Some(id), _) => c.query_row("SELECT id FROM flows WHERE id = ?1", [id], |r| r.get(0)).optional()?.into_iter().collect(),
        (None, p) => {
            let mut st = c.prepare("SELECT id FROM flows WHERE project_id IS ?1 ORDER BY id")?;
            st.query_map([p], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        }
    };
    let flows = ids.into_iter().map(|id| export_json(c, id)).collect::<Result<Vec<_>>>()?;
    Ok(json!({ "flows": flows }))
}
