//! Flow engine: stage barrier, conditions, failure policy, pause/resume, cancel.
//! Port of `core/flow_manager.py` and the run actions of `api/flows.py`. Owned by Task 26.
//!
//! A flow run is a `flow_executions` row; each step run is an `executions` row carrying the run
//! id and its stage number (`flow_step_index` = the step's `order_index`). Stages run in
//! ascending order and are a barrier: the next stage starts when every row of the current one is
//! terminal. The engine keeps no state of its own; everything is read back from the database.
//!
//! [`spawn_listener`] reacts to terminal `ExecutionStatus` events (sent after the commit they
//! describe) and advances the run. Every state change of one run (an event, pause, resume,
//! cancel, start) runs under that run's lock, so parallel completions and user actions never
//! interleave. The critical sections are plain synchronous code, so the lock is a std mutex and
//! `pause` / `cancel` can be called from any thread.
//!
//! Pause cancels the active rows of the run. Resume re-runs the paused stage as a new
//! generation (`flow_generation` in the row's variables): rows of older generations are ignored
//! when a stage is evaluated, so rows cancelled by the pause never cancel the resumed stage.

use crate::db;
use crate::events::Event;
use crate::exec::run::{AlreadyActive, Engine, ExecRequest, NOW, blocking, status_event};
use crate::exec::spawn;
use crate::flows::{self, FlowFull, cond};
use crate::model::{ExecStatus, Flow, FlowExecution, FlowStatus, FlowStep, OnFailure, TargetMode};
use crate::parse::output;
use crate::pycompat::py_str;
use crate::templating::{self, Mode};
use crate::variables::{self, VarCtx, is_unset};
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

/// Hosts a step may fan out to (Python `limit(5000)`).
const HOST_LIMIT: i64 = 5000;
/// Row variables that are the orchestrator's or this engine's bookkeeping, never flow context.
const INTERNAL_VARS: [&str; 4] = ["parent_execution_id", "is_batch_parent", "target_count", "flow_generation"];
const GENERATION_KEY: &str = "flow_generation";

/// What a run starts with.
#[derive(Debug, Clone, Default)]
pub struct FlowStart {
    /// Overrides project variables; empty values are ignored.
    pub variables: Map<String, Value>,
    pub target: Option<String>,
    pub targets: Vec<String>,
    pub host_id: Option<i64>,
}

// ---------------------------------------------------------------------- per-run lock

static LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Runs `f` while holding the run's lock. Once the run is over (or gone) its lock entry is
/// dropped; a late event that recreates it hits the terminal guard and drops it again.
fn locked<T>(c: &Connection, id: &str, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let lock = Arc::clone(LOCKS.lock().unwrap_or_else(PoisonError::into_inner).entry(id.to_string()).or_default());
    let out = {
        let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
        f(c)
    };
    let live = load_run(c, id).ok().flatten().is_some_and(|r| !r.status.is_terminal());
    if !live {
        LOCKS.lock().unwrap_or_else(PoisonError::into_inner).remove(id);
    }
    out
}

// ---------------------------------------------------------------------- listener

/// Subscribes to the bus (before returning, so no later event is missed) and advances runs
/// when a step ends. Call it inside the runtime that runs the engine.
pub fn spawn_listener(engine: Arc<Engine>) -> JoinHandle<()> {
    let mut rx = engine.bus.subscribe();
    tokio::spawn(async move {
        loop {
            let work: Option<Box<dyn FnOnce() -> Result<()> + Send>> = match rx.recv().await {
                Ok(Event::ExecutionStatus { execution_id, status, .. }) if status.is_terminal() => {
                    let e = Arc::clone(&engine);
                    Some(Box::new(move || on_terminal(&e, execution_id)))
                }
                Ok(_) => None,
                // Events were lost: look at every running run again instead of guessing.
                Err(RecvError::Lagged(_)) => {
                    let e = Arc::clone(&engine);
                    Some(Box::new(move || recheck_running(&e)))
                }
                Err(RecvError::Closed) => break,
            };
            if let Some(work) = work
                && let Err(e) = blocking(work).await
            {
                eprintln!("[flow] event handling failed: {e:#}");
            }
        }
    })
}

