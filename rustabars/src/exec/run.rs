//! Single-run execution lifecycle (port of `core/orchestrator.py`, single runs only).
//!
//! One run goes through these phases, every database write committed before the event that
//! describes it is sent:
//!
//! 1. [`create_record`]: duplicate guard, version, PENDING row, `Pending` event.
//! 2. `setup` (blocking): preflight and scope (F13), variable resolution, temp files, render.
//!    Refusals and unresolved placeholders end the run here. Otherwise RUNNING is committed.
//! 3. The command runs under the global semaphore. No transaction is open while it runs.
//! 4. `finalize` (blocking): terminal status first, then parse, output rows and variable
//!    injection, discovery, findings, template-to-project sync, each guarded on its own.
//!
//! Batch fan-out (several targets, no `targets`) is delegated to [`batch::fan_out`].

use crate::db::{self, Paths};
use crate::events::{Bus, Event};
use crate::exec::batch;
use crate::exec::spawn::{self, SpawnResult, SpawnSpec};
use crate::model::{Alert, ChecklistGroup, ChecklistItem, ExecStatus, Project};
use crate::parse::output::{self, Extracted};
use crate::pycompat::{json_dumps, py_str, split_ws};
use crate::variables::{self, VarCtx, is_unset};
use crate::{discovery, findings, hosts, projects};
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

/// Runs that may use a process at the same time (Python `MAX_CONCURRENT_TASKS`).
const MAX_CONCURRENT: usize = 10;
const DEFAULT_TIMEOUT_SECS: i64 = 3600;
const EXTRACTOR_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const NOW: &str = "strftime('%Y-%m-%d %H:%M:%f','now')";
const SHUTTING_DOWN: &str = "The application is shutting down; nothing new is started.";
const CANCELLED_MSG: &str = "[Cancelled] Execution cancelled by user.";

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub item_id: i64,
    pub host_id: Option<i64>,
    pub variables: Map<String, Value>,
    pub stdin: Option<String>,
    pub flow_execution_id: Option<String>,
    pub flow_step_index: Option<i64>,
    /// Seconds; replaces the item's timeout (flow step override).
    pub timeout_override: Option<i64>,
    /// Runs this command instead of the item's template (host script scans, custom commands).
    /// An empty string counts as unset.
    pub command_override: Option<String>,
}

impl ExecRequest {
    fn template<'a>(&'a self, item: &'a ChecklistItem) -> &'a str {
        self.command_override.as_deref().filter(|s| !s.is_empty()).unwrap_or(&item.command_template)
    }
}

/// The checklist item of a run does not exist.
#[derive(Debug)]
pub struct NotFound(pub i64);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Checklist item {} not found", self.0)
    }
}

impl std::error::Error for NotFound {}

/// Another run of the same item and host is pending or running.
#[derive(Debug)]
pub struct AlreadyActive(pub i64);

impl std::fmt::Display for AlreadyActive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Execution already active for item/host scope: {}", self.0)
    }
}

impl std::error::Error for AlreadyActive {}

pub struct Engine {
    pub paths: Paths,
    pub bus: Bus,
    handle: Handle,
    /// Only when created outside a runtime (the GUI): runs then live on this one.
    _rt: Option<tokio::runtime::Runtime>,
    sem: Arc<Semaphore>,
    /// Cancel flag of every live run, by execution id.
    running: Mutex<HashMap<i64, watch::Sender<bool>>>,
    /// Set by `shutdown`: nothing new is launched afterwards.
    shutting_down: AtomicBool,
    /// Outputs of earlier items of a sequential bulk call, by execution id, for `{id.key}` only.
    /// Kept in memory like Python's `execution_outputs`; never stored or used as variables.
    bulk_outputs: Mutex<HashMap<i64, Map<String, Value>>>,
}

