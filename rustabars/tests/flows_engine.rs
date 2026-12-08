mod common;

use rusqlite::{Connection, params};
use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::{AlreadyActive, Engine};
use rustabars::flows::engine::{self, FlowStart};
use rustabars::flows;
use rustabars::model::{ExecStatus, FlowStatus};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

struct Env {
    engine: Arc<Engine>,
    c: Connection,
    project: i64,
    dir: std::path::PathBuf,
    rx: broadcast::Receiver<Event>,
    /// Kept so the listener lives as long as the test.
    _listener: Option<tokio::task::JoinHandle<()>>,
}

/// A file database (the engine opens its own connections), one project whose folder exists.
fn env_with(listener: bool) -> Env {
    env_on(events::bus(), listener)
}

fn env_on(bus: events::Bus, listener: bool) -> Env {
    let root = common::tmp("flows");
    let paths = Paths::under(&root);
    paths.ensure().unwrap();
    let c = db::open(&paths.db_file()).unwrap();
    let project = common::seed_project(&c, "P");
    let dir = root.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    c.execute("UPDATE projects SET extra_data = ?1 WHERE id = ?2", params![json!({"project_path": dir}).to_string(), project]).unwrap();
    let rx = bus.subscribe();
    let engine = Engine::new(paths, bus);
    let _listener = listener.then(|| engine::spawn_listener(Arc::clone(&engine)));
    Env { engine, c, project, dir, rx, _listener }
}

fn env() -> Env {
    env_with(true)
}

