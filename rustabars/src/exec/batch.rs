//! Batch fan-out, bulk execute and cancel-batch (port of `_run_batch_execution`,
//! `execute_bulk` and the cancel-batch endpoint).
//!
//! A batch is one parent row plus one child run per target. The parent holds only the summary;
//! each child is an ordinary run (own events, F13 checks, finalize) bound to a host.

use crate::events::Event;
use crate::exec::run::{Engine, ExecRequest, NOW, blocking, status_event};
use crate::model::ExecStatus;
use crate::pycompat::py_str;
use crate::variables::is_unset;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;

/// Children of one batch that run at the same time (Python `BATCH_CONCURRENCY`).
const BATCH_CONCURRENCY: usize = 5;
/// Items of one non-sequential bulk call that run at the same time (Python `BULK_CONCURRENCY`).
const BULK_CONCURRENCY: usize = 10;

#[derive(Default)]
struct Progress {
    /// Children that ended, including those skipped after a cancel.
    completed: usize,
    success: usize,
}

struct Batch {
    engine: Arc<Engine>,
    parent: i64,
    req: ExecRequest,
    /// The caller variables every child starts from (with `target` replaced per child).
    base: Map<String, Value>,
    /// Where child hosts are bound or created.
    project_id: Option<i64>,
    total: usize,
    slots: Arc<Semaphore>,
    cancel: watch::Receiver<bool>,
    progress: Arc<Mutex<Progress>>,
}

impl Batch {
    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }
}

enum Start {
    /// Nothing to run (parent row gone or no longer pending); events to send.
    Stop(Vec<Event>),
    Go { project_id: Option<i64>, running: Event },
}

/// Runs one child per distinct target under the pre-created parent row `parent_id`.
/// `variables` are the filtered caller variables and `targets` the split `target` list.
/// Failures of the batch itself end the parent as failed; this only returns Err for nothing.
pub(crate) async fn fan_out(
    engine: &Arc<Engine>,
    parent_id: i64,
    req: &ExecRequest,
    variables: Map<String, Value>,
    targets: Vec<Value>,
) -> Result<()> {
    // F18: a repeated target would collide with its twin on the same host guard and fail.
    let mut seen = HashSet::new();
    let targets: Vec<Value> = targets.into_iter().filter(|t| seen.insert(py_str(t))).collect();
    let total = targets.len();
    let progress = Arc::new(Mutex::new(Progress::default()));
    if let Err(e) = run_batch(engine, parent_id, req, variables, targets, &progress).await {
        abort(engine, parent_id, &e, total, &progress).await;
    }
    Ok(())
}

async fn run_batch(
    engine: &Arc<Engine>,
    parent_id: i64,
    req: &ExecRequest,
    base: Map<String, Value>,
    targets: Vec<Value>,
    progress: &Arc<Mutex<Progress>>,
) -> Result<()> {
    let total = targets.len();
    let (eng, r, b) = (Arc::clone(engine), req.clone(), base.clone());
    let start = blocking(move || start_parent(&eng.conn()?, parent_id, &r, &b, total)).await?;
    let (project_id, running) = match start {
        Start::Stop(events) => {
            events.into_iter().for_each(|e| engine.emit(e));
            return Ok(());
        }
        Start::Go { project_id, running } => (project_id, running),
    };
    engine.emit(running);

    let batch = Arc::new(Batch {
        engine: Arc::clone(engine),
        parent: parent_id,
        req: req.clone(),
        base,
        project_id,
        total,
        slots: Arc::new(Semaphore::new(BATCH_CONCURRENCY)),
        cancel: engine.cancel_receiver(parent_id).unwrap_or_else(|| watch::channel(false).1),
        progress: Arc::clone(progress),
    });

    // A cancel of the parent (plain cancel or cancel-batch) also stops the children that run.
    let killer = tokio::spawn({
        let (engine, mut cancel) = (Arc::clone(engine), batch.cancel.clone());
        async move {
            if cancel.wait_for(|c| *c).await.is_ok()
                && let Err(e) = blocking(move || engine.flag_children(parent_id)).await
            {
                eprintln!("[batch {parent_id}] could not stop children: {e:#}");
            }
        }
    });
    // Targets start in order, at most BATCH_CONCURRENCY at a time. After a cancel the remaining
    // ones still pass through here and are skipped.
    let mut set = JoinSet::new();
    for target in targets {
        let slot = Arc::clone(&batch.slots).acquire_owned().await?;
        set.spawn(run_target(Arc::clone(&batch), target, slot));
    }
    while let Some(joined) = set.join_next().await {
        if let Err(e) = joined {
            eprintln!("[batch {parent_id}] child task failed: {e}");
        }
    }
    killer.abort();

    let (completed, success) = {
        let p = progress.lock().expect("progress");
        (p.completed, p.success)
    };
    let (eng, cancelled) = (Arc::clone(engine), batch.cancelled());
    if let Some(ev) = blocking(move || finish(&eng.conn()?, parent_id, cancelled, completed, success, total)).await? {
        engine.emit(ev);
    }
    Ok(())
}