impl Engine {
    pub fn new(paths: Paths, bus: Bus) -> Arc<Engine> {
        let (handle, rt) = match Handle::try_current() {
            Ok(h) => (h, None),
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("engine runtime");
                (rt.handle().clone(), Some(rt))
            }
        };
        Arc::new(Engine {
            paths,
            bus,
            handle,
            _rt: rt,
            sem: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            running: Mutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            bulk_outputs: Mutex::new(HashMap::new()),
        })
    }

    pub fn conn(&self) -> Result<Connection> {
        db::open(&self.paths.db_file())
    }

    pub(crate) fn emit(&self, ev: Event) {
        // No receiver is not an error.
        let _ = self.bus.send(ev);
    }

    fn emit_all(&self, events: Vec<Event>) {
        events.into_iter().for_each(|e| self.emit(e));
    }

    /// Creates the pending row and runs it in the background. Returns the execution id.
    pub fn start(self: &Arc<Self>, req: ExecRequest) -> Result<i64> {
        Ok(self.launch(req, None)?.0)
    }

    /// Creates the row, runs it and returns once it is terminal.
    pub async fn execute(self: &Arc<Self>, req: ExecRequest) -> Result<i64> {
        let (id, task) = self.launch(req, None)?;
        task.await.map_err(|e| anyhow!("run task failed: {e}"))?;
        Ok(id)
    }

    /// `exclude` is the batch parent when launching one of its children.
    pub(crate) fn launch(self: &Arc<Self>, req: ExecRequest, exclude: Option<i64>) -> Result<(i64, JoinHandle<()>)> {
        if self.shutting_down.load(Ordering::SeqCst) {
            bail!(SHUTTING_DOWN);
        }
        let c = self.conn()?;
        let id = db::retry_busy(|| create_record(&c, &req, exclude))?;
        let ev = status_event(&c, id, ExecStatus::Pending)?;
        let (tx, rx) = watch::channel(false);
        {
            // Checked under the registry lock: `shutdown` sets the flag before it walks the
            // registry, so a run is either seen by it or refused here.
            let mut running = self.running.lock().expect("registry");
            if self.shutting_down.load(Ordering::SeqCst) {
                drop(running);
                fail_row(&c, id, SHUTTING_DOWN)?;
                bail!(SHUTTING_DOWN);
            }
            running.insert(id, tx);
        }
        self.emit(ev);
        let engine = Arc::clone(self);
        let task = self.handle.spawn(async move { engine.run_task(id, req, rx).await });
        Ok((id, task))
    }

    /// Makes `{id.key}` resolve to `outputs` for runs that start from now on.
    pub(crate) fn set_bulk_output(&self, id: i64, outputs: Map<String, Value>) {
        self.bulk_outputs.lock().expect("bulk outputs").insert(id, outputs);
    }

    /// Ids of the runs that are live (pending, queued or running in this process), ascending.
    pub fn running_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.running.lock().expect("registry").keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn clear_bulk_output(&self, id: i64) {
        self.bulk_outputs.lock().expect("bulk outputs").remove(&id);
    }

    /// The cancel flag of a live run, to watch it from outside the run task.
    pub(crate) fn cancel_receiver(&self, id: i64) -> Option<watch::Receiver<bool>> {
        self.running.lock().expect("registry").get(&id).map(|tx| tx.subscribe())
    }

    /// Sets the cancel flag of a live run. False when nobody is running it.
    pub(crate) fn flag_live(&self, id: i64) -> bool {
        match self.running.lock().expect("registry").get(&id) {
            Some(tx) => {
                tx.send_replace(true);
                true
            }
            None => false,
        }
    }

    /// Asks a live run to stop (SIGTERM, then SIGKILL; the run finalizes as cancelled).
    /// A row nobody is running (left behind by a crash) is cancelled directly.
    pub fn cancel(&self, execution_id: i64) -> Result<()> {
        if let Some(tx) = self.running.lock().expect("registry").get(&execution_id) {
            tx.send_replace(true);
            return Ok(());
        }
        let c = self.conn()?;
        let n = c.execute(
            &format!(
                "UPDATE executions SET status = 'cancelled', stderr = COALESCE(stderr, '') || char(10) || 'Cancelled (stale execution).',
                   completed_at = {NOW}, updated_at = {NOW}
                 WHERE id = ?1 AND status IN ('pending', 'running')"
            ),
            [execution_id],
        )?;
        if n == 0 {
            bail!("Execution not running");
        }
        self.emit(status_event(&c, execution_id, ExecStatus::Cancelled)?);
        Ok(())
    }

    /// Cancels every running process and waits (a few seconds at most) for them to finalize.
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        for tx in self.running.lock().expect("registry").values() {
            tx.send_replace(true);
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && !self.running.lock().expect("registry").is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // ------------------------------------------------------------------ the run task

    async fn run_task(self: Arc<Self>, id: i64, req: ExecRequest, rx: watch::Receiver<bool>) {
        let _guard = RunGuard { engine: Arc::clone(&self), id };
        let engine = Arc::clone(&self);
        self.supervise(id, async move { engine.drive(id, &req, rx).await }).await;
    }

    /// Runs the run's future as a task of its own. Whatever goes wrong (an error, or a panic that
    /// would otherwise only end the task), the row must not stay pending or running.
    async fn supervise(&self, id: i64, run: impl std::future::Future<Output = Result<()>> + Send + 'static) {
        match tokio::spawn(run).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => self.fail_open(id, &format!("Background execution error: {e:#}")).await,
            Err(e) => self.fail_open(id, &format!("Background execution error: run task failed: {e}")).await,
        }
    }

    async fn drive(self: &Arc<Self>, id: i64, req: &ExecRequest, rx: watch::Receiver<bool>) -> Result<()> {
        let (engine, request) = (Arc::clone(self), req.clone());
        let extra = self.bulk_outputs.lock().expect("bulk outputs").clone();
        let setup = blocking(move || db::retry_busy(|| setup(&engine.paths, &engine.conn()?, id, &request, &extra))).await?;
        self.emit_all(setup.events);
        match setup.next {
            Next::Stop => Ok(()),
            Next::Batch { variables, targets } => {
                if let Err(e) = batch::fan_out(self, id, req, variables, targets).await {
                    self.fail_open(id, &format!("Batch execution aborted: {e:#}")).await;
                }
                Ok(())
            }
            Next::Run(plan) => self.run_plan(*plan, rx).await,
        }
    }

    async fn run_plan(self: &Arc<Self>, plan: Plan, mut rx: watch::Receiver<bool>) -> Result<()> {
        // RUNNING is already committed, so a run queued on the semaphore shows as running and
        // can still be cancelled.
        let permit = tokio::select! {
            p = Arc::clone(&self.sem).acquire_owned() => Some(p?),
            () = cancelled(&mut rx) => None,
        };
        let mut alerts: Vec<Alert> = Vec::new();
        let mut res = match permit {
            None => SpawnResult { cancelled: true, ..SpawnResult::default() },
            Some(_) => {
                let spec = SpawnSpec {
                    command: plan.command.clone(),
                    cwd: plan.cwd.clone(),
                    stdin: plan.stdin.clone(),
                    timeout: plan.timeout,
                };
                // Alert patterns are compiled once per batch of lines, not per line: a task
                // takes the stdout lines that piled up while it was busy and matches them
                // together, so alerts stay live and fast output costs few compilations.
                let (bus, id) = (self.bus.clone(), plan.id);
                let (alert_tx, alert_task) = match Some(plan.item.alert_patterns.clone()).filter(|p| !is_unset(p)) {
                    None => (None, None),
                    Some(patterns) => {
                        let (tx, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
                        let bus = bus.clone();
                        let task = tokio::spawn(async move {
                            let mut found = Vec::new();
                            while let Some(mut chunk) = lines.recv().await {
                                while let Ok(more) = lines.try_recv() {
                                    chunk.push_str(&more);
                                }
                                for alert in output::alerts(&chunk, &patterns) {
                                    let _ = bus.send(Event::Alert { execution_id: id, alert: alert.clone() });
                                    found.push(alert);
                                }
                            }
                            found
                        });
                        (Some(tx), Some(task))
                    }
                };
                let on_line = move |is_stderr: bool, line: &str| {
                    let text = format!("{line}\n");
                    let _ = bus.send(Event::Output { execution_id: id, stderr: is_stderr, line: text.clone() });
                    if !is_stderr
                        && let Some(tx) = &alert_tx
                    {
                        let _ = tx.send(text);
                    }
                };
                let result = match spawn::run(spec, on_line, rx.clone()).await {
                    Ok(r) => r,
                    Err(e) => SpawnResult {
                        exit_code: Some(-1),
                        stderr: format!("\n[Internal Error] {e:#}"),
                        ..SpawnResult::default()
                    },
                };
                // The closure, and with it the sender, is gone: the task drains and ends.
                if let Some(task) = alert_task {
                    alerts = task.await.unwrap_or_default();
                }
                result
            }
        };
        drop(permit);

        // A cancel that lands after the process ended still wins (Python `context.cancelled`).
        let cancel_flag = res.cancelled || *rx.borrow();
        if res.cancelled {
            if res.exit_code.is_none() && res.stdout.is_empty() && res.stderr.is_empty() {
                res.stderr = CANCELLED_MSG.into();
            } else {
                res.stderr.push('\n');
                res.stderr.push_str(CANCELLED_MSG);
            }
            res.exit_code = Some(-1);
        } else if res.exit_code.is_none() {
            res.exit_code = Some(-1);
            res.stderr.push_str("\n[Error] No exit code received.");
        }

        let engine = Arc::clone(self);
        let events = blocking(move || finalize(&engine.conn()?, &plan, res, cancel_flag, alerts)).await?;
        self.emit_all(events);
        Ok(())
    }

    /// Marks a pending or running row failed (never overwrites a terminal row) and tells the UI.
    async fn fail_open(&self, id: i64, msg: &str) {
        let Ok(c) = self.conn() else { return };
        match fail_row(&c, id, msg) {
            Ok(Some(ev)) => self.emit(ev),
            Ok(None) => {}
            Err(e) => eprintln!("[exec {id}] could not record failure: {e:#}"),
        }
    }
}