impl Env {
    fn item_with(&self, name: &str, command: &str, regex: Value, timeout: i64) -> i64 {
        self.c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'G')", [self.project]).unwrap();
        let group = self.c.last_insert_rowid();
        self.c
            .execute(
                "INSERT INTO checklist_items (group_id, name, command_template, output_regex, timeout) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![group, name, command, regex.to_string(), timeout],
            )
            .unwrap();
        self.c.last_insert_rowid()
    }

    fn item(&self, name: &str, command: &str) -> i64 {
        self.item_with(name, command, json!({}), 3600)
    }

    /// A project flow. `steps` is the flow-create step list.
    fn flow(&self, steps: Value) -> i64 {
        flows::create(&self.c, Some(self.project), &json!({"name": "F", "steps": steps})).unwrap()
    }

    async fn start(&self, flow: i64) -> String {
        engine::start(&self.engine, flow, FlowStart::default()).await.unwrap()
    }

    async fn until(&self, what: &str, f: impl Fn(&Connection) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(&self.c) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_run(&self, id: &str, want: FlowStatus) {
        self.until(&format!("run {want}"), |c| status_of(c, id) == want).await;
    }

    fn run(&self, id: &str) -> rustabars::model::FlowExecution {
        self.c.query_row("SELECT * FROM flow_executions WHERE id = ?1", [id], rustabars::model::FlowExecution::from_row).unwrap()
    }

    /// (id, status) of the run's rows at one stage, oldest first.
    fn stage(&self, run: &str, stage: i64) -> Vec<(i64, ExecStatus)> {
        let mut st = self
            .c
            .prepare("SELECT id, status FROM executions WHERE flow_execution_id = ?1 AND flow_step_index = ?2 ORDER BY id")
            .unwrap();
        st.query_map(params![run, stage], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn col<T: rusqlite::types::FromSql>(&self, id: i64, col: &str) -> T {
        self.c.query_row(&format!("SELECT {col} FROM executions WHERE id = ?1"), [id], |r| r.get(0)).unwrap()
    }

    fn used(&self, id: i64) -> Value {
        serde_json::from_str(&self.col::<String>(id, "variables_used")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn events(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(e) = self.rx.try_recv() {
            out.push(e);
        }
        out
    }
}

fn status_of(c: &Connection, id: &str) -> FlowStatus {
    c.query_row("SELECT status FROM flow_executions WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

fn step(item: i64, stage: i64) -> Value {
    json!({"checklist_item_id": item, "order_index": stage})
}

fn with(mut s: Value, key: &str, v: Value) -> Value {
    s[key] = v;
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stage_barrier() {
    let e = env();
    let slow = e.item("Slow", "sleep 1.5; echo slow");
    let fast = e.item("Fast", "echo fast");
    let next = e.item("Next", "echo next");
    let flow = e.flow(json!([step(slow, 0), step(fast, 0), step(next, 1)]));
    let run = e.start(flow).await;

    // The fast step finishes first; the barrier keeps stage 1 back until the slow one is done.
    e.until("fast step done", |c| {
        c.query_row("SELECT COUNT(*) FROM executions WHERE flow_execution_id = ?1 AND item_id = ?2 AND status = 'completed'", params![run, fast], |r| r.get::<_, i64>(0)).unwrap() == 1
    })
    .await;
    assert!(e.stage(&run, 1).is_empty(), "stage 1 must wait for the slow step");
    assert_eq!(status_of(&e.c, &run), FlowStatus::Running);

    e.wait_run(&run, FlowStatus::Completed).await;
    let rows = e.stage(&run, 1);
    assert_eq!(rows.len(), 1);
    let slow_done: String = e.c.query_row("SELECT completed_at FROM executions WHERE item_id = ?1", [slow], |r| r.get(0)).unwrap();
    let next_made: String = e.col(rows[0].0, "created_at");
    assert!(next_made >= slow_done, "stage 1 was created at {next_made}, before the slow step ended at {slow_done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_failure_stop_continue_skip_remaining() {
    let mut e = env();
    let bad = e.item("Bad", "exit 1");
    let bad2 = e.item("Bad2", "exit 3");
    let after = e.item("After", "echo after");

    // stop: the run fails, nothing after the stage runs.
    let flow = e.flow(json!([step(bad, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Failed).await;
    assert_eq!(e.run(&run).error.as_deref(), Some("Step 0 failed (on_failure=stop)"));
    assert!(e.stage(&run, 1).is_empty());
    assert!(e.run(&run).completed_at.is_some());
    assert!(e.events().iter().any(|ev| matches!(ev, Event::FlowFailed { flow_execution_id, error } if *flow_execution_id == run && error.contains("on_failure=stop"))));

    // continue: the next stage still runs and the run completes.
    let flow = e.flow(json!([with(step(bad, 0), "on_failure", json!("continue")), step(after, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    assert_eq!(e.stage(&run, 0)[0].1, ExecStatus::Failed);
    assert_eq!(e.stage(&run, 1).len(), 1);
    assert_eq!(e.run(&run).error, None);

    // skip_remaining: completed with an error text, later stages never run.
    let flow = e.flow(json!([with(step(bad, 0), "on_failure", json!("skip_remaining")), step(after, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    assert_eq!(e.run(&run).error.as_deref(), Some("Ended early at step 0 (skip_remaining after failure)"));
    assert!(e.stage(&run, 1).is_empty());
    assert!(e.events().iter().any(|ev| matches!(ev, Event::FlowCompleted { flow_execution_id } if *flow_execution_id == run)));

    // Parallel steps with different policies: the most severe one (stop) wins.
    let flow = e.flow(json!([with(step(bad, 0), "on_failure", json!("continue")), step(bad2, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Failed).await;
    assert!(e.stage(&run, 1).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_row_cancels_run() {
    let mut e = env();
    let long = e.item("Long", "sleep 30");
    let after = e.item("After", "echo after");
    let flow = e.flow(json!([step(long, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.until("row running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    let row = e.stage(&run, 0)[0].0;

    e.engine.cancel(row).unwrap();
    e.wait_run(&run, FlowStatus::Cancelled).await;
    assert!(e.stage(&run, 1).is_empty());
    assert!(e.events().iter().any(|ev| matches!(ev, Event::FlowFailed { flow_execution_id, .. } if *flow_execution_id == run)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_event_ignored() {
    let e = env();
    let long = e.item("Long", "sleep 30");
    let after = e.item("After", "echo after");
    let flow = e.flow(json!([step(long, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.until("row running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    let row = e.stage(&run, 0)[0].0;

    engine::cancel(&e.engine, &run).unwrap();
    assert_eq!(status_of(&e.c, &run), FlowStatus::Cancelled);

    // A stale "completed" event for a step of the cancelled run schedules nothing.
    e.c.execute("UPDATE executions SET status = 'completed' WHERE id = ?1", [row]).unwrap();
    e.engine.bus.send(Event::ExecutionStatus { execution_id: row, item_id: long, project_id: Some(e.project), status: ExecStatus::Completed }).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(e.stage(&run, 1).is_empty());
    assert_eq!(status_of(&e.c, &run), FlowStatus::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn condition_false_skips_step() {
    let e = env();
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let c = e.item("C", "echo c");
    let flow = e.flow(json!([step(a, 0), with(step(b, 1), "condition", json!("1 == 2")), step(c, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    let rows: Vec<i64> = e.stage(&run, 1).iter().map(|r| e.col::<i64>(r.0, "item_id")).collect();
    assert_eq!(rows, vec![c], "only the step whose condition holds runs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_skipped_stage_transparent() {
    let e = env();
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let c = e.item("C", "echo c");
    let flow = e.flow(json!([step(a, 0), with(step(b, 1), "condition", json!("1 == 2")), step(c, 2)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    assert!(e.stage(&run, 1).is_empty());
    assert_eq!(e.stage(&run, 2).len(), 1);

    // The last stage skipped: the run still completes.
    let flow = e.flow(json!([step(a, 0), with(step(b, 1), "condition", json!("1 == 2"))]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    assert!(e.stage(&run, 1).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_stage_skipped_advances() {
    let e = env();
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let flow = e.flow(json!([with(step(a, 0), "condition", json!("1 == 2")), step(b, 1)]));
    let run = e.start(flow).await;
    assert!(e.stage(&run, 0).is_empty());
    assert_eq!(e.stage(&run, 1).len(), 1);
    assert_eq!(status_of(&e.c, &run), FlowStatus::Running);
    e.wait_run(&run, FlowStatus::Completed).await;

    // Every stage skipped: completed at once, no rows.
    let flow = e.flow(json!([with(step(a, 0), "condition", json!("1 == 2")), with(step(b, 1), "condition", json!("1 == 2"))]));
    let before = e.count("SELECT COUNT(*) FROM executions");
    let run = e.start(flow).await;
    assert_eq!(status_of(&e.c, &run), FlowStatus::Completed);
    assert_eq!(e.count("SELECT COUNT(*) FROM executions"), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_item_skipped_and_empty_flow() {
    let e = env();
    let a = e.item("A", "echo a");
    e.c.execute("UPDATE checklist_items SET enabled = 0 WHERE id = ?1", [a]).unwrap();
    let flow = e.flow(json!([step(a, 0)]));
    let run = e.start(flow).await;
    assert_eq!(status_of(&e.c, &run), FlowStatus::Completed);
    assert_eq!(e.count("SELECT COUNT(*) FROM executions"), 0);

    let empty = e.flow(json!([]));
    let run = e.start(empty).await;
    let r = e.run(&run);
    assert_eq!(r.status, FlowStatus::Completed);
    assert!(r.completed_at.is_some() && r.started_at.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_is_atomic_and_unknown_flow_errors() {
    let e = env();
    let a = e.item("A", "echo a");
    let flow = e.flow(json!([step(a, 0)]));
    // A manual run of the same item is active: start is refused and leaves no run row behind.
    e.c.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'running', 'x')", [a]).unwrap();
    let err = engine::start(&e.engine, flow, FlowStart::default()).await.unwrap_err();
    assert!(err.downcast_ref::<AlreadyActive>().is_some(), "{err:#}");
    assert_eq!(e.count("SELECT COUNT(*) FROM flow_executions"), 0);
    assert_eq!(e.count("SELECT COUNT(*) FROM executions"), 1);

    let err = engine::start(&e.engine, 9999, FlowStart::default()).await.unwrap_err();
    assert_eq!(err.to_string(), "Flow 9999 not found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stage_schedule_atomic() {
    let e = env();
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    // Stage 1 runs the same item twice (same host scope): the second creation is refused.
    let flow = e.flow(json!([step(a, 0), step(b, 1), step(b, 1)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Failed).await;
    let err = e.run(&run).error.unwrap();
    assert!(err.starts_with("Stage 1 scheduling failed: "), "{err}");
    assert!(e.stage(&run, 1).is_empty(), "the half-built stage leaves no rows");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_override_used() {
    let e = env();
    // The item allows an hour; the step overrides it to one second (F19).
    let long = e.item_with("Long", "sleep 20", json!({}), 3600);
    let flow = e.flow(json!([with(step(long, 0), "timeout_override", json!(1))]));
    let started = Instant::now();
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Failed).await;
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(e.stage(&run, 0)[0].1, ExecStatus::Timeout);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stage_output_index() {
    let e = env();
    let words = json!({"words": "(\\w+)"});
    let a = e.item_with("A", "echo alpha beta", words.clone(), 3600);
    let b = e.item_with("B", "echo gamma", words, 3600);
    let c = e.item("C", "echo {x} {y} {z}");
    // Stage numbers and execution ids overlap: row ids are 1, 2, ... and so are stages 1, 2.
    // `{1.words[0]}` is stage 1's output (gamma), not execution 1's (alpha).
    let mapping = json!({"x": "{0.words[1]}", "y": "{1.words[0]}", "z": "{1.words}"});
    let flow = e.flow(json!([step(a, 0), step(b, 1), with(step(c, 2), "input_mapping", mapping)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    let last = e.stage(&run, 2)[0].0;
    assert_eq!(e.col::<String>(last, "stdout").trim(), "beta gamma gamma");
    assert_eq!(e.stage(&run, 0)[0].0, 1, "the collision case: execution 1 is stage 0's row");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn item_name_reference_and_unresolved_mapping_skipped_and_parser() {
    let e = env();
    let a = e.item_with("Scan", "echo alpha beta", json!({"words": "(\\w+)"}), 3600);
    let b = e.item("B", "echo {b}");
    let mapping = json!({
        "a": "{0.nope}",
        "b": {"source": "{Scan.words}", "parser": "(b\\w+)"},
    });
    let flow = e.flow(json!([step(a, 0), with(step(b, 1), "input_mapping", mapping)]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;
    let row = e.stage(&run, 1)[0].0;
    let used = e.used(row);
    assert!(used.get("a").is_none(), "an unresolved mapping is skipped: {used}");
    assert_eq!(used["b"], json!(["beta"]), "the parser result replaces the raw text");
    assert_eq!(used["flow_id"], json!(flow));
    assert_eq!(used["project_id"], json!(e.project));
    assert_eq!(e.col::<String>(row, "stdout").trim(), "beta");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_between_stages_then_resume() {
    // F2. No listener yet: stage 0 ends and nothing schedules stage 1, which is "between stages".
    let e = env_with(false);
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let flow = e.flow(json!([step(a, 0), step(b, 1)]));
    let run = e.start(flow).await;
    e.until("stage 0 done", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'completed'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    assert!(e.stage(&run, 1).is_empty());

    engine::pause(&e.engine, &run).unwrap();
    let r = e.run(&run);
    assert_eq!(r.status, FlowStatus::Paused);
    assert_eq!(r.paused_at_step, Some(0), "a pause between stages still records the stage");

    let _listener = engine::spawn_listener(Arc::clone(&e.engine));
    engine::resume(&e.engine, &run).await.unwrap();
    e.wait_run(&run, FlowStatus::Completed).await;
    assert_eq!(e.stage(&run, 1).len(), 1);
    assert_eq!(e.stage(&run, 0).len(), 1, "the finished stage is not run again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_during_stage_then_resume() {
    let e = env();
    let flag = e.dir.join("go");
    let gate = e.item("Gate", &format!("if [ -f {} ]; then echo ok; else sleep 30; fi", flag.display()));
    let after = e.item("After", "echo after");
    let flow = e.flow(json!([step(gate, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.until("gate running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;

    engine::pause(&e.engine, &run).unwrap();
    let r = e.run(&run);
    assert_eq!((r.status, r.paused_at_step), (FlowStatus::Paused, Some(0)));
    let old = e.stage(&run, 0)[0].0;
    assert_eq!(e.col::<ExecStatus>(old, "status"), ExecStatus::Cancelled);
    // Let the killed process finish; a paused run stays paused whatever its events say.
    e.until("old process finalized", |c| c.query_row("SELECT stderr FROM executions WHERE id = ?1", [old], |r| r.get::<_, String>(0)).unwrap().contains("[Cancelled]")).await;
    assert_eq!(status_of(&e.c, &run), FlowStatus::Paused);

    std::fs::write(&flag, "").unwrap();
    engine::resume(&e.engine, &run).await.unwrap();
    // The resumed stage ends, its old cancelled row is superseded and does not cancel the run.
    e.wait_run(&run, FlowStatus::Completed).await;
    let rows = e.stage(&run, 0);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, ExecStatus::Cancelled);
    assert_eq!(rows[1].1, ExecStatus::Completed);
    assert_eq!(e.stage(&run, 1).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_advances_past_skipped() {
    let e = env();
    let long = e.item("Long", "sleep 30");
    let after = e.item("After", "echo after");
    let flow = e.flow(json!([step(long, 0), step(after, 1)]));
    let run = e.start(flow).await;
    e.until("running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    engine::pause(&e.engine, &run).unwrap();

    // The paused step's condition is now false: resume moves on to stage 1.
    e.c.execute("UPDATE flow_steps SET condition = '1 == 2' WHERE flow_id = ?1 AND order_index = 0", [flow]).unwrap();
    engine::resume(&e.engine, &run).await.unwrap();
    e.wait_run(&run, FlowStatus::Completed).await;
    assert_eq!(e.stage(&run, 1).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_and_state_guards() {
    let mut e = env();
    let long = e.item("Long", "sleep 30");
    let flow = e.flow(json!([step(long, 0)]));
    let run = e.start(flow).await;
    e.until("running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;

    // Resume only from paused.
    let err = engine::resume(&e.engine, &run).await.unwrap_err();
    assert_eq!(err.to_string(), "Cannot resume flow in 'running' state");
    e.events();

    engine::cancel(&e.engine, &run).unwrap();
    let r = e.run(&run);
    assert_eq!(r.status, FlowStatus::Cancelled);
    assert!(r.completed_at.is_some());
    let row = e.stage(&run, 0)[0].0;
    assert_eq!(e.col::<ExecStatus>(row, "status"), ExecStatus::Cancelled);
    assert!(e.col::<String>(row, "stderr").contains("Flow execution stopped by user."));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!e.events().iter().any(|ev| matches!(ev, Event::FlowFailed { .. } | Event::FlowCompleted { .. })), "stop sends no flow event");

    // A terminal run is never touched again.
    assert_eq!(engine::cancel(&e.engine, &run).unwrap_err().to_string(), "Cannot stop flow in 'cancelled' state");
    assert_eq!(engine::pause(&e.engine, &run).unwrap_err().to_string(), "Cannot pause flow in 'cancelled' state");
    assert_eq!(engine::resume(&e.engine, &run).await.unwrap_err().to_string(), "Cannot resume flow in 'cancelled' state");
    assert_eq!(engine::pause(&e.engine, "nope").unwrap_err().to_string(), "Flow execution not found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_race_consistent() {
    let e = env();
    let a = e.item("A", "true");
    let b = e.item("B", "sleep 30");
    let flow = e.flow(json!([step(a, 0), step(b, 1)]));
    for _ in 0..6 {
        let run = e.start(flow).await;
        // Pause while stage 0 may be completing and stage 1 being scheduled.
        tokio::time::sleep(Duration::from_millis(40)).await;
        if engine::pause(&e.engine, &run).is_ok() {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let live: i64 = e.c.query_row("SELECT COUNT(*) FROM executions WHERE flow_execution_id = ?1 AND status IN ('pending','running')", [&run], |r| r.get(0)).unwrap();
            assert_eq!((status_of(&e.c, &run), live), (FlowStatus::Paused, 0), "a paused run has no live rows");
        }
        let _ = engine::cancel(&e.engine, &run);
        e.until("quiet", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status IN ('pending','running')", [], |r| r.get::<_, i64>(0)).unwrap() == 0).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_cancel_scoped_and_notified() {
    let mut e = env();
    let x = e.item("X", "echo x");
    let flow = e.flow(json!([step(x, 0)]));
    let other = e.flow(json!([step(x, 0)]));
    let h1 = common::seed_host(&e.c, e.project, "10.0.0.1");
    let h2 = common::seed_host(&e.c, e.project, "10.0.0.2");
    let run_row = |id: &str, flow: i64| {
        e.c.execute("INSERT INTO flow_executions (id, flow_id, status) VALUES (?1, ?2, 'running')", params![id, flow]).unwrap();
    };
    run_row("old-same", flow);
    run_row("old-same-2", flow);
    run_row("old-other", other);
    let row = |host: Option<i64>, run: Option<&str>| -> i64 {
        e.c.execute(
            "INSERT INTO executions (item_id, host_id, status, command, flow_execution_id, flow_step_index) VALUES (?1, ?2, 'running', 'x', ?3, ?4)",
            params![x, host, run, run.map(|_| 0)],
        )
        .unwrap();
        e.c.last_insert_rowid()
    };
    let stale = row(None, Some("old-same"));
    let other_host = row(Some(h1), Some("old-same-2"));
    let other_flow = row(Some(h2), Some("old-other"));
    let manual = row(Some(h2), None);
    e.events();

    let run = e.start(flow).await;
    let status = |id| e.col::<ExecStatus>(id, "status");
    assert_eq!(status(stale), ExecStatus::Cancelled);
    assert!(e.col::<String>(stale, "stderr").contains("[Auto-cancelled] Superseded by new flow execution."));
    assert_eq!([status(other_host), status(other_flow), status(manual)], [ExecStatus::Running; 3], "other hosts, flows and manual runs survive");
    assert!(e.events().iter().any(|ev| matches!(ev, Event::ExecutionStatus { execution_id, status: ExecStatus::Cancelled, .. } if *execution_id == stale)));
    // The superseded run notices its cancelled row and ends cancelled; the new run is unaffected.
    e.wait_run("old-same", FlowStatus::Cancelled).await;
    e.wait_run(&run, FlowStatus::Completed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_target_resolution_and_roe() {
    let e = env();
    let a = e.item("A", "echo a");
    let flow = e.flow(json!([step(a, 0)]));
    let h1 = common::seed_host(&e.c, e.project, "10.0.0.1");
    let _h2 = common::seed_host(&e.c, e.project, "10.0.0.2");
    let h3 = common::seed_host(&e.c, e.project, "10.0.0.3");
    rustabars::hosts::set_excluded(&e.c, &[h3], true).unwrap();

    // Nothing given: every live, non-excluded host.
    let run = e.start(flow).await;
    assert_eq!(e.run(&run).targets, json!(["10.0.0.1", "10.0.0.2"]));
    e.wait_run(&run, FlowStatus::Completed).await;

    // `target` goes first; excluded targets are dropped and an excluded `target` is replaced.
    let s = FlowStart { target: Some("10.9.9.9".into()), targets: vec!["10.0.0.1".into(), "10.0.0.3".into()], ..FlowStart::default() };
    let run = engine::start(&e.engine, flow, s).await.unwrap();
    let r = e.run(&run);
    assert_eq!(r.targets, json!(["10.9.9.9", "10.0.0.1"]));
    assert_eq!(r.target.as_deref(), Some("10.9.9.9"));
    e.wait_run(&run, FlowStatus::Completed).await;
    let s = FlowStart { target: Some("10.0.0.3".into()), targets: vec!["10.0.0.1".into()], ..FlowStart::default() };
    let run = engine::start(&e.engine, flow, s).await.unwrap();
    assert_eq!(e.run(&run).target.as_deref(), Some("10.0.0.1"));
    e.wait_run(&run, FlowStatus::Completed).await;

    // An excluded flow host is refused.
    let s = FlowStart { host_id: Some(h3), ..FlowStart::default() };
    assert_eq!(engine::start(&e.engine, flow, s).await.unwrap_err().to_string(), "Flow host is excluded from scope");
    // A given host is enough: no auto-resolution.
    let s = FlowStart { host_id: Some(h1), ..FlowStart::default() };
    let run = engine::start(&e.engine, flow, s).await.unwrap();
    assert_eq!(e.run(&run).targets, json!([]));
    e.wait_run(&run, FlowStatus::Completed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn base_vars_and_target_injection() {
    let e = env();
    let a = e.item("A", "echo {who} {target}");
    let flow = e.flow(json!([step(a, 0)]));
    rustabars::variables::upsert(&e.c, e.project, "who", &json!("project"), "string", None, None).unwrap();
    rustabars::variables::upsert(&e.c, e.project, "other", &json!("kept"), "string", None, None).unwrap();
    // Request variables override project ones; an empty request value is ignored.
    let vars = json!({"who": "request", "other": ""}).as_object().cloned().unwrap();
    let s = FlowStart { variables: vars, targets: vec!["10.0.0.5".into()], ..FlowStart::default() };
    let run = engine::start(&e.engine, flow, s).await.unwrap();
    e.wait_run(&run, FlowStatus::Completed).await;
    let row = e.stage(&run, 0)[0].0;
    let used = e.used(row);
    assert_eq!((used["who"].as_str(), used["other"].as_str()), (Some("request"), Some("kept")));
    assert_eq!((used["target"].as_str(), used["targets"].clone()), (Some("10.0.0.5"), json!(["10.0.0.5"])));
    assert_eq!(e.col::<String>(row, "stdout").trim(), "request 10.0.0.5");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_target_modes() {
    let e = env();
    let host = |ip: &str, tags: Value| {
        let h = common::seed_host(&e.c, e.project, ip);
        e.c.execute("UPDATE hosts SET tags = ?1 WHERE id = ?2", params![tags.to_string(), h]).unwrap();
        h
    };
    host("10.0.0.1", json!(["web"]));
    host("10.0.0.2", json!(["db"]));
    let excluded = host("10.0.0.3", json!(["web"]));
    rustabars::hosts::set_excluded(&e.c, &[excluded], true).unwrap();
    let inherit = e.item("Inherit", "echo i");
    let all = e.item("All", "echo a");
    let filtered = e.item("Filtered", "echo f");
    let mapped = e.item("Mapped", "echo m");
    let steps = json!([
        step(inherit, 0),
        with(step(all, 0), "target_mode", json!("all")),
        with(with(step(filtered, 0), "target_mode", json!("filtered")), "target_filter", json!({"tags": ["web"]})),
        // The step's own target mapping wins over every mode.
        with(with(step(mapped, 0), "target_mode", json!("all")), "input_mapping", json!({"targets": "10.5.5.5"})),
    ]);
    let flow = e.flow(steps);
    let s = FlowStart { targets: vec!["10.9.9.9".into()], ..FlowStart::default() };
    let run = engine::start(&e.engine, flow, s).await.unwrap();
    e.wait_run(&run, FlowStatus::Completed).await;

    let used = |item: i64| {
        let row = e.c.query_row("SELECT id FROM executions WHERE flow_execution_id = ?1 AND item_id = ?2", params![run, item], |r| r.get(0)).unwrap();
        (e.used(row), e.col::<Option<i64>>(row, "host_id"))
    };
    assert_eq!(used(inherit).0["targets"], json!(["10.9.9.9"]));
    assert_eq!(used(all).0["targets"], json!(["10.0.0.1", "10.0.0.2"]), "all live, non-excluded hosts");
    assert_eq!(used(all).0["target"], json!("10.0.0.1"));
    assert_eq!(used(filtered).0["targets"], json!(["10.0.0.1"]), "tag filter, excluded host left out");
    assert_eq!(used(mapped).0["targets"], json!("10.5.5.5"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_stage_aggregates_children() {
    let e = env();
    let ip = json!({"ip": "(\\d+\\.\\d+\\.\\d+\\.\\d+)"});
    let scan = e.item_with("Scan", "echo seen {target}", ip, 3600);
    let after = e.item("After", "echo {ips}");
    // Two targets in `target` and no `targets`: the orchestrator fans out one child each.
    let flow = e.flow(json!([
        with(step(scan, 0), "input_mapping", json!({"target": "10.0.0.1 10.0.0.2 10.0.0.1"})),
        with(step(after, 1), "input_mapping", json!({"ips": "{0.ip}", "target": "10.0.0.9"})),
    ]));
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Completed).await;

    // One parent row plus children carry the stage; the next stage ran exactly once.
    assert_eq!(e.stage(&run, 1).len(), 1);
    let row = e.stage(&run, 1)[0].0;
    // Children run concurrently, so their order is not fixed; each address appears once.
    let out = e.col::<String>(row, "stdout");
    let mut ips: Vec<&str> = out.split_whitespace().collect();
    ips.sort_unstable();
    assert_eq!(ips, vec!["10.0.0.1", "10.0.0.2"], "children flattened and deduplicated");
    // The batch bookkeeping of stage 0 is not carried into later stages.
    let used = e.used(row);
    for key in ["is_batch_parent", "parent_execution_id", "target_count"] {
        assert!(used.get(key).is_none(), "{key} leaked into {used}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_status_and_list_runs() {
    let e = env();
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let skipped = e.item("S", "echo s");
    let flow = e.flow(json!([step(a, 0), step(b, 0), with(step(skipped, 1), "condition", json!("1 == 2"))]));
    let r1 = e.start(flow).await;
    e.wait_run(&r1, FlowStatus::Completed).await;
    let r2 = e.start(flow).await;
    e.wait_run(&r2, FlowStatus::Completed).await;

    let st = engine::run_status(&e.c, &r1).unwrap();
    assert_eq!(st.run.id, r1);
    let full = flows::get(&e.c, flow).unwrap();
    // One entry per step, in step order; parallel steps of a stage have their own status.
    let ids: Vec<i64> = st.steps.iter().map(|s| s.step_id).collect();
    assert_eq!(ids, full.steps.iter().map(|(s, _)| s.id).collect::<Vec<_>>());
    assert_eq!(st.steps[0].status, Some(ExecStatus::Completed));
    assert_eq!(st.steps[1].status, Some(ExecStatus::Completed));
    assert_ne!(st.steps[0].execution_id, st.steps[1].execution_id);
    assert_eq!(st.steps[0].exit_code, Some(0));
    assert!(st.steps[0].started_at.is_some() && st.steps[0].completed_at.is_some());
    assert_eq!(st.steps[2].status, None, "a skipped step has no run");
    assert_eq!(engine::step_statuses(&e.c, &r1).unwrap(), st.steps.iter().map(|s| (s.step_id, s.status)).collect::<Vec<_>>());

    // Newest run first.
    let runs = engine::list_runs(&e.c, flow).unwrap();
    assert_eq!(runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec![r2.as_str(), r1.as_str()]);
    assert!(engine::run_status(&e.c, "nope").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_runs_latest_50() {
    let e = env();
    let a = e.item("A", "echo a");
    let flow = e.flow(json!([step(a, 0)]));
    for i in 0..55 {
        e.c.execute(
            "INSERT INTO flow_executions (id, flow_id, status, created_at) VALUES (?1, ?2, 'completed', ?3)",
            params![format!("run-{i:02}"), flow, format!("2026-01-01 00:00:{:02}.000", i % 60)],
        )
        .unwrap();
    }
    let runs = engine::list_runs(&e.c, flow).unwrap();
    assert_eq!(runs.len(), 50);
    assert_eq!(runs[0].id, "run-54");
    assert_eq!(runs[49].id, "run-05");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handler_error_fails_the_run() {
    let e = env();
    let slow = e.item("Slow", "echo done");
    let after = e.item("After", "echo after");
    let flow = e.flow(json!([step(slow, 0), step(after, 1)]));
    // A text exit code (the engine reads a number) makes evaluating the stage fail once it ends.
    e.c.execute_batch(
        "CREATE TRIGGER bad_exit AFTER UPDATE OF status ON executions WHEN NEW.status = 'completed'
         BEGIN UPDATE executions SET exit_code = 'abc' WHERE id = NEW.id; END",
    )
    .unwrap();
    let run = e.start(flow).await;
    e.wait_run(&run, FlowStatus::Failed).await;
    let error = e.run(&run).error.unwrap();
    assert!(error.starts_with("Flow engine error at stage 0"), "{error}");
    assert!(e.stage(&run, 1).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_row_process_is_stopped() {
    let e = env();
    let long = e.item("Long", "sleep 30");
    let flow = e.flow(json!([step(long, 0)]));
    let first = e.start(flow).await;
    e.until("running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    let old = e.stage(&first, 0)[0].0;
    let second = e.start(flow).await;
    // The old row was cancelled by the new run and its process got the cancel too.
    e.until("old process stopped", |c| {
        c.query_row("SELECT stderr FROM executions WHERE id = ?1", [old], |r| r.get::<_, String>(0)).unwrap().contains("[Cancelled]")
    })
    .await;
    e.wait_run(&first, FlowStatus::Cancelled).await;
    engine::cancel(&e.engine, &second).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_scheduling_failure_is_returned() {
    let e = env();
    let long = e.item("Long", "sleep 30");
    let flow = e.flow(json!([step(long, 0)]));
    let run = e.start(flow).await;
    e.until("running", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    engine::pause(&e.engine, &run).unwrap();
    // Somebody started the same item by hand meanwhile: the stage cannot be re-created.
    e.c.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'running', 'x')", [long]).unwrap();
    let err = engine::resume(&e.engine, &run).await.unwrap_err();
    assert!(err.to_string().starts_with("Stage 0 scheduling failed"), "{err:#}");
    assert_eq!(status_of(&e.c, &run), FlowStatus::Failed);
    assert!(e.run(&run).error.unwrap().starts_with("Stage 0 scheduling failed: "));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_parser_does_not_hold_the_write_lock() {
    let e = env();
    let a = e.item("A", "echo a");
    let mapping = json!({"x": {"source": "hello", "parser": "cmd:sleep 1.5; echo parsed"}});
    let flow = e.flow(json!([with(step(a, 0), "input_mapping", mapping)]));
    let engine = Arc::clone(&e.engine);
    let starting = tokio::spawn(async move { engine::start(&engine, flow, FlowStart::default()).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    // The extractor is still running; another writer must get through at once.
    let other = db::open(&e.engine.paths.db_file()).unwrap();
    other.busy_timeout(Duration::from_millis(100)).unwrap();
    other.execute("UPDATE projects SET description = 'x' WHERE id = ?1", [e.project]).unwrap();
    let run = starting.await.unwrap().unwrap();
    e.wait_run(&run, FlowStatus::Completed).await;
}

/// The bus is far smaller than the burst: the listener lags, loses the stage-end event and has
/// to find the finished stage by looking at the running runs again.
#[tokio::test(flavor = "current_thread")]
async fn lagged_listener_recovers() {
    let e = env_on(tokio::sync::broadcast::channel(8).0, false);
    let a = e.item("A", "echo a");
    let b = e.item("B", "echo b");
    let flow = e.flow(json!([step(a, 0), step(b, 1)]));
    let run = e.start(flow).await;
    e.until("stage 0 done", |c| c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'completed'", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    assert!(e.stage(&run, 1).is_empty());

    // Subscribed now; the listener task cannot run before the next await, so the burst overflows it.
    let _listener = engine::spawn_listener(Arc::clone(&e.engine));
    for i in 0..100 {
        let _ = e.engine.bus.send(Event::Output { execution_id: 1, stderr: false, line: format!("{i}\n") });
    }
    e.wait_run(&run, FlowStatus::Completed).await;
    assert_eq!(e.stage(&run, 1).len(), 1);
}