/// Parent row to RUNNING with the batch summary, or the reason there is nothing to run.
fn start_parent(c: &Connection, parent: i64, req: &ExecRequest, base: &Map<String, Value>, total: usize) -> Result<Start> {
    let status: Option<ExecStatus> = c.query_row("SELECT status FROM executions WHERE id = ?1", [parent], |r| r.get(0)).optional()?;
    let group_project: Option<i64> = c
        .query_row(
            "SELECT g.project_id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id WHERE i.id = ?1",
            [req.item_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    match status {
        None => {
            // The parent row was deleted meanwhile: say so, so flows and dashboards do not hang.
            let ev = Event::ExecutionStatus { execution_id: parent, item_id: req.item_id, project_id: group_project, status: ExecStatus::Failed };
            return Ok(Start::Stop(vec![ev]));
        }
        // Cancelled in the database while queued: leave it alone.
        Some(s) if s != ExecStatus::Pending => return Ok(Start::Stop(Vec::new())),
        Some(_) => {}
    }
    let mut used = base.clone();
    used.insert("is_batch_parent".into(), json!(true));
    used.insert("target_count".into(), json!(total));
    let n = c.execute(
        &format!(
            "UPDATE executions SET status = 'running', started_at = {NOW}, updated_at = {NOW}, command = ?1, variables_used = ?2
             WHERE id = ?3 AND status = 'pending'"
        ),
        params![format!("Batch Execution: {total} targets (concurrency={BATCH_CONCURRENCY})"), Value::Object(used).to_string(), parent],
    )?;
    if n == 0 {
        return Ok(Start::Stop(Vec::new()));
    }
    // A template item has no project of its own; a flow run then names its project.
    let mut project_id = group_project;
    if project_id.is_none()
        && let Some(flow_id) = base.get("flow_id").filter(|v| !is_unset(v))
        && let Some(fid) = flow_id.as_i64().or_else(|| flow_id.as_str().and_then(|s| s.trim().parse().ok()))
    {
        project_id = c.query_row("SELECT project_id FROM flows WHERE id = ?1", [fid], |r| r.get(0)).optional()?.flatten();
    }
    Ok(Start::Go { project_id, running: status_event(c, parent, ExecStatus::Running)? })
}

/// One target: run the child, then count it and tell the UI.
async fn run_target(b: Arc<Batch>, target: Value, _slot: OwnedSemaphorePermit) {
    let ok = match run_child(&b, &target).await {
        Ok(ok) => ok,
        Err(e) => {
            eprintln!("[batch {}] child for {} failed: {e:#}", b.parent, py_str(&target));
            false
        }
    };
    let (completed, success) = {
        let mut p = b.progress.lock().expect("progress");
        p.completed += 1;
        p.success += usize::from(ok);
        (p.completed, p.success)
    };
    // The child's row is final by now, so this is sent after its commit.
    b.engine.emit(Event::BatchProgress {
        execution_id: b.parent,
        completed,
        success,
        total: b.total,
        current_target: py_str(&target),
    });
}

/// True when the child ended COMPLETED. A child skipped after a cancel counts as ended, not
/// successful, and leaves no row.
async fn run_child(b: &Batch, target: &Value) -> Result<bool> {
    if b.cancelled() {
        return Ok(false);
    }
    let engine = &b.engine;
    let host_id = match b.project_id {
        Some(project_id) => {
            let (eng, ip, cancel) = (Arc::clone(engine), py_str(target), b.cancel.clone());
            let bound = blocking(move || bind_host(&eng.conn()?, project_id, &ip, || *cancel.borrow())).await?;
            // Cancelled right before a host would have been created: nothing was left behind.
            let Some((host_id, created)) = bound else { return Ok(false) };
            if created {
                engine.emit(Event::HostCreated { project_id, host_id });
            }
            Some(host_id)
        }
        None => None,
    };
    if b.cancelled() {
        return Ok(false);
    }

    let mut variables = b.base.clone();
    variables.insert("target".into(), target.clone());
    variables.insert("parent_execution_id".into(), json!(b.parent));
    let child = ExecRequest { host_id, variables, ..b.req.clone() };
    let (eng, parent) = (Arc::clone(engine), b.parent);
    let (id, task) = blocking(move || eng.launch(child, Some(parent))).await?;
    // A cancel that landed while the child was being created could not flag it yet.
    if b.cancelled() {
        engine.flag_live(id);
    }
    task.await.map_err(|e| anyhow!("child task failed: {e}"))?;
    let eng = Arc::clone(engine);
    let status: ExecStatus = blocking(move || Ok(eng.conn()?.query_row("SELECT status FROM executions WHERE id = ?1", [id], |r| r.get(0))?)).await?;
    Ok(status == ExecStatus::Completed)
}

/// The project's live host with this ip (oldest first), or a new one. True when created.
/// None when `cancelled` says so just before a host would be created.
fn bind_host(c: &Connection, project_id: i64, ip: &str, cancelled: impl Fn() -> bool) -> Result<Option<(i64, bool)>> {
    let find = || -> Result<Option<i64>> {
        Ok(c.query_row(
            "SELECT id FROM hosts WHERE project_id = ?1 AND ip_address = ?2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
            params![project_id, ip],
            |r| r.get(0),
        )
        .optional()?)
    };
    if let Some(id) = find()? {
        return Ok(Some((id, false)));
    }
    if cancelled() {
        return Ok(None);
    }
    let extra = json!({"discovery_method": "batch_execution_target"}).to_string();
    let n = c.execute(
        "INSERT OR IGNORE INTO hosts (project_id, ip_address, status, extra_data) VALUES (?1, ?2, 'unknown', ?3)",
        params![project_id, ip, extra],
    )?;
    if n > 0 {
        return Ok(Some((c.last_insert_rowid(), true)));
    }
    // Lost a race with another writer that created the same host.
    find()?.map(|id| Some((id, false))).ok_or_else(|| anyhow!("could not create a host for {ip}"))
}

/// Terminal state of the parent and the aggregate of its children's parsed output.
/// None when the parent row no longer exists.
fn finish(c: &Connection, parent: i64, cancelled: bool, completed: usize, success: usize, total: usize) -> Result<Option<Event>> {
    let (status, stdout) = if cancelled {
        (ExecStatus::Cancelled, format!("Cancelled after {completed}/{total} targets. {success} successful."))
    } else if success == total {
        (ExecStatus::Completed, format!("Batch execution completed. {success}/{total} successful."))
    } else {
        (
            ExecStatus::Failed,
            format!("Batch execution finished. {success}/{total} successful, {} failed.", completed.saturating_sub(success)),
        )
    };
    let stderr = cancelled.then_some("Batch execution cancelled by user.");
    let aggregated = match aggregate(c, parent) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("[batch {parent}] parsed_output aggregation failed: {e:#}");
            None
        }
    };
    let n = c.execute(
        &format!(
            "UPDATE executions SET status = ?1, completed_at = {NOW}, updated_at = {NOW}, stdout = ?2,
               stderr = COALESCE(?3, stderr), exit_code = ?4, parsed_output = COALESCE(?5, parsed_output)
             WHERE id = ?6"
        ),
        params![status, stdout, stderr, i64::from(status != ExecStatus::Completed), aggregated, parent],
    )?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(status_event(c, parent, status)?))
}