/// A step row ended: evaluate its stage. Batch children are ignored, their parent row stands
/// for the step and ends after them.
fn on_terminal(engine: &Arc<Engine>, execution_id: i64) -> Result<()> {
    let c = engine.conn()?;
    let row: Option<(Option<String>, Option<i64>, String)> = c
        .query_row("SELECT flow_execution_id, flow_step_index, variables_used FROM executions WHERE id = ?1", [execution_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((Some(run), Some(stage), used)) = row else { return Ok(()) };
    if is_child(&parse(&used)) {
        return Ok(());
    }
    evaluate_or_fail(engine, &c, &run, stage)
}

/// Evaluates the stage under the run's lock. If that fails, nothing would ever evaluate the run
/// again, so the run ends as failed with the error instead of staying "running" forever.
fn evaluate_or_fail(engine: &Arc<Engine>, c: &Connection, run: &str, stage: i64) -> Result<()> {
    // A busy database is transient and the evaluation reads its state afresh, so it is tried
    // again before the run is given up.
    let Err(e) = db::retry_busy(|| locked(c, run, |c| evaluate_stage(engine, c, run, stage))) else { return Ok(()) };
    eprintln!("[flow {run}] evaluating stage {stage} failed: {e:#}");
    let error = format!("Flow engine error at stage {stage}: {e:#}");
    db::retry_busy(|| locked(c, run, |c| finalize(engine, c, run, FlowStatus::Failed, Some(&error))))
}

fn recheck_running(engine: &Arc<Engine>) -> Result<()> {
    let c = engine.conn()?;
    let runs: Vec<(String, Option<i64>)> = c
        .prepare(
            "SELECT f.id, (SELECT MAX(flow_step_index) FROM executions WHERE flow_execution_id = f.id)
             FROM flow_executions f WHERE f.status = 'running'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (run, stage) in runs {
        if let Some(stage) = stage {
            evaluate_or_fail(engine, &c, &run, stage)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------- rows

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn is_child(used: &Value) -> bool {
    used.get("parent_execution_id").is_some_and(|v| !v.is_null())
}

fn load_run(c: &Connection, id: &str) -> Result<Option<FlowExecution>> {
    Ok(c.query_row("SELECT * FROM flow_executions WHERE id = ?1", [id], FlowExecution::from_row).optional()?)
}

/// One execution of a run.
struct StepRow {
    id: i64,
    item_id: i64,
    item_name: String,
    status: ExecStatus,
    stage: Option<i64>,
    used: Value,
    parsed: Value,
    started_at: Option<String>,
    completed_at: Option<String>,
    exit_code: Option<i64>,
}

impl StepRow {
    fn is_child(&self) -> bool {
        is_child(&self.used)
    }

    fn is_batch_parent(&self) -> bool {
        self.used.get("is_batch_parent").and_then(Value::as_bool) == Some(true)
    }

    fn generation(&self) -> i64 {
        self.used.get(GENERATION_KEY).and_then(Value::as_i64).unwrap_or(0)
    }
}

fn load_rows(c: &Connection, run_id: &str) -> Result<Vec<StepRow>> {
    let mut st = c.prepare(
        "SELECT e.id, e.item_id, i.name, e.status, e.flow_step_index, e.variables_used, e.parsed_output,
                e.started_at, e.completed_at, e.exit_code
         FROM executions e JOIN checklist_items i ON i.id = e.item_id
         WHERE e.flow_execution_id = ?1 AND e.deleted_at IS NULL ORDER BY e.id",
    )?;
    let rows = st
        .query_map([run_id], |r| {
            Ok(StepRow {
                id: r.get(0)?,
                item_id: r.get(1)?,
                item_name: r.get(2)?,
                status: r.get(3)?,
                stage: r.get(4)?,
                used: parse(&r.get::<_, String>(5)?),
                parsed: parse(&r.get::<_, String>(6)?),
                started_at: r.get(7)?,
                completed_at: r.get(8)?,
                exit_code: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The rows that decide a stage: batch children excluded (their parent stands for them), and
/// only the newest generation (a resumed stage replaces the rows the pause cancelled).
fn live_stage(rows: &[StepRow], stage: i64) -> Vec<&StepRow> {
    let own: Vec<&StepRow> = rows.iter().filter(|r| r.stage == Some(stage) && !r.is_child()).collect();
    let newest = own.iter().map(|r| r.generation()).max().unwrap_or(0);
    own.into_iter().filter(|r| r.generation() == newest).collect()
}

fn current_generation(rows: &[StepRow]) -> i64 {
    rows.iter().map(StepRow::generation).max().unwrap_or(0).max(1)
}

// ---------------------------------------------------------------------- variables and context

/// Project variables as flows see them: global, then AD domain, then host; empty values are
/// unset (F8). Stored outputs are not included (the run adds them when a step starts).
fn project_vars(c: &Connection, flow: &Flow, host_id: Option<i64>) -> Result<Map<String, Value>> {
    let Some(project_id) = flow.project_id else { return Ok(Map::new()) };
    let domain = match (flow.ad_domain_id, host_id) {
        (Some(d), _) => Some(d),
        (None, Some(h)) => c
            .query_row(
                "SELECT d.id FROM hosts h JOIN ad_domains d ON d.project_id = ?2 AND d.name = json_extract(h.extra_data, '$.domain')
                 AND d.deleted_at IS NULL WHERE h.id = ?1 ORDER BY d.id LIMIT 1",
                params![h, project_id],
                |r| r.get(0),
            )
            .optional()?,
        (None, None) => None,
    };
    let all = variables::list(c, project_id)?;
    let layers = [
        all.iter().filter(|v| v.host_id.is_none() && v.ad_domain_id.is_none()).collect::<Vec<_>>(),
        all.iter().filter(|v| domain.is_some() && v.ad_domain_id == domain).collect(),
        all.iter().filter(|v| host_id.is_some() && v.host_id == host_id).collect(),
    ];
    let mut vars = Map::new();
    for v in layers.into_iter().flatten().filter(|v| !is_unset(&v.value)) {
        vars.insert(v.key.clone(), v.value.clone());
    }
    Ok(vars)
}

/// Python `merge_set_values`: entries that carry a value overwrite.
fn merge_set(base: &mut Map<String, Value>, incoming: &Map<String, Value>) {
    for (k, v) in incoming.iter().filter(|(_, v)| !is_unset(v)) {
        base.insert(k.clone(), v.clone());
    }
}

/// Python `_inject_targets`.
fn inject_targets(vars: &mut Map<String, Value>, target: Option<&str>, targets: &[String]) {
    let mut target = target.filter(|t| !t.is_empty());
    if let Some(first) = targets.first() {
        vars.insert("targets".into(), json!(targets));
        target = target.or(Some(first));
    }
    if let Some(t) = target {
        vars.insert("target".into(), json!(t));
    }
}

fn run_targets(run: &FlowExecution) -> Vec<String> {
    run.targets.as_array().map(|a| a.iter().map(py_str).collect()).unwrap_or_default()
}

/// Flow-wide variables for scheduling a stage: project variables, the run's request variables,
/// the variables of the first stage's rows (so values a first step injected reach every later
/// stage), the flow id and the run's targets.
fn base_vars(c: &Connection, flow: &Flow, run: &FlowExecution, rows: &[StepRow]) -> Result<Map<String, Value>> {
    let mut vars = project_vars(c, flow, run.host_id)?;
    if let Some(request) = run.variables.as_object() {
        merge_set(&mut vars, request);
    }
    if let Some(first) = rows.iter().filter_map(|r| r.stage).min() {
        for r in rows.iter().filter(|r| r.stage == Some(first) && !r.is_child()) {
            if let Some(used) = r.used.as_object() {
                let own: Map<String, Value> = used.iter().filter(|(k, _)| !INTERNAL_VARS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
                merge_set(&mut vars, &own);
            }
        }
    }
    vars.insert("flow_id".into(), json!(flow.id));
    inject_targets(&mut vars, run.target.as_deref(), &run_targets(run));
    Ok(vars)
}

/// What `{N.key}`, `{Item Name.key}` can see (F7): outputs per execution id, per item name
/// (newest row of the item) and per stage index. These are separate key spaces; a stage index
/// wins over an execution id of the same number. Values are the stored
/// `{value, data_type, match_count}` wrappers. A batch's children never stand in for it.
fn make_ctx(c: &Connection, flow: &Flow, run: &FlowExecution, rows: &[StepRow]) -> Result<VarCtx> {
    let mut ctx = VarCtx { vars: base_vars(c, flow, run, rows)?, ..VarCtx::default() };
    for r in rows {
        let outputs = r.parsed.as_object().cloned().unwrap_or_default();
        if !outputs.is_empty() {
            ctx.outputs_by_execution.insert(r.id, outputs.clone());
        }
        if r.is_child() {
            continue;
        }
        if let Some(stage) = r.stage
            && !outputs.is_empty()
        {
            ctx.stage_outputs.insert(stage, outputs.clone());
        }
        ctx.outputs_by_item.insert(r.item_name.clone(), outputs);
    }
    Ok(ctx)
}

/// `{key: [values]}` over a batch parent's children: one list level flattened, duplicates
/// dropped, first-seen order.
fn aggregate_children(c: &Connection, parent: i64) -> Result<Map<String, Value>> {
    let mut st = c.prepare(
        "SELECT parsed_output FROM executions
         WHERE json_extract(variables_used, '$.parent_execution_id') = ?1 AND deleted_at IS NULL ORDER BY id",
    )?;
    let mut agg: Map<String, Value> = Map::new();
    for text in st.query_map([parent], |r| r.get::<_, String>(0))? {
        let Value::Object(output) = parse(&text?) else { continue };
        for (key, wrapper) in output {
            let inner = match wrapper {
                Value::Object(o) => o.get("value").cloned().unwrap_or(Value::Null),
                other => other,
            };
            let Value::Array(bucket) = agg.entry(key).or_insert_with(|| Value::Array(Vec::new())) else { continue };
            let items = match inner {
                Value::Array(a) => a,
                other => vec![other],
            };
            for item in items {
                if !bucket.contains(&item) {
                    bucket.push(item);
                }
            }
        }
    }
    Ok(agg)
}

fn render_raw(text: &str, ctx: &VarCtx) -> templating::Rendered {
    templating::render(text, Mode::Raw, &|p| ctx.resolve(p))
}

/// Python `_evaluate_condition`: no condition runs; an error runs (fail open).
fn condition_holds(step: &FlowStep, ctx: &VarCtx) -> bool {
    match step.condition.as_deref().filter(|c| !c.is_empty()) {
        None => true,
        Some(text) => cond::eval(&render_raw(text, ctx).text),
    }
}

/// Python `_resolve_step_variables`: the base variables plus every input mapping that renders
/// fully (any unresolved placeholder skips that input); an optional parser regex applies to
/// the rendered text.
fn step_variables(step: &FlowStep, ctx: &VarCtx) -> Map<String, Value> {
    let mut vars = ctx.vars.clone();
    let run_cmd = |cmd: &str, stdin: &str| -> Result<String> {
        let r = spawn::run_sync(cmd, Some(stdin), None, Duration::from_secs(60))?;
        if r.exit_code == Some(0) { Ok(r.stdout) } else { Err(anyhow!(r.stderr)) }
    };
    for (name, mapping) in step.input_mapping.as_object().into_iter().flatten() {
        let (source, parser) = match mapping {
            Value::String(s) => (s.as_str(), None),
            Value::Object(o) => (o.get("source").and_then(Value::as_str).unwrap_or(""), o.get("parser").and_then(Value::as_str)),
            _ => continue,
        };
        let rendered = render_raw(source, ctx);
        if !rendered.unresolved.is_empty() {
            continue;
        }
        let mut value = Value::String(rendered.text.clone());
        if let Some(pattern) = parser.filter(|p| !p.is_empty())
            && !rendered.text.is_empty()
            && let Some(found) = output::extract(&rendered.text, &json!({"result": pattern}), &run_cmd).into_iter().find(|e| e.key == "result")
        {
            value = found.value;
        }
        vars.insert(name.clone(), value);
    }
    vars
}

// ---------------------------------------------------------------------- targets

/// Live, non-excluded hosts with an ip, optionally of one AD domain name.
fn project_ips(c: &Connection, project_id: i64, domain: Option<&str>) -> Result<Vec<String>> {
    let rows = c
        .prepare(
            "SELECT ip_address FROM hosts
             WHERE project_id = ?1 AND ip_address IS NOT NULL AND ip_address != '' AND deleted_at IS NULL AND excluded = 0
               AND (?2 IS NULL OR json_extract(extra_data, '$.domain') = ?2)
             ORDER BY id LIMIT ?3",
        )?
        .query_map(params![project_id, domain, HOST_LIMIT], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Live, non-excluded hosts carrying any of `tags`.
fn tagged_ips(c: &Connection, project_id: i64, tags: &Value) -> Result<Vec<String>> {
    let rows = c
        .prepare(
            "SELECT ip_address FROM hosts
             WHERE project_id = ?1 AND ip_address IS NOT NULL AND ip_address != '' AND deleted_at IS NULL AND excluded = 0
               AND EXISTS (SELECT 1 FROM json_each(hosts.tags) WHERE json_each.value IN (SELECT value FROM json_each(?2)))
             ORDER BY id LIMIT ?3",
        )?
        .query_map(params![project_id, tags.to_string(), HOST_LIMIT], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Python `_resolve_step_targets`: the host a step runs against and the variables it adds.
/// `step_vars` is the step's own resolution, so a mapping of `target`/`targets` that rendered
/// to something wins over the mode.
fn step_targets(c: &Connection, step: &FlowStep, flow: &Flow, run: &FlowExecution, step_vars: &Map<String, Value>) -> Result<(Option<i64>, Map<String, Value>)> {
    let mut extra = Map::new();
    let mapped = |key: &str| step.input_mapping.get(key).is_some() && step_vars.get(key).is_some_and(|v| !is_unset(v));
    if mapped("targets") || mapped("target") {
        return Ok((if step.target_mode == TargetMode::Single { run.host_id } else { None }, extra));
    }
    let inherit = |extra: &mut Map<String, Value>| {
        inject_targets(extra, run.target.as_deref(), &run_targets(run));
        run.host_id
    };
    let host = match (step.target_mode, flow.project_id) {
        (TargetMode::Single, _) => run.host_id,
        (TargetMode::All, Some(project)) => {
            // A domain flow only fans out to hosts of its domain (when the domain still exists).
            let domain = flows::ad_domain_name(c, flow)?;
            let ips = project_ips(c, project, domain.as_deref())?;
            if let Some(first) = ips.first() {
                extra.insert("target".into(), json!(first));
                extra.insert("targets".into(), json!(ips));
            }
            None
        }
        (TargetMode::Filtered, Some(project)) => {
            let tags = step.target_filter.get("tags").filter(|t| t.as_array().is_some_and(|a| !a.is_empty()));
            if let Some(tags) = tags {
                let ips = tagged_ips(c, project, tags)?;
                if let Some(first) = ips.first() {
                    extra.insert("target".into(), json!(first));
                    extra.insert("targets".into(), json!(ips));
                }
            }
            None
        }
        _ => inherit(&mut extra),
    };
    Ok((host, extra))
}

// ---------------------------------------------------------------------- scheduling

/// A step ready to run.
struct Planned {
    item_id: i64,
    host_id: Option<i64>,
    variables: Map<String, Value>,
    timeout_override: Option<i64>,
}

/// The rows a stage would create: disabled items and false conditions are left out.
fn plan_stage(c: &Connection, flow: &FlowFull, run: &FlowExecution, stage: i64, ctx: &VarCtx, generation: i64) -> Result<Vec<Planned>> {
    let mut out = Vec::new();
    for (step, item) in flow.steps.iter().filter(|(s, _)| s.order_index == stage) {
        if !item.enabled {
            continue;
        }
        let mut vars = step_variables(step, ctx);
        vars.insert("flow_id".into(), json!(flow.flow.id));
        if let Some(p) = flow.flow.project_id {
            vars.insert("project_id".into(), json!(p));
        }
        if !condition_holds(step, ctx) {
            continue;
        }
        let (host_id, extra) = step_targets(c, step, &flow.flow, run, &vars)?;
        vars.extend(extra);
        vars.insert(GENERATION_KEY.into(), json!(generation));
        out.push(Planned { item_id: step.checklist_item_id, host_id, variables: vars, timeout_override: step.timeout_override });
    }
    Ok(out)
}

/// Refuses a stage whose rows could not all be created (an item/host already active, or the
/// same item twice in the stage), so nothing is half scheduled.
fn check_free(c: &Connection, planned: &[Planned]) -> Result<()> {
    let mut seen = HashSet::new();
    for p in planned {
        if !seen.insert((p.item_id, p.host_id)) {
            bail!("Execution already active for item/host scope: item {} appears twice in the stage", p.item_id);
        }
        let active: Option<i64> = c
            .query_row(
                "SELECT id FROM executions WHERE item_id = ?1 AND host_id IS ?2 AND status IN ('pending', 'running')
                 AND deleted_at IS NULL LIMIT 1",
                params![p.item_id, p.host_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = active {
            return Err(AlreadyActive(id).into());
        }
    }
    Ok(())
}

/// Creates the rows and starts them. The caller holds the run lock, so no event of a row
/// started here is handled before the whole stage exists. A refused row cancels the ones
/// already started (checked beforehand, so this is a race only).
fn launch_stage(engine: &Arc<Engine>, run_id: &str, stage: i64, planned: Vec<Planned>) -> Result<usize> {
    let mut started = Vec::new();
    for p in planned {
        let req = ExecRequest {
            item_id: p.item_id,
            host_id: p.host_id,
            variables: p.variables,
            stdin: None,
            flow_execution_id: Some(run_id.to_string()),
            flow_step_index: Some(stage),
            timeout_override: p.timeout_override,
            command_override: None,
        };
        match engine.start(req) {
            Ok(id) => started.push(id),
            Err(e) => {
                started.iter().for_each(|id| {
                    let _ = engine.cancel(*id);
                });
                return Err(e);
            }
        }
    }
    Ok(started.len())
}

fn run_stage(engine: &Arc<Engine>, c: &Connection, flow: &FlowFull, run: &FlowExecution, stage: i64, ctx: &VarCtx, generation: i64) -> Result<usize> {
    let planned = plan_stage(c, flow, run, stage, ctx, generation)?;
    check_free(c, &planned)?;
    launch_stage(engine, &run.id, stage, planned)
}

fn scheduling_failed(engine: &Arc<Engine>, c: &Connection, run_id: &str, stage: i64, e: &anyhow::Error) -> Result<()> {
    finalize(engine, c, run_id, FlowStatus::Failed, Some(&format!("Stage {stage} scheduling failed: {e:#}")))
}

/// Schedules the stages after `cursor` (Python `_advance_from_cursor`): the lowest greater
/// stage, skipping stages in which nothing ran; nothing left completes the run. A stage that
/// already has rows is left alone.
fn advance(engine: &Arc<Engine>, c: &Connection, flow: &FlowFull, run: &FlowExecution, mut cursor: i64, ctx: &VarCtx, generation: i64) -> Result<()> {
    loop {
        let Some(next) = flow.steps.iter().map(|(s, _)| s.order_index).filter(|i| *i > cursor).min() else {
            return finalize(engine, c, &run.id, FlowStatus::Completed, None);
        };
        let exists: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM executions WHERE flow_execution_id = ?1 AND flow_step_index = ?2)",
            params![run.id, next],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(());
        }
        match run_stage(engine, c, flow, run, next, ctx, generation) {
            Ok(0) => cursor = next,
            Ok(_) => return Ok(()),
            Err(e) => return scheduling_failed(engine, c, &run.id, next, &e),
        }
    }
}

/// Ends the run (no-op when it already ended) and tells the UI.
fn finalize(engine: &Arc<Engine>, c: &Connection, id: &str, status: FlowStatus, error: Option<&str>) -> Result<()> {
    let n = c.execute(
        &format!(
            "UPDATE flow_executions SET status = ?1, completed_at = {NOW}, error = COALESCE(?2, error)
             WHERE id = ?3 AND status IN ('pending', 'running', 'paused')"
        ),
        params![status, error, id],
    )?;
    if n == 0 {
        return Ok(());
    }
    let flow_execution_id = id.to_string();
    engine.emit(match status {
        FlowStatus::Completed => Event::FlowCompleted { flow_execution_id },
        FlowStatus::Cancelled => Event::FlowFailed { flow_execution_id, error: error.unwrap_or("A step was cancelled.").to_string() },
        _ => Event::FlowFailed { flow_execution_id, error: error.unwrap_or("Flow failed.").to_string() },
    });
    Ok(())
}

/// The heart of the engine (Python `_schedule_next_steps_locked`): a step of `stage` ended.
/// Called with the run lock held.
fn evaluate_stage(engine: &Arc<Engine>, c: &Connection, run_id: &str, stage: i64) -> Result<()> {
    let Some(run) = load_run(c, run_id)? else { return Ok(()) };
    // Terminal guard: a late event never resurrects a paused, ended or cancelled run.
    if run.status != FlowStatus::Running {
        return Ok(());
    }
    let rows = load_rows(c, run_id)?;
    // Only the newest stage is open: an event of an earlier one (a row the pause cancelled and
    // that ended late, a stage already decided) changes nothing.
    if rows.iter().filter_map(|r| r.stage).max() != Some(stage) {
        return Ok(());
    }
    let live = live_stage(&rows, stage);
    if live.is_empty() || live.iter().any(|r| !r.status.is_terminal()) {
        return Ok(());
    }
    if live.iter().any(|r| r.status == ExecStatus::Cancelled) {
        return finalize(engine, c, run_id, FlowStatus::Cancelled, None);
    }
    let flow = flows::get(c, run.flow_id)?;
    let failed: Vec<&&StepRow> = live.iter().filter(|r| matches!(r.status, ExecStatus::Failed | ExecStatus::Timeout)).collect();
    if !failed.is_empty() {
        // The policy of the step that failed; the most severe one wins.
        let policies: Vec<OnFailure> = failed
            .iter()
            .map(|r| {
                flow.steps
                    .iter()
                    .find(|(s, _)| s.order_index == stage && s.checklist_item_id == r.item_id)
                    .map_or(OnFailure::Stop, |(s, _)| s.on_failure)
            })
            .collect();
        if policies.contains(&OnFailure::Stop) {
            return finalize(engine, c, run_id, FlowStatus::Failed, Some(&format!("Step {stage} failed (on_failure=stop)")));
        }
        if policies.contains(&OnFailure::SkipRemaining) {
            let error = format!("Ended early at step {stage} (skip_remaining after failure)");
            return finalize(engine, c, run_id, FlowStatus::Completed, Some(&error));
        }
    }
    let mut ctx = make_ctx(c, &flow.flow, &run, &rows)?;
    // The batch parent of the stage that just ended offers its children's values as plain lists.
    for r in live.iter().filter(|r| r.is_batch_parent()) {
        let agg = aggregate_children(c, r.id)?;
        if !agg.is_empty() {
            ctx.stage_outputs.insert(stage, agg);
        }
    }
    advance(engine, c, &flow, &run, stage, &ctx, current_generation(&rows))
}

// ---------------------------------------------------------------------- start

/// Starts a run and returns its id. The first stage's rows exist (and run) when this returns.
pub async fn start(engine: &Arc<Engine>, flow_id: i64, s: FlowStart) -> Result<String> {
    let engine = Arc::clone(engine);
    blocking(move || start_blocking(&engine, flow_id, s)).await
}

fn start_blocking(engine: &Arc<Engine>, flow_id: i64, s: FlowStart) -> Result<String> {
    let c = engine.conn()?;
    let known: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM flows WHERE id = ?1)", [flow_id], |r| r.get(0))?;
    if !known {
        bail!("Flow {flow_id} not found");
    }
    let flow = flows::get(&c, flow_id)?;
    let (target, targets) = resolve_targets(&c, &flow.flow, &s)?;
    let run_id: String = c.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    locked(&c, &run_id, |c| {
        let insert = |c: &Connection, status: FlowStatus| -> Result<()> {
            c.execute(
                &format!(
                    "INSERT INTO flow_executions (id, flow_id, status, variables, target, targets, host_id, started_at, completed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, {NOW}, CASE WHEN ?3 = 'completed' THEN {NOW} END)"
                ),
                params![run_id, flow_id, status, Value::Object(s.variables.clone()).to_string(), target, json!(targets).to_string(), s.host_id],
            )?;
            Ok(())
        };
        let Some(first) = flow.steps.iter().map(|(st, _)| st.order_index).min() else {
            insert(c, FlowStatus::Completed)?;
            return Ok(());
        };

        // Planning may run `cmd:` parsers, so it happens before the transaction: a slow
        // extractor must not hold the write lock.
        let run = FlowExecution {
            id: run_id.clone(),
            flow_id,
            status: FlowStatus::Running,
            variables: Value::Object(s.variables.clone()),
            target: target.clone(),
            targets: json!(targets),
            host_id: s.host_id,
            started_at: None,
            completed_at: None,
            created_at: String::new(),
            error: None,
            paused_at_step: None,
        };
        let ctx = make_ctx(c, &flow.flow, &run, &[])?;
        let planned = plan_stage(c, &flow, &run, first, &ctx, 1)?;
        // One transaction: superseded rows are cancelled, the first stage is checked and the run
        // row is written, or nothing is (no ghost run when an item is already active).
        let superseded = in_transaction(c, || {
            let superseded = cancel_superseded(c, &flow, first, s.host_id)?;
            insert(c, FlowStatus::Running)?;
            check_free(c, &planned)?;
            Ok(superseded)
        })?;
        // Their processes stop too (a row nobody runs is ignored).
        announce_cancelled(engine, c, &superseded);
        match launch_stage(engine, &run_id, first, planned) {
            Ok(0) => {
                // Nothing ran in the first stage, so no event will advance the run.
                advance(engine, c, &flow, &run, first, &ctx, 1)
            }
            Ok(_) => Ok(()),
            Err(e) => scheduling_failed(engine, c, &run_id, first, &e),
        }
    })?;
    Ok(run_id)
}

/// The run's `target` and merged `targets` (Python start_flow): auto-resolved when nothing was
/// given, `target` first, excluded hosts removed.
fn resolve_targets(c: &Connection, flow: &Flow, s: &FlowStart) -> Result<(Option<String>, Vec<String>)> {
    let mut target = s.target.clone().filter(|t| !t.is_empty());
    let mut targets = s.targets.clone();
    if targets.is_empty()
        && target.is_none()
        && s.host_id.is_none()
        && let Some(project) = flow.project_id
    {
        targets = match flow.ad_domain_id {
            None => project_ips(c, project, None)?,
            // A domain flow only gets the hosts of its domain; a vanished domain gets none.
            Some(_) => match flows::ad_domain_name(c, flow)? {
                Some(name) => project_ips(c, project, Some(&name))?,
                None => Vec::new(),
            },
        };
    }
    if let Some(t) = &target
        && !targets.contains(t)
    {
        targets.insert(0, t.clone());
    }
    if let Some(project) = flow.project_id {
        let excluded: HashSet<String> = crate::hosts::excluded_targets(c, project)?.into_iter().collect();
        targets.retain(|t| !excluded.contains(t));
        if target.as_ref().is_some_and(|t| excluded.contains(t)) {
            target = targets.first().cloned();
        }
    }
    if let Some(h) = s.host_id {
        let excluded: Option<bool> = c.query_row("SELECT excluded FROM hosts WHERE id = ?1", [h], |r| r.get(0)).optional()?;
        if excluded == Some(true) {
            bail!("Flow host is excluded from scope");
        }
    }
    Ok((target, targets))
}

/// Cancels the pending/running rows that earlier runs of this flow left on the first stage's
/// items (same host scope). Other flows' and manual rows stay. The earlier runs end themselves
/// when they see the cancelled row. Returns the cancelled ids for their events.
fn cancel_superseded(c: &Connection, flow: &FlowFull, first: i64, host_id: Option<i64>) -> Result<Vec<i64>> {
    let mut cancelled = Vec::new();
    for (step, _) in flow.steps.iter().filter(|(s, _)| s.order_index == first) {
        let ids: Vec<i64> = c
            .prepare(
                "SELECT id FROM executions
                 WHERE item_id = ?1 AND status IN ('pending', 'running') AND host_id IS ?3
                   AND flow_execution_id IN (SELECT id FROM flow_executions WHERE flow_id = ?2)",
            )?
            .query_map(params![step.checklist_item_id, flow.flow.id, host_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in ids {
            c.execute(
                &format!(
                    "UPDATE executions SET status = 'cancelled', completed_at = {NOW}, updated_at = {NOW},
                       stderr = COALESCE(stderr, '') || char(10) || '[Auto-cancelled] Superseded by new flow execution.'
                     WHERE id = ?1"
                ),
                [id],
            )?;
            cancelled.push(id);
        }
    }
    Ok(cancelled)
}

// ---------------------------------------------------------------------- pause, resume, cancel

/// Marks the run's pending/running rows cancelled, newest stage first. `note` is appended to
/// stderr, or replaces it when `replace`.
fn cancel_active_rows(c: &Connection, run_id: &str, note: &str, replace: bool) -> Result<Vec<(i64, Option<i64>)>> {
    let active: Vec<(i64, Option<i64>)> = c
        .prepare(
            "SELECT id, flow_step_index FROM executions WHERE flow_execution_id = ?1 AND status IN ('pending', 'running')
             ORDER BY flow_step_index DESC, id DESC",
        )?
        .query_map([run_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let set = if replace { "?2" } else { "COALESCE(stderr, '') || ?2" };
    for (id, _) in &active {
        c.execute(
            &format!("UPDATE executions SET status = 'cancelled', stderr = {set}, completed_at = {NOW}, updated_at = {NOW} WHERE id = ?1"),
            params![id, note],
        )?;
    }
    Ok(active)
}

/// After the commit: stop the live processes of the cancelled rows and tell the UI. A row that
/// cannot be announced is logged; the others are still handled.
fn announce_cancelled(engine: &Arc<Engine>, c: &Connection, ids: &[i64]) {
    for id in ids {
        // A row nobody runs (never started, or already ended) is not an error.
        let _ = engine.cancel(*id);
        match status_event(c, *id, ExecStatus::Cancelled) {
            Ok(ev) => engine.emit(ev),
            Err(e) => eprintln!("[flow] cannot announce cancelled execution {id}: {e:#}"),
        }
    }
}

fn require_run(c: &Connection, id: &str) -> Result<FlowExecution> {
    load_run(c, id)?.ok_or_else(|| anyhow!("Flow execution not found"))
}

/// Runs `f` in one write transaction on the run's rows; rolls back on error.
fn in_transaction<T>(c: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    db::atomic(c, "flow_tx", f)
}

/// Pauses a running run: its active rows are cancelled and the run records the stage to
/// re-run on resume. Paused between stages (nothing active) the newest stage is recorded, so
/// resume continues from it (F2).
pub fn pause(engine: &Arc<Engine>, id: &str) -> Result<()> {
    let c = engine.conn()?;
    let cancelled = locked(&c, id, |c| {
        let run = require_run(c, id)?;
        if run.status != FlowStatus::Running {
            bail!("Cannot pause flow in '{}' state", run.status);
        }
        in_transaction(c, || {
            let active = cancel_active_rows(c, id, "\n[Paused] Flow execution paused by user.", false)?;
            let stage = match active.iter().find_map(|(_, stage)| *stage) {
                Some(s) => Some(s),
                None => c.query_row("SELECT MAX(flow_step_index) FROM executions WHERE flow_execution_id = ?1", [id], |r| r.get(0))?,
            };
            c.execute("UPDATE flow_executions SET status = 'paused', paused_at_step = ?1 WHERE id = ?2", params![stage, id])?;
            Ok(active.into_iter().map(|(id, _)| id).collect::<Vec<_>>())
        })
    })?;
    announce_cancelled(engine, &c, &cancelled);
    Ok(())
}

/// Stops a pending, running or paused run: active rows are cancelled, the run is cancelled.
/// No flow event is sent.
pub fn cancel(engine: &Arc<Engine>, id: &str) -> Result<()> {
    let c = engine.conn()?;
    let cancelled = locked(&c, id, |c| {
        let run = require_run(c, id)?;
        if !matches!(run.status, FlowStatus::Pending | FlowStatus::Running | FlowStatus::Paused) {
            bail!("Cannot stop flow in '{}' state", run.status);
        }
        in_transaction(c, || {
            let active = cancel_active_rows(c, id, "Flow execution stopped by user.", true)?;
            c.execute(&format!("UPDATE flow_executions SET status = 'cancelled', completed_at = {NOW} WHERE id = ?1"), [id])?;
            Ok(active.into_iter().map(|(id, _)| id).collect::<Vec<_>>())
        })
    })?;
    announce_cancelled(engine, &c, &cancelled);
    Ok(())
}

/// Resumes a paused run. If the pause cancelled rows of its stage, every step of that stage runs
/// again as a new generation (their conditions and mappings are evaluated again; an all-skipped
/// stage moves on). If the stage had ended (paused between stages) it is evaluated as if its
/// last event had just arrived.
pub async fn resume(engine: &Arc<Engine>, id: &str) -> Result<()> {
    let (engine, id) = (Arc::clone(engine), id.to_string());
    blocking(move || resume_blocking(&engine, &id)).await
}

fn resume_blocking(engine: &Arc<Engine>, id: &str) -> Result<()> {
    let c = engine.conn()?;
    locked(&c, id, |c| {
        let mut run = require_run(c, id)?;
        if run.status != FlowStatus::Paused {
            bail!("Cannot resume flow in '{}' state", run.status);
        }
        let Some(stage) = run.paused_at_step else { bail!("No paused step recorded") };
        let flow = flows::get(c, run.flow_id)?;
        if !flow.steps.iter().any(|(s, _)| s.order_index == stage) {
            bail!("Paused step no longer exists in flow");
        }
        let rows = load_rows(c, id)?;
        let interrupted = live_stage(&rows, stage).iter().any(|r| r.status == ExecStatus::Cancelled);
        c.execute("UPDATE flow_executions SET status = 'running', paused_at_step = NULL WHERE id = ?1", [id])?;
        if !interrupted {
            return evaluate_stage(engine, c, id, stage);
        }
        run.status = FlowStatus::Running;
        run.paused_at_step = None;
        let generation = current_generation(&rows) + 1;
        let ctx = make_ctx(c, &flow.flow, &run, &rows)?;
        match run_stage(engine, c, &flow, &run, stage, &ctx, generation) {
            Ok(0) => advance(engine, c, &flow, &run, stage, &ctx, generation),
            Ok(_) => Ok(()),
            Err(e) => {
                scheduling_failed(engine, c, id, stage, &e)?;
                Err(e.context(format!("Stage {stage} scheduling failed")))
            }
        }
    })
}

// ---------------------------------------------------------------------- run status (viewer)

/// Children of a batch step: how many ended and how many of those succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchProgress {
    pub total: i64,
    pub completed: i64,
    pub successful: i64,
}

/// The newest row of one step in a run (`None` fields when the step has not run, e.g. its
/// condition was false).
#[derive(Debug, Clone, PartialEq)]
pub struct StepStatus {
    pub step_id: i64,
    pub order_index: i64,
    pub item_id: i64,
    pub status: Option<ExecStatus>,
    pub execution_id: Option<i64>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub exit_code: Option<i64>,
    pub batch: Option<BatchProgress>,
}

#[derive(Debug, Clone)]
pub struct RunStatus {
    pub run: FlowExecution,
    /// One entry per step of the flow, in stage then id order.
    pub steps: Vec<StepStatus>,
}

/// A run with the status of each of its steps (F28): steps of one stage each get their own.
/// A step is matched to its rows by stage and item.
pub fn run_status(c: &Connection, flow_execution_id: &str) -> Result<RunStatus> {
    let run = require_run(c, flow_execution_id)?;
    let rows = load_rows(c, flow_execution_id)?;
    let flow = flows::get(c, run.flow_id)?;
    let mut steps = Vec::new();
    for (step, _) in &flow.steps {
        let row = rows.iter().rev().find(|r| r.stage == Some(step.order_index) && r.item_id == step.checklist_item_id && !r.is_child());
        let batch = match row.filter(|r| r.is_batch_parent()) {
            Some(r) => {
                let (completed, successful): (i64, i64) = c.query_row(
                    "SELECT COALESCE(SUM(status IN ('completed', 'failed', 'timeout', 'cancelled')), 0), COALESCE(SUM(status = 'completed'), 0)
                     FROM executions WHERE json_extract(variables_used, '$.parent_execution_id') = ?1 AND deleted_at IS NULL",
                    [r.id],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )?;
                Some(BatchProgress { total: r.used.get("target_count").and_then(Value::as_i64).unwrap_or(0), completed, successful })
            }
            None => None,
        };
        steps.push(StepStatus {
            step_id: step.id,
            order_index: step.order_index,
            item_id: step.checklist_item_id,
            status: row.map(|r| r.status),
            execution_id: row.map(|r| r.id),
            started_at: row.and_then(|r| r.started_at.clone()),
            completed_at: row.and_then(|r| r.completed_at.clone()),
            exit_code: row.and_then(|r| r.exit_code),
            batch,
        });
    }
    Ok(RunStatus { run, steps })
}

/// (step id, status) per step of the flow; `None` for a step that has not run.
pub fn step_statuses(c: &Connection, id: &str) -> Result<Vec<(i64, Option<ExecStatus>)>> {
    Ok(run_status(c, id)?.steps.into_iter().map(|s| (s.step_id, s.status)).collect())
}

/// The newest 50 runs of a flow, newest first (F25: ties go to the later insert).
pub fn list_runs(c: &Connection, flow_id: i64) -> Result<Vec<FlowExecution>> {
    let mut st = c.prepare("SELECT * FROM flow_executions WHERE flow_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 50")?;
    Ok(st.query_map([flow_id], FlowExecution::from_row)?.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    /// A row that cannot be announced (it is gone) does not stop the others.
    #[tokio::test]
    async fn announce_continues_after_an_error() {
        let root = std::env::temp_dir().join(format!("rustabars-flow-announce-{}", std::process::id()));
        let paths = crate::db::Paths::under(&root);
        paths.ensure().unwrap();
        let c = db::open(&paths.db_file()).unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'true')", []).unwrap();
        c.execute("INSERT INTO executions (item_id, status, command) VALUES (1, 'cancelled', 'x')", []).unwrap();
        let bus = crate::events::bus();
        let mut rx = bus.subscribe();
        let engine = Engine::new(paths, bus);

        announce_cancelled(&engine, &c, &[999, 1]);
        let ev = rx.try_recv().unwrap();
        assert!(matches!(ev, Event::ExecutionStatus { execution_id: 1, status: ExecStatus::Cancelled, .. }), "{ev:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A write lock held by someone else for a moment (busy with no timeout left) must not end the
    /// run as failed: the stage is evaluated again.
    #[test]
    fn transient_busy_does_not_fail_the_run() {
        let root = std::env::temp_dir().join(format!("rustabars-flow-busy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = crate::db::Paths::under(&root);
        paths.ensure().unwrap();
        let c = db::open(&paths.db_file()).unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'true')", []).unwrap();
        c.execute("INSERT INTO flows (project_id, name) VALUES (1, 'F')", []).unwrap();
        c.execute("INSERT INTO flow_steps (flow_id, checklist_item_id, order_index) VALUES (1, 1, 0)", []).unwrap();
        c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES ('run', 1, 'running')", []).unwrap();
        c.execute(
            "INSERT INTO executions (item_id, status, command, flow_execution_id, flow_step_index) VALUES (1, 'completed', 'x', 'run', 0)",
            [],
        )
        .unwrap();
        let engine = Engine::new(paths.clone(), crate::events::bus());
        c.busy_timeout(std::time::Duration::ZERO).unwrap();

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let file = paths.db_file();
        let holder = std::thread::spawn(move || {
            let other = db::open(&file).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(250));
            other.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();
        evaluate_or_fail(&engine, &c, "run", 0).unwrap();
        holder.join().unwrap();

        let (status, error): (String, Option<String>) =
            c.query_row("SELECT status, error FROM flow_executions WHERE id = 'run'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((status.as_str(), error), ("completed", None));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A run's lock is dropped once the run is over, so locks do not pile up.
    #[test]
    fn lock_is_released_when_the_run_ends() {
        let c = db::open_memory().unwrap();
        c.execute("INSERT INTO flows (name) VALUES ('f')", []).unwrap();
        c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES ('live', 1, 'running'), ('done', 1, 'completed')", []).unwrap();
        locked(&c, "live", |_| Ok(())).unwrap();
        locked(&c, "done", |_| Ok(())).unwrap();
        locked(&c, "gone", |_| Ok(())).unwrap();
        let locks = LOCKS.lock().unwrap();
        assert!(locks.contains_key("live"));
        assert!(!locks.contains_key("done") && !locks.contains_key("gone"));
    }
}