/// Removes the run from the registry and its temp files, however the task ends.
struct RunGuard {
    engine: Arc<Engine>,
    id: i64,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        cleanup_tmp(&self.engine.paths.tmp_dir(), self.id);
        self.engine.running.lock().expect("registry").remove(&self.id);
    }
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!("worker failed: {e}"))?
}

/// Resolves once the cancel flag is set.
async fn cancelled(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn cleanup_tmp(dir: &Path, id: i64) {
    let batch = format!("batch_{id}_targets.txt");
    let prefix = format!("exec_{id}_");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == batch || name.starts_with(&prefix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---------------------------------------------------------------------- rows and events

pub(crate) fn status_event(c: &Connection, id: i64, status: ExecStatus) -> Result<Event> {
    let (item_id, project_id) = c.query_row(
        "SELECT e.item_id, g.project_id FROM executions e
         JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id
         WHERE e.id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(Event::ExecutionStatus { execution_id: id, item_id, project_id, status })
}

/// Creates the PENDING row. `exclude` is an execution ignored by the duplicate guard (a batch
/// parent, for its children). The check and the insert share one write transaction.
pub(crate) fn create_record(c: &Connection, req: &ExecRequest, exclude: Option<i64>) -> Result<i64> {
    let exists: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM checklist_items WHERE id = ?1)", [req.item_id], |r| r.get(0))?;
    if !exists {
        return Err(NotFound(req.item_id).into());
    }
    c.execute_batch("BEGIN IMMEDIATE")?;
    let made = (|| -> Result<i64> {
        let active: Option<i64> = c
            .query_row(
                "SELECT id FROM executions
                 WHERE item_id = ?1 AND host_id IS ?2 AND status IN ('pending', 'running') AND deleted_at IS NULL
                   AND (?3 IS NULL OR id != ?3) LIMIT 1",
                params![req.item_id, req.host_id, exclude],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = active {
            return Err(AlreadyActive(id).into());
        }
        let version: i64 =
            c.query_row("SELECT COALESCE(MAX(version), 0) + 1 FROM executions WHERE item_id = ?1", [req.item_id], |r| r.get(0))?;
        c.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, variables_used, flow_execution_id, flow_step_index)
             VALUES (?1, ?2, ?3, 'pending', ?7, ?4, ?5, ?6)",
            params![
                req.item_id,
                req.host_id,
                version,
                Value::Object(req.variables.clone()).to_string(),
                req.flow_execution_id,
                req.flow_step_index,
                req.command_override.as_deref().filter(|s| !s.is_empty()).unwrap_or("(pending)")
            ],
        )?;
        Ok(c.last_insert_rowid())
    })();
    match made {
        Ok(id) => {
            c.execute_batch("COMMIT")?;
            Ok(id)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// FAILED without ever starting (or after a crash): stderr is the message, exit code stays NULL.
fn fail_row(c: &Connection, id: i64, msg: &str) -> Result<Option<Event>> {
    let n = c.execute(
        &format!(
            "UPDATE executions SET status = 'failed', stderr = ?1, completed_at = {NOW}, updated_at = {NOW}
             WHERE id = ?2 AND status IN ('pending', 'running')"
        ),
        params![msg, id],
    )?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(status_event(c, id, ExecStatus::Failed)?))
}

/// Marks executions and flow runs left pending/running by a previous process as cancelled.
pub fn startup_sweep(c: &Connection) -> Result<()> {
    c.execute(
        &format!(
            "UPDATE flow_executions SET status = 'cancelled', completed_at = {NOW},
               error = CASE WHEN COALESCE(error, '') = '' THEN '' ELSE error || char(10) END
                       || 'Cancelled: application restarted while flow was active.'
             WHERE status IN ('pending', 'running')"
        ),
        [],
    )?;
    c.execute(
        &format!(
            "UPDATE executions SET status = 'cancelled', completed_at = {NOW}, updated_at = {NOW},
               stderr = COALESCE(stderr, '') || char(10) || 'Cancelled: application restarted while execution was active.'
             WHERE status IN ('pending', 'running')"
        ),
        [],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------- setup

struct Plan {
    id: i64,
    item: ChecklistItem,
    project_id: Option<i64>,
    host_id: Option<i64>,
    command: String,
    cwd: Option<PathBuf>,
    timeout: Duration,
    stdin: Option<String>,
}

enum Next {
    /// Nothing to run: refused, unresolved, or no longer pending.
    Stop,
    Batch { variables: Map<String, Value>, targets: Vec<Value> },
    Run(Box<Plan>),
}

struct Setup {
    next: Next,
    events: Vec<Event>,
}

fn stop(events: Vec<Event>) -> Result<Setup> {
    Ok(Setup { next: Next::Stop, events })
}

fn load_item(c: &Connection, id: i64) -> Result<(ChecklistItem, ChecklistGroup)> {
    let item = c
        .query_row("SELECT * FROM checklist_items WHERE id = ?1", [id], ChecklistItem::from_row)
        .optional()?
        .ok_or_else(|| anyhow!("Checklist item {id} not found"))?;
    let group = c.query_row("SELECT * FROM checklist_groups WHERE id = ?1", [item.group_id], ChecklistGroup::from_row)?;
    Ok((item, group))
}

/// Python `as_target_list` for list and string values; other types give nothing.
fn target_list(v: &Value) -> Vec<Value> {
    match v {
        Value::String(s) => split_ws(s).into_iter().map(|t| Value::String(t.into())).collect(),
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

/// Python `as_target_list` for the exclusion filter (a scalar counts as one target).
fn filter_list(v: &Value) -> Vec<Value> {
    match v {
        Value::Null | Value::Bool(false) => Vec::new(),
        Value::Number(n) if n.as_f64() == Some(0.0) => Vec::new(),
        Value::String(_) | Value::Array(_) => target_list(v),
        other => vec![other.clone()],
    }
}

const ALL_EXCLUDED: &str =
    "All requested targets are excluded from scope. Re-include them in the Assets tab to run this task.";

/// Drops excluded entries from `target` and `targets` (exact match on ip, hostname, fqdn).
/// Err(message) when every requested target of a key is excluded.
fn drop_excluded(vars: &mut Map<String, Value>, excluded: &HashSet<String>) -> Result<(), &'static str> {
    if excluded.is_empty() {
        return Ok(());
    }
    for key in ["target", "targets"] {
        let Some(original) = vars.get(key).filter(|v| !is_unset(v)) else { continue };
        let before = filter_list(original);
        let kept: Vec<Value> = before.iter().filter(|v| !excluded.contains(&py_str(v))).cloned().collect();
        if kept.len() == before.len() {
            continue;
        }
        if kept.is_empty() {
            return Err(ALL_EXCLUDED);
        }
        let replacement = if original.is_string() {
            Value::String(kept.iter().map(py_str).collect::<Vec<_>>().join(" "))
        } else {
            Value::Array(kept)
        };
        vars.insert(key.into(), replacement);
    }
    Ok(())
}

/// The first excluded name that `text` mentions. Matching is by substring, case-insensitive,
/// but the neighbours of a hit must not continue the name: for an IP no digit (IPv6: no hex
/// digit or `:`), for a hostname or fqdn no `[A-Za-z0-9_-]`; a `.` continues the name only when
/// such a character follows it. So `//10.0.0.9/share`, `user@10.0.0.9`, `10.0.0.9:445`,
/// `10.0.0.9/24` and `ping 10.0.0.9.` hit; `10.0.0.90`, `110.0.0.9` and `10.0.0.9.5` do not.
fn find_excluded<'a>(text: &str, excluded: &'a HashSet<String>) -> Option<&'a str> {
    let text = text.to_lowercase();
    excluded.iter().map(String::as_str).filter(|n| !n.is_empty()).find(|name| {
        let needle = name.to_lowercase();
        let ip = needle.parse::<std::net::IpAddr>();
        let name_char = |c: char| match &ip {
            Ok(std::net::IpAddr::V4(_)) => c.is_ascii_digit(),
            Ok(std::net::IpAddr::V6(_)) => c.is_ascii_hexdigit() || c == ':',
            Err(_) => c.is_ascii_alphanumeric() || "_-".contains(c),
        };
        // A '.' continues the name only when a name character is behind it (`10.0.0.9.` ends a
        // sentence, `10.0.0.9.5` goes on).
        let continues = |mut chars: std::str::Chars| match chars.next() {
            Some('.') => chars.next().is_some_and(name_char),
            c => c.is_some_and(name_char),
        };
        text.match_indices(&needle).any(|(i, m)| {
            let before: String = text[..i].chars().rev().take(2).collect();
            !continues(before.chars()) && !continues(text[i + m.len()..].chars())
        })
    })
}

/// F13 on the final command: the rendered text, and the value of every variable the template
/// references (a `file` parameter reaches the command only as a path, so its content is
/// checked here). Variables the command never uses are not checked: stored outputs put
/// unrelated values (a list of live hosts) into every run.
fn excluded_in_run<'a>(
    command: &str,
    template: &str,
    resolved: &Map<String, Value>,
    excluded: &'a HashSet<String>,
) -> Option<&'a str> {
    if excluded.is_empty() {
        return None;
    }
    if let Some(hit) = find_excluded(command, excluded) {
        return Some(hit);
    }
    crate::templating::placeholders(template)
        .iter()
        .filter(|p| p.scope.is_none())
        .filter_map(|p| match p.path.first() {
            Some(crate::templating::Seg::Key(k)) => resolved.get(k),
            _ => None,
        })
        .find_map(|v| find_excluded(&crate::templating::value_text(v), excluded))
}

fn setup(paths: &Paths, c: &Connection, id: i64, req: &ExecRequest, extra: &HashMap<i64, Map<String, Value>>) -> Result<Setup> {
    let mut events = Vec::new();
    let status: ExecStatus = c.query_row("SELECT status FROM executions WHERE id = ?1", [id], |r| r.get(0))?;
    if status != ExecStatus::Pending {
        // Cancelled in the database while queued: never resurrect it.
        return stop(events);
    }
    let (item, group) = load_item(c, req.item_id)?;
    let refuse = |msg: &str, events: &mut Vec<Event>| -> Result<Setup> {
        events.extend(fail_row(c, id, msg)?);
        Ok(Setup { next: Next::Stop, events: std::mem::take(events) })
    };

    // ---- preflight (caller variables only)
    let mut vars: Map<String, Value> = req.variables.iter().filter(|(_, v)| !is_unset(v)).map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut scope_project = group.project_id;
    if scope_project.is_none()
        && let Some(flow_id) = vars.get("flow_id").filter(|v| !is_unset(v))
        && let Some(fid) = flow_id.as_i64().or_else(|| flow_id.as_str().and_then(|s| s.trim().parse().ok()))
    {
        scope_project = c.query_row("SELECT project_id FROM flows WHERE id = ?1", [fid], |r| r.get(0)).optional()?.flatten();
    }
    if scope_project.is_none() && (vars.contains_key("target") || vars.contains_key("targets")) {
        // Fail closed: without a project there is no exclusion set to check.
        return refuse(
            "Cannot determine project scope for target filtering; refusing to run. Re-run from a project checklist or a valid flow.",
            &mut events,
        );
    }
    let excluded: HashSet<String> = match scope_project {
        Some(p) => hosts::excluded_targets(c, p)?.into_iter().collect(),
        None => HashSet::new(),
    };
    if let Some(h) = req.host_id {
        let host_excluded: Option<bool> = c.query_row("SELECT excluded FROM hosts WHERE id = ?1", [h], |r| r.get(0)).optional()?;
        if host_excluded == Some(true) {
            return refuse("This host is excluded from scope. Re-include it in the Assets tab to run against it.", &mut events);
        }
    }
    if let Err(msg) = drop_excluded(&mut vars, &excluded) {
        return refuse(msg, &mut events);
    }
    let mut targets_list: Vec<Value> = vars.get("target").map(target_list).unwrap_or_default();
    // `{targets}` (file of targets) means one run, however many targets the file holds.
    let template = req.template(&item);
    if vars.contains_key("targets") || template.contains("{targets}") {
        if !targets_list.is_empty() && !vars.contains_key("targets") {
            vars.insert("targets".into(), Value::Array(std::mem::take(&mut targets_list)));
        }
        targets_list.clear();
    }
    if targets_list.len() > 1 {
        return Ok(Setup { next: Next::Batch { variables: vars, targets: targets_list }, events });
    }

    // ---- resolution
    let project_id = group.project_id;
    let mut ctx = match project_id {
        Some(p) => variables::build_ctx(c, p, req.host_id, group.ad_domain_id, &vars)?,
        None => VarCtx { vars, ..VarCtx::default() },
    };
    for (exec_id, outputs) in extra {
        ctx.outputs_by_execution.entry(*exec_id).or_insert_with(|| outputs.clone());
    }
    if let Some(p) = project_id
        && ctx.vars.get("targets").is_none_or(is_unset)
    {
        let tags = match ctx.vars.get("target_filter_tags").filter(|v| !is_unset(v)) {
            Some(v) => v.as_array().cloned().unwrap_or_default(),
            None => item.target_filter.get("tags").and_then(Value::as_array).cloned().unwrap_or_default(),
        };
        let ips = hosts_with_tags(c, p, &tags)?;
        if !ips.is_empty() {
            ctx.vars.insert("targets".into(), Value::Array(ips.into_iter().map(Value::String).collect()));
        }
    }
    // F13: the exclusion check also covers values that only appeared during resolution.
    if let Err(msg) = drop_excluded(&mut ctx.vars, &excluded) {
        return refuse(msg, &mut events);
    }
    let resolved = ctx.vars.clone();

    let mut schema = Map::new();
    if let Some(p) = project_id {
        for v in variables::list(c, p)?.into_iter().filter(|v| v.var_type == "file") {
            schema.insert(v.key, serde_json::json!({"type": "file"}));
        }
    }
    if let Some(o) = item.parameter_schema.as_object() {
        schema.extend(o.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    ctx.vars = prepare_args(&paths.tmp_dir(), &resolved, &schema, id);

    let rendered = crate::templating::render(template, crate::templating::Mode::Shell, &|p| ctx.resolve(p));
    let variables_used = Value::Object(resolved.clone()).to_string();
    if !rendered.unresolved.is_empty() {
        let note = format!("Unresolved variables: {}", rendered.unresolved.join(", "));
        let n = c.execute(
            &format!(
                "UPDATE executions SET command = ?1, variables_used = ?2, status = 'failed', stderr = ?3, exit_code = -1,
                   started_at = {NOW}, completed_at = {NOW}, updated_at = {NOW}
                 WHERE id = ?4 AND status = 'pending'"
            ),
            params![rendered.text, variables_used, note, id],
        )?;
        // Cancelled in the database meanwhile: nothing changed, so nothing to announce.
        if n > 0 {
            events.push(status_event(c, id, ExecStatus::Failed)?);
        }
        return stop(events);
    }
    if let Some(hit) = excluded_in_run(&rendered.text, template, &resolved, &excluded) {
        return refuse(
            &format!("The command targets {hit}, which is excluded from scope. Re-include it in the Assets tab to run this task."),
            &mut events,
        );
    }

    // A database-only cancel may have landed while resolving: do not flip it to running.
    let started = c.execute(
        &format!(
            "UPDATE executions SET command = ?1, variables_used = ?2, status = 'running', started_at = {NOW}, updated_at = {NOW}
             WHERE id = ?3 AND status = 'pending'"
        ),
        params![rendered.text, variables_used, id],
    )?;
    if started == 0 {
        return stop(events);
    }
    events.push(status_event(c, id, ExecStatus::Running)?);

    let cwd = match project_id {
        Some(p) => {
            let project = c.query_row("SELECT * FROM projects WHERE id = ?1", [p], Project::from_row)?;
            Some(projects::resolve_path(&project, &paths.projects))
        }
        None => None,
    };
    let secs = match req.timeout_override.filter(|t| *t > 0) {
        Some(t) => t,
        None if item.timeout > 0 => item.timeout,
        None => DEFAULT_TIMEOUT_SECS,
    };
    let plan = Plan {
        id,
        project_id,
        host_id: req.host_id,
        command: rendered.text,
        cwd,
        timeout: Duration::from_secs(secs as u64),
        stdin: req.stdin.clone(),
        item,
    };
    Ok(Setup { next: Next::Run(Box::new(plan)), events })
}

/// IPs of the project's live, non-excluded hosts carrying any of `tags` (at most 5000).
fn hosts_with_tags(c: &Connection, project_id: i64, tags: &[Value]) -> Result<Vec<String>> {
    let tags: Vec<&str> = tags.iter().filter_map(Value::as_str).collect();
    if tags.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; tags.len()].join(",");
    let sql = format!(
        "SELECT ip_address FROM hosts
         WHERE project_id = ?1 AND ip_address IS NOT NULL AND ip_address != '' AND deleted_at IS NULL AND excluded = 0
           AND EXISTS (SELECT 1 FROM json_each(hosts.tags) WHERE json_each.value IN ({marks}))
         ORDER BY id LIMIT 5000"
    );
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
    args.extend(tags.iter().map(|t| t as &dyn rusqlite::ToSql));
    let rows = c.prepare(&sql)?.query_map(args.as_slice(), |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(rows)
}

/// Turns variables into what the shell command receives: a `targets` file, `file` parameters
/// written to temp files, list values joined for `string` parameters. A file that cannot be
/// written leaves the raw value in place and the command still runs.
fn prepare_args(tmp: &Path, vars: &Map<String, Value>, schema: &Map<String, Value>, id: i64) -> Map<String, Value> {
    let mut out = vars.clone();
    let _ = std::fs::create_dir_all(tmp);
    let write = |name: String, content: String| -> Option<Value> {
        let path = tmp.join(name);
        match std::fs::write(&path, content) {
            Ok(()) => Some(Value::String(path.to_string_lossy().into_owned())),
            Err(e) => {
                eprintln!("[exec {id}] could not write {}: {e}", path.display());
                None
            }
        }
    };
    let join = |v: &[Value], sep: &str| v.iter().map(py_str).collect::<Vec<_>>().join(sep);

    if let Some(targets) = vars.get("targets").filter(|v| !is_unset(v)) {
        let list = target_list(targets);
        if !list.is_empty()
            && let Some(p) = write(format!("batch_{id}_targets.txt"), join(&list, "\n"))
        {
            out.insert("targets".into(), p);
        }
    }
    for (key, value) in vars {
        if key == "targets" {
            continue;
        }
        let cfg = schema.get(key).and_then(Value::as_object);
        let cfg_str = |k: &str| cfg.and_then(|c| c.get(k)).and_then(Value::as_str);
        match cfg_str("type").unwrap_or("string") {
            // A key with a path separator would escape the temp directory.
            "file" if !key.contains('/') && !key.contains('\0') => {
                let ext = cfg_str("extension").unwrap_or(".txt");
                let ext = if ext.starts_with('.') { ext.to_string() } else { format!(".{ext}") };
                let content = match value {
                    Value::Array(a) => join(a, "\n"),
                    v => py_str(v),
                };
                if let Some(p) = write(format!("exec_{id}_{key}{ext}"), content) {
                    out.insert(key.clone(), p);
                }
            }
            "string" => {
                if let Value::Array(a) = value {
                    let sep = match cfg_str("delimiter").unwrap_or(" ") {
                        "newline" => "\n",
                        "comma" => ",",
                        other => other,
                    };
                    out.insert(key.clone(), Value::String(join(a, sep)));
                }
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------- finalize

/// Runs `f` in a savepoint: its writes are all kept or all rolled back, a failure is only logged.
fn guarded<T>(c: &Connection, id: i64, what: &str, f: impl FnOnce() -> Result<T>) -> Option<T> {
    match db::atomic(c, &format!("fin_{what}"), f) {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("[exec {id}] {what} failed (non-critical): {e:#}");
            None
        }
    }
}

fn discovery_events(project_id: i64, d: &discovery::Discovered, ev: &mut Vec<Event>) {
    ev.extend(d.created_hosts.iter().map(|&host_id| Event::HostCreated { project_id, host_id }));
    ev.extend(d.updated_hosts.iter().map(|&host_id| Event::HostUpdated { project_id, host_id }));
    ev.extend(d.shares.iter().map(|&(host_id, count)| Event::SharesDiscovered { project_id, host_id, count }));
}

/// Value of the `share_name` extractor: the first match of a list, or the plain value.
fn share_name_of(ex: &[Extracted]) -> Option<String> {
    let e = ex.iter().find(|e| e.key == "share_name")?;
    let v = match &e.value {
        Value::Array(a) => a.first().map(py_str),
        Value::Null => None,
        v => Some(py_str(v)),
    };
    v.filter(|s| !s.is_empty())
}

fn run_extractor(cmd: &str, stdin: Option<&str>, cwd: Option<&Path>) -> Result<String> {
    let r = spawn::run_sync(cmd, stdin, cwd, EXTRACTOR_TIMEOUT)?;
    if r.exit_code == Some(0) { Ok(r.stdout) } else { Err(anyhow!(r.stderr)) }
}

/// Stores the terminal state, then the enrichment. Returns the events to send after the commits.
fn finalize(c: &Connection, plan: &Plan, res: SpawnResult, cancel_flag: bool, alerts: Vec<Alert>) -> Result<Vec<Event>> {
    let id = plan.id;

    // The row may have been cancelled in the database only (pause, flow stop): keep that, and
    // keep the canceller's completed_at.
    let (db_status, db_completed): (ExecStatus, Option<String>) = c
        .query_row("SELECT status, completed_at FROM executions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((ExecStatus::Running, None));
    let db_cancelled = db_status == ExecStatus::Cancelled;
    let status = if db_cancelled || cancel_flag {
        ExecStatus::Cancelled
    } else if res.exit_code == Some(0) {
        ExecStatus::Completed
    } else if res.timed_out {
        ExecStatus::Timeout
    } else {
        ExecStatus::Failed
    };
    let completed = if db_cancelled { db_completed } else { None };

    // Terminal state first, in its own short write: nothing below may lose it.
    let alerts_json = serde_json::to_string(&alerts)?;
    let early = db::retry_busy(|| {
        Ok(c.execute(
            &format!(
                "UPDATE executions SET status = ?1, completed_at = COALESCE(?2, {NOW}), exit_code = ?3, stdout = ?4,
                   stderr = ?5, alerts_triggered = ?6, updated_at = {NOW} WHERE id = ?7"
            ),
            params![status, completed, res.exit_code, res.stdout, res.stderr, alerts_json, id],
        )?)
    });
    if let Err(e) = early {
        eprintln!("[exec {id}] terminal write failed, retrying minimal: {e}");
        db::retry_busy(|| {
            Ok(c.execute(
                &format!(
                    "UPDATE executions SET status = ?1, completed_at = COALESCE(?2, {NOW}), exit_code = ?3, stdout = ?4, stderr = ?5
                     WHERE id = ?6"
                ),
                params![
                    status,
                    completed,
                    res.exit_code,
                    res.stdout,
                    format!("{}\n[Warning] Finalize partially failed; outputs may be incomplete.", res.stderr),
                    id
                ],
            )?)
        })?;
    }

    // Everything that runs a process happens before the write lock is taken.
    let item = &plan.item;
    let mut extracted: Option<Vec<Extracted>> = None;
    if !res.stdout.is_empty() && !is_unset(&item.output_regex) {
        let ex = output::extract(&res.stdout, &item.output_regex, &|cmd, stdin| run_extractor(cmd, Some(stdin), plan.cwd.as_deref()));
        let stored = db::retry_busy(|| {
            Ok(c.execute("UPDATE executions SET parsed_output = ?1 WHERE id = ?2", params![output::parsed_output(&ex).to_string(), id])?)
        });
        match stored {
            Ok(_) => extracted = Some(ex),
            Err(e) => eprintln!("[exec {id}] parsed_output write failed (non-critical): {e}"),
        }
    }
    let sync = if plan.project_id.is_none() {
        match plan_sync(c, plan, &res.stdout) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[exec {id}] sync to project item failed (non-critical): {e:#}");
                None
            }
        }
    } else {
        None
    };

    // The whole enrichment is one write transaction taken up front (`BEGIN IMMEDIATE`, retried
    // when busy): a deferred one would fail its first write with BUSY_SNAPSHOT whenever another
    // run committed in between, and the hosts, variables and findings would be lost. Each stage
    // stays in its own savepoint, so one failing stage does not take the others down. Events
    // are only kept once the commit went through.
    let enriched = db::atomic(c, "finalize", || {
        let mut ev = Vec::new();
        enrich(c, plan, &res, extracted.as_deref(), &alerts, sync, &mut ev);
        Ok(ev)
    });
    let mut ev = match enriched {
        Ok(ev) => ev,
        Err(e) => {
            eprintln!("[exec {id}] enrichment lost (non-critical): {e:#}");
            Vec::new()
        }
    };
    ev.push(status_event(c, id, status)?);
    Ok(ev)
}

/// The writes of the finalize phase after the terminal status. Errors are logged, never raised.
fn enrich(c: &Connection, plan: &Plan, res: &SpawnResult, extracted: Option<&[Extracted]>, alerts: &[Alert], sync: Option<SyncPlan>, ev: &mut Vec<Event>) {
    let id = plan.id;
    let item = &plan.item;
    if let Some(ex) = extracted {
        let keys = guarded(c, id, "outputs", || {
            for e in ex {
                let value = match &e.value {
                    v @ (Value::Array(_) | Value::Object(_)) => json_dumps(v),
                    v => py_str(v),
                };
                c.execute(
                    "INSERT INTO execution_outputs (execution_id, \"key\", value, data_type) VALUES (?1, ?2, ?3, ?4)",
                    params![id, e.key, value, e.data_type],
                )?;
            }
            match plan.project_id {
                Some(p) => variables::inject_outputs(c, p, plan.host_id, item, ex),
                None => Ok(Vec::new()),
            }
        });
        if let (Some(p), Some(keys)) = (plan.project_id, keys) {
            ev.extend(keys.into_iter().map(|key| Event::VariableUpdated { project_id: p, key }));
        }
    }

    // Template items (library, no project) have nowhere to put hosts, shares or findings.
    if let Some(p) = plan.project_id {
        if !res.stdout.is_empty() {
            let share = extracted.and_then(share_name_of);
            match discovery::persist(c, p, id, plan.host_id, &plan.command, &res.stdout, share.as_deref()) {
                Ok(d) => discovery_events(p, &d, ev),
                Err(e) => eprintln!("[exec {id}] discovery failed (non-critical): {e:#}"),
            }
        }
        if !alerts.is_empty() {
            let made = findings::ingest_alerts(c, p, item.id, plan.host_id, id, alerts, &item.finding_template);
            match made {
                Ok(ids) => ev.extend(ids.into_iter().map(|finding_id| Event::FindingCreated { project_id: p, finding_id })),
                Err(e) => eprintln!("[exec {id}] finding ingest failed (non-critical): {e:#}"),
            }
        }
    } else if let Some(sync) = sync
        && let Err(e) = apply_sync(c, plan, sync, ev)
    {
        eprintln!("[exec {id}] sync to project item failed (non-critical): {e:#}");
    }
}

/// What a run of a library item copies onto a project item, worked out before the write
/// transaction (it reads, and runs the item's extractors).
struct SyncPlan {
    target_project: i64,
    project_item: ChecklistItem,
    extracted: Option<Vec<Extracted>>,
}

/// A run of a library (template) item inside a flow: finds the project's item of the same
/// group and item name, and runs its extractors on the output. None when there is no target.
fn plan_sync(c: &Connection, plan: &Plan, stdout: &str) -> Result<Option<SyncPlan>> {
    let id = plan.id;
    let (group_name, vars_used): (String, String) = c.query_row(
        "SELECT g.name, e.variables_used FROM executions e
         JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id WHERE e.id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let from_vars = serde_json::from_str::<Value>(&vars_used)
        .ok()
        .and_then(|v| v.get("project_id").and_then(|p| p.as_i64().or_else(|| p.as_str().and_then(|s| s.trim().parse().ok()))));
    let target_project = match from_vars {
        Some(p) => Some(p),
        None => match plan.host_id {
            Some(h) => c.query_row("SELECT project_id FROM hosts WHERE id = ?1", [h], |r| r.get(0)).optional()?,
            None => None,
        },
    };
    let Some(target_project) = target_project else { return Ok(None) };

    let mut found = c
        .prepare(
            "SELECT i.* FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
             WHERE g.project_id = ?1 AND g.name = ?2 AND i.name = ?3 LIMIT 2",
        )?
        .query_map(params![target_project, group_name, plan.item.name], ChecklistItem::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if found.len() != 1 {
        return Ok(None);
    }
    let project_item = found.remove(0);
    let extracted = if !stdout.is_empty() && !is_unset(&project_item.output_regex) {
        // Python runs these without the project folder and without the output as stdin.
        Some(output::extract(stdout, &project_item.output_regex, &|cmd, _| run_extractor(cmd, None, None)))
    } else {
        None
    };
    Ok(Some(SyncPlan { target_project, project_item, extracted }))
}

/// Copies the finished run onto the project item and runs discovery and injection there.
fn apply_sync(c: &Connection, plan: &Plan, sync: SyncPlan, ev: &mut Vec<Event>) -> Result<()> {
    let id = plan.id;
    let SyncPlan { target_project, project_item, extracted } = sync;
    let clone_id = guarded(c, id, "sync", || {
        let version: i64 =
            c.query_row("SELECT COALESCE(MAX(version), 0) + 1 FROM executions WHERE item_id = ?1", [project_item.id], |r| r.get(0))?;
        c.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, variables_used, stdout, stderr, exit_code,
                                     parsed_output, started_at, completed_at, flow_execution_id)
             SELECT ?1, host_id, ?2, status, command, variables_used, stdout, stderr, exit_code,
                    parsed_output, started_at, completed_at, ?3 FROM executions WHERE id = ?4",
            params![project_item.id, version, format!("sync_from_{id}"), id],
        )?;
        let clone_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO execution_outputs (execution_id, \"key\", value, data_type)
             SELECT ?1, \"key\", value, data_type FROM execution_outputs WHERE execution_id = ?2 ORDER BY id",
            params![clone_id, id],
        )?;
        Ok(clone_id)
    });
    let Some(clone_id) = clone_id else { return Ok(()) };

    let (command, stdout, host_id): (String, Option<String>, Option<i64>) =
        c.query_row("SELECT command, stdout, host_id FROM executions WHERE id = ?1", [clone_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let stdout = stdout.unwrap_or_default();
    match discovery::persist(c, target_project, clone_id, host_id, &command, &stdout, None) {
        Ok(d) => discovery_events(target_project, &d, ev),
        Err(e) => eprintln!("[exec {id}] discovery on synced run failed: {e:#}"),
    }
    if let Some(ex) = extracted {
        match variables::inject_outputs(c, target_project, host_id, &project_item, &ex) {
            Ok(keys) => ev.extend(keys.into_iter().map(|key| Event::VariableUpdated { project_id: target_project, key })),
            Err(e) => eprintln!("[exec {id}] variable injection on synced run failed: {e:#}"),
        }
    }
    ev.push(Event::ItemUpdated { item_id: project_item.id });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panic in the async part of a run must not leave its row running.
    #[tokio::test]
    async fn panic_in_the_run_task_fails_the_row() {
        let root = std::env::temp_dir().join(format!("rustabars-run-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::under(&root);
        paths.ensure().unwrap();
        let c = db::open(&paths.db_file()).unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'true')", []).unwrap();
        c.execute("INSERT INTO executions (item_id, status, command) VALUES (1, 'running', 'x')", []).unwrap();
        let engine = Engine::new(paths, crate::events::bus());

        engine
            .supervise(1, async {
                if true {
                    panic!("boom");
                }
                Ok(())
            })
            .await;

        let (status, stderr): (String, String) = c.query_row("SELECT status, stderr FROM executions WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(status, "failed");
        assert!(stderr.contains("boom"), "{stderr}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A row cancelled in the database before the run starts is never run: setup stops, the row
    /// and its completed_at are untouched, no event is sent.
    #[test]
    fn db_cancelled_row_is_not_run() {
        let c = db::open_memory().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'echo hi')", []).unwrap();
        let req = ExecRequest {
            item_id: 1,
            host_id: None,
            variables: Map::new(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: None,
        };
        let id = create_record(&c, &req, None).unwrap();
        c.execute("UPDATE executions SET status = 'cancelled', completed_at = '2000-01-01 00:00:00.000' WHERE id = ?1", [id]).unwrap();

        let setup = setup(&Paths::under(Path::new("/nonexistent")), &c, id, &req, &HashMap::new()).unwrap();
        assert!(matches!(setup.next, Next::Stop));
        assert!(setup.events.is_empty());
        let (status, completed, command): (String, String, String) =
            c.query_row("SELECT status, completed_at, command FROM executions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((status.as_str(), completed.as_str(), command.as_str()), ("cancelled", "2000-01-01 00:00:00.000", "(pending)"));
    }
}