/// `{key: {value: [one value per child], data_type: "list"}}` over the finished children, or
/// None when no child produced output.
fn aggregate(c: &Connection, parent: i64) -> Result<Option<String>> {
    let rows = c
        .prepare(
            "SELECT e.parsed_output FROM executions e
             WHERE e.item_id = (SELECT item_id FROM executions WHERE id = ?1) AND e.id != ?1
               AND e.status IN ('completed', 'failed')
               AND json_extract(e.variables_used, '$.parent_execution_id') = ?1
             ORDER BY e.id",
        )?
        .query_map([parent], |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut lists: Map<String, Value> = Map::new();
    for text in rows.into_iter().flatten() {
        let Ok(Value::Object(output)) = serde_json::from_str::<Value>(&text) else { continue };
        for (key, wrapper) in output {
            // A child's values are {value, data_type} wrappers: collect the inner value.
            let inner = match wrapper {
                Value::Object(o) => o.get("value").cloned().unwrap_or(Value::Null),
                other => other,
            };
            if let Value::Array(list) = lists.entry(key).or_insert_with(|| Value::Array(Vec::new())) {
                list.push(inner);
            }
        }
    }
    if lists.is_empty() {
        return Ok(None);
    }
    let wrapped: Map<String, Value> = lists.into_iter().map(|(k, v)| (k, json!({"value": v, "data_type": "list"}))).collect();
    Ok(Some(Value::Object(wrapped).to_string()))
}

/// The batch itself broke (not a child): the parent ends failed with what was done so far.
async fn abort(engine: &Arc<Engine>, parent: i64, error: &anyhow::Error, total: usize, progress: &Mutex<Progress>) {
    let (completed, success) = {
        let p = progress.lock().expect("progress");
        (p.completed, p.success)
    };
    let (stderr, stdout) = (
        format!("Batch execution aborted: {error:#}"),
        format!("Aborted after {completed}/{total} targets. {success} successful."),
    );
    let eng = Arc::clone(engine);
    let event = blocking(move || {
        let c = eng.conn()?;
        let n = c.execute(
            &format!(
                "UPDATE executions SET status = 'failed', completed_at = {NOW}, updated_at = {NOW}, stderr = ?1, stdout = ?2
                 WHERE id = ?3 AND status IN ('pending', 'running')"
            ),
            params![stderr, stdout, parent],
        )?;
        if n == 0 { Ok(None) } else { status_event(&c, parent, ExecStatus::Failed).map(Some) }
    })
    .await;
    match event {
        Ok(Some(ev)) => engine.emit(ev),
        Ok(None) => {}
        Err(e) => eprintln!("[batch {parent}] could not record the abort: {e:#}"),
    }
}

/// Python hands a sequential bulk item's `parsed_output` to the later items, batch parents
/// included, so `{<parent id>.key}` resolves to the aggregate of the children's values. A batch
/// parent stores no output rows, so its aggregate is kept in memory only (like Python's dict).
/// Other items need nothing: their stored output rows are read by the later items.
fn batch_aggregate(c: &Connection, id: i64) -> Result<Option<Map<String, Value>>> {
    let (used, parsed): (Option<String>, Option<String>) =
        c.query_row("SELECT variables_used, parsed_output FROM executions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let is_parent = used.and_then(|u| serde_json::from_str::<Value>(&u).ok()).is_some_and(|u| u["is_batch_parent"] == json!(true));
    match parsed.and_then(|p| serde_json::from_str(&p).ok()) {
        Some(Value::Object(aggregate)) if is_parent => Ok(Some(aggregate)),
        _ => Ok(None),
    }
}

/// Removes the in-memory outputs of a sequential bulk call on every way out.
struct BulkOutputs {
    engine: Arc<Engine>,
    ids: Vec<i64>,
}

impl Drop for BulkOutputs {
    fn drop(&mut self) {
        self.ids.iter().for_each(|&id| self.engine.clear_bulk_output(id));
    }
}

/// Pending or running children of a batch parent.
fn active_children(c: &Connection, parent: i64) -> Result<Vec<i64>> {
    let ids = c
        .prepare(
            "SELECT id FROM executions
             WHERE status IN ('pending', 'running') AND json_extract(variables_used, '$.parent_execution_id') = ?1
             ORDER BY id",
        )?
        .query_map([parent], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

impl Engine {
    /// Sets the cancel flag of every live child of `parent`: their processes get SIGTERM.
    fn flag_children(&self, parent: i64) -> Result<Vec<i64>> {
        let ids = active_children(&self.conn()?, parent)?;
        ids.iter().for_each(|&id| {
            self.flag_live(id);
        });
        Ok(ids)
    }

    /// Runs every request as an ordinary run and returns their ids in input order once all are
    /// terminal. Sequential: one after the other (a later item reads the stored outputs of the
    /// earlier ones, `{<id>.key}`); an error stops the sequence. Parallel: up to 10 at a time;
    /// every item finishes, then the first error in input order is returned.
    pub async fn execute_bulk(self: &Arc<Self>, mut reqs: Vec<ExecRequest>, sequential: bool) -> Result<Vec<i64>> {
        for req in &mut reqs {
            req.variables.retain(|_, v| !is_unset(v));
        }
        if sequential {
            let mut ids = Vec::with_capacity(reqs.len());
            let mut kept = BulkOutputs { engine: Arc::clone(self), ids: Vec::new() };
            for req in reqs {
                let id = self.execute(req).await?;
                let engine = Arc::clone(self);
                match blocking(move || batch_aggregate(&engine.conn()?, id)).await {
                    Ok(Some(outputs)) => {
                        self.set_bulk_output(id, outputs);
                        kept.ids.push(id);
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("[bulk {id}] could not read the batch output: {e:#}"),
                }
                ids.push(id);
            }
            return Ok(ids);
        }
        let slots = Arc::new(Semaphore::new(BULK_CONCURRENCY));
        let tasks: Vec<_> = reqs
            .into_iter()
            .map(|req| {
                let (engine, slots) = (Arc::clone(self), Arc::clone(&slots));
                tokio::spawn(async move {
                    let _slot = slots.acquire_owned().await?;
                    engine.execute(req).await
                })
            })
            .collect();
        let mut ids = Vec::with_capacity(tasks.len());
        let mut first_error = None;
        for task in tasks {
            match task.await.map_err(|e| anyhow!("bulk task failed: {e}")).and_then(|r| r) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(ids),
        }
    }

    /// Stops a batch: flags the parent and its live children, marks every pending or running
    /// child row cancelled and the parent too. The batch runner then rewrites the parent with
    /// its own summary. An unknown parent is an error.
    pub fn cancel_batch(&self, parent_id: i64) -> Result<()> {
        let c = self.conn()?;
        let known: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM executions WHERE id = ?1)", [parent_id], |r| r.get(0))?;
        if !known {
            bail!("Execution not found");
        }
        self.flag_live(parent_id);
        self.flag_children(parent_id)?;

        let tx = Transaction::new_unchecked(&c, TransactionBehavior::Immediate)?;
        let mut cancelled = Vec::new();
        for id in active_children(&tx, parent_id)? {
            let n = tx.execute(
                &format!(
                    "UPDATE executions SET status = 'cancelled', completed_at = {NOW}, updated_at = {NOW},
                       stderr = COALESCE(stderr, '') || char(10) || 'Cancelled by batch kill.'
                     WHERE id = ?1 AND status IN ('pending', 'running')"
                ),
                [id],
            )?;
            if n > 0 {
                cancelled.push(id);
            }
        }
        tx.execute(
            &format!(
                "UPDATE executions SET status = 'cancelled', completed_at = {NOW}, updated_at = {NOW},
                   stderr = COALESCE(stderr, '') || char(10) || 'Batch execution killed by user.'
                 WHERE id = ?1 AND status IN ('pending', 'running')"
            ),
            [parent_id],
        )?;
        tx.commit()?;

        for id in cancelled.into_iter().chain([parent_id]) {
            self.emit(status_event(&c, id, ExecStatus::Cancelled)?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, Paths};
    use crate::events;

    fn request(item_id: i64) -> ExecRequest {
        ExecRequest {
            item_id,
            host_id: None,
            variables: Map::new(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: None,
        }
    }

    /// The parent row vanished before the batch started: a failed event, nothing else.
    #[tokio::test]
    async fn missing_parent_sends_failed_and_stops() {
        let root = std::env::temp_dir().join(format!("rustabars-batch-missing-{}", std::process::id()));
        let paths = Paths::under(&root);
        paths.ensure().unwrap();
        let c = db::open(&paths.db_file()).unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'echo {target}')", []).unwrap();
        let bus = events::bus();
        let mut rx = bus.subscribe();
        let engine = Engine::new(paths, bus);

        let targets = vec![json!("10.0.0.1"), json!("10.0.0.2")];
        fan_out(&engine, 4242, &request(1), Map::new(), targets).await.unwrap();

        let ev = rx.try_recv().unwrap();
        assert!(matches!(ev, Event::ExecutionStatus { execution_id: 4242, item_id: 1, status: ExecStatus::Failed, .. }), "{ev:?}");
        assert!(rx.try_recv().is_err());
        let rows: i64 = c.query_row("SELECT COUNT(*) FROM executions", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A cancel seen right before a host would be created leaves no host; an existing host is
    /// still found.
    #[test]
    fn bind_host_checks_cancel_before_creating() {
        let c = db::open_memory().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (1, '10.0.0.1')", []).unwrap();
        assert_eq!(bind_host(&c, 1, "10.0.0.9", || true).unwrap(), None);
        let hosts: i64 = c.query_row("SELECT COUNT(*) FROM hosts", [], |r| r.get(0)).unwrap();
        assert_eq!(hosts, 1);
        assert_eq!(bind_host(&c, 1, "10.0.0.1", || true).unwrap(), Some((1, false)));
        assert_eq!(bind_host(&c, 1, "10.0.0.9", || false).unwrap(), Some((2, true)));
    }
}
