mod common;

use rusqlite::{Connection, params};
use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::{AlreadyActive, Engine, ExecRequest};
use rustabars::model::ExecStatus;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

struct Env {
    engine: Arc<Engine>,
    c: Connection,
    project: i64,
    rx: broadcast::Receiver<Event>,
}

/// A file database (the engine opens its own connections), one project whose folder exists.
fn env() -> Env {
    let root = common::tmp("batch");
    let paths = Paths::under(&root);
    paths.ensure().unwrap();
    let c = db::open(&paths.db_file()).unwrap();
    let project = common::seed_project(&c, "P");
    let dir = root.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    c.execute("UPDATE projects SET extra_data = ?1 WHERE id = ?2", params![json!({"project_path": dir}).to_string(), project]).unwrap();
    let bus = events::bus();
    let rx = bus.subscribe();
    let engine = Engine::new(paths, bus);
    Env { engine, c, project, rx }
}

impl Env {
    fn item(&self, command: &str) -> i64 {
        common::seed_item(&self.c, Some(self.project), command)
    }

    fn req(&self, item: i64, vars: Value) -> ExecRequest {
        ExecRequest {
            item_id: item,
            host_id: None,
            variables: vars.as_object().cloned().unwrap_or_default(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: None,
        }
    }

    fn col<T: rusqlite::types::FromSql>(&self, id: i64, col: &str) -> T {
        self.c.query_row(&format!("SELECT {col} FROM executions WHERE id = ?1"), [id], |r| r.get(0)).unwrap()
    }

    fn status(&self, id: i64) -> ExecStatus {
        self.col(id, "status")
    }

    /// Children of a batch parent, oldest first.
    fn children(&self, parent: i64) -> Vec<i64> {
        let mut st = self
            .c
            .prepare("SELECT id FROM executions WHERE json_extract(variables_used, '$.parent_execution_id') = ?1 ORDER BY id")
            .unwrap();
        st.query_map([parent], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// Commands of the children of a batch parent, sorted.
    fn commands(&self, parent: i64) -> Vec<String> {
        let mut out: Vec<String> = self.children(parent).iter().map(|k| self.col(*k, "command")).collect();
        out.sort();
        out
    }

    fn events(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(e) = self.rx.try_recv() {
            out.push(e);
        }
        out
    }

    async fn until(&self, what: &str, f: impl Fn(&Connection) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(&self.c) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn count(&self, sql: &str) -> i64 {
        self.c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn active_count(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM executions WHERE status IN ('pending', 'running')")
    }
}

fn status_events(events: &[Event], id: i64) -> Vec<ExecStatus> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ExecutionStatus { execution_id, status, .. } if *execution_id == id => Some(*status),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_one_child_per_target() {
    let mut e = env();
    let item = e.item("echo scan {target}");
    let live = common::seed_host(&e.c, e.project, "10.0.0.2");
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.2 10.0.0.3", "port": 80}))).await.unwrap();

    // Parent summary.
    assert_eq!(e.status(parent), ExecStatus::Completed);
    assert_eq!(e.col::<String>(parent, "command"), "Batch Execution: 3 targets (concurrency=5)");
    assert_eq!(e.col::<i64>(parent, "exit_code"), 0);
    assert_eq!(e.col::<String>(parent, "stdout"), "Batch execution completed. 3/3 successful.");
    let used: Value = serde_json::from_str(&e.col::<String>(parent, "variables_used")).unwrap();
    assert_eq!((used["is_batch_parent"].clone(), used["target_count"].clone()), (json!(true), json!(3)));
    assert_eq!(used["port"], json!(80));

    // One child per target, each a normal run bound to a host with its ip.
    // Children start together, so their ids are not in target order: look each up by command.
    let kids = e.children(parent);
    assert_eq!(kids.len(), 3);
    let mut hosts = Vec::new();
    for ip in ["10.0.0.1", "10.0.0.2", "10.0.0.3"] {
        let kid = kids.iter().find(|k| e.col::<String>(**k, "command") == format!("echo scan {ip}")).copied().expect("child for target");
        assert_eq!(e.status(kid), ExecStatus::Completed);
        assert_eq!(e.col::<String>(kid, "command"), format!("echo scan {ip}"));
        assert_eq!(e.col::<String>(kid, "stdout"), format!("scan {ip}\n"));
        let used: Value = serde_json::from_str(&e.col::<String>(kid, "variables_used")).unwrap();
        assert_eq!((used["target"].clone(), used["parent_execution_id"].clone(), used["port"].clone()), (json!(ip), json!(parent), json!(80)));
        let host: i64 = e.col(kid, "host_id");
        let host_ip: String = e.c.query_row("SELECT ip_address FROM hosts WHERE id = ?1", [host], |r| r.get(0)).unwrap();
        assert_eq!(host_ip, ip);
        hosts.push(host);
    }
    // The existing host was bound, the other two were created.
    assert_eq!(hosts[1], live);
    let created: Vec<String> = e
        .c
        .prepare("SELECT json_extract(extra_data, '$.discovery_method') || '/' || status FROM hosts WHERE id != ?1 ORDER BY id")
        .unwrap()
        .query_map([live], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(created, vec!["batch_execution_target/unknown"; 2]);

    // Events: host_created for the two new hosts, child lifecycles, parent running then completed.
    let events = e.events();
    assert_eq!(events.iter().filter(|ev| matches!(ev, Event::HostCreated { .. })).count(), 2);
    for kid in &kids {
        let seen = status_events(&events, *kid);
        assert_eq!((seen.first(), seen.last()), (Some(&ExecStatus::Pending), Some(&ExecStatus::Completed)));
    }
    let seen = status_events(&events, parent);
    assert_eq!((seen.first(), seen.last()), (Some(&ExecStatus::Pending), Some(&ExecStatus::Completed)));
    assert!(seen.contains(&ExecStatus::Running));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_host_lookup_ignores_deleted() {
    let e = env();
    let item = e.item("echo {target}");
    let dead = common::seed_host(&e.c, e.project, "10.0.0.1");
    e.c.execute("UPDATE hosts SET deleted_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = ?1", [dead]).unwrap();
    let parent = e.engine.execute(e.req(item, json!({"target": ["10.0.0.1", "10.0.0.2"]}))).await.unwrap();
    let kids = e.children(parent);
    let bound: i64 = e.col(kids[0], "host_id");
    assert_ne!(bound, dead);
    let deleted: Option<String> = e.c.query_row("SELECT deleted_at FROM hosts WHERE id = ?1", [bound], |r| r.get(0)).unwrap();
    assert_eq!(deleted, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_dedupes_targets() {
    let e = env();
    let item = e.item("echo {target}");
    // F18: Python's second child collided with the first on the same host and failed.
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.2 10.0.0.1 10.0.0.2 10.0.0.3"}))).await.unwrap();
    assert_eq!(e.status(parent), ExecStatus::Completed);
    assert_eq!(e.col::<String>(parent, "command"), "Batch Execution: 3 targets (concurrency=5)");
    assert_eq!(e.col::<String>(parent, "stdout"), "Batch execution completed. 3/3 successful.");
    assert_eq!(e.commands(parent), ["echo 10.0.0.1", "echo 10.0.0.2", "echo 10.0.0.3"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn targets_placeholder_writes_file_runs_once() {
    let e = env();
    let item = e.item("cat {targets}");
    let id = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.2"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n10.0.0.2\n");
    assert!(e.children(id).is_empty());
    assert_eq!(e.count("SELECT COUNT(*) FROM executions"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_child_fails_parent_and_output_aggregates() {
    let e = env();
    let item = e.item("echo got:{target}; test {target} != 10.0.0.2");
    e.c.execute("UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2", params![json!({"got": "got:(\\S+)"}).to_string(), item]).unwrap();
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.2 10.0.0.3"}))).await.unwrap();
    assert_eq!(e.status(parent), ExecStatus::Failed);
    assert_eq!(e.col::<i64>(parent, "exit_code"), 1);
    assert_eq!(e.col::<String>(parent, "stdout"), "Batch execution finished. 2/3 successful, 1 failed.");
    let parsed: Value = serde_json::from_str(&e.col::<String>(parent, "parsed_output")).unwrap();
    assert_eq!(parsed["got"]["data_type"], json!("list"));
    // One entry per child (each child's value is itself a list), in child order.
    let mut got: Vec<String> = parsed["got"]["value"].as_array().unwrap().iter().map(|v| v[0].as_str().unwrap().to_string()).collect();
    got.sort();
    assert_eq!(got, ["10.0.0.1", "10.0.0.2", "10.0.0.3"]);
    // The parent itself is never parsed into output rows.
    let own = format!("SELECT COUNT(*) FROM execution_outputs WHERE execution_id = {parent}");
    assert_eq!(e.count(&own), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn excluded_target_never_gets_a_child() {
    let e = env();
    let item = e.item("echo {target}");
    let ex = common::seed_host(&e.c, e.project, "10.0.0.9");
    e.c.execute("UPDATE hosts SET excluded = 1 WHERE id = ?1", [ex]).unwrap();
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.9 10.0.0.2"}))).await.unwrap();
    assert_eq!(e.col::<String>(parent, "command"), "Batch Execution: 2 targets (concurrency=5)");
    assert_eq!(e.status(parent), ExecStatus::Completed);
    assert_eq!(e.commands(parent), ["echo 10.0.0.1", "echo 10.0.0.2"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_command_naming_an_excluded_host_is_refused() {
    // F13 holds on the child path: the child's own run checks its rendered command.
    let e = env();
    let item = e.item("echo {target} 10.0.0.9");
    let ex = common::seed_host(&e.c, e.project, "10.0.0.9");
    e.c.execute("UPDATE hosts SET excluded = 1 WHERE id = ?1", [ex]).unwrap();
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.0.1 10.0.0.2"}))).await.unwrap();
    assert_eq!(e.status(parent), ExecStatus::Failed);
    assert_eq!(e.col::<String>(parent, "stdout"), "Batch execution finished. 0/2 successful, 2 failed.");
    for kid in e.children(parent) {
        assert_eq!(e.status(kid), ExecStatus::Failed);
        assert!(e.col::<String>(kid, "stderr").contains("excluded"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_runs_five_children_at_a_time() {
    let e = env();
    let item = e.item("sleep 0.4");
    let targets: Vec<String> = (1..=12).map(|i| format!("10.0.1.{i}")).collect();
    let engine = Arc::clone(&e.engine);
    let req = e.req(item, json!({"target": targets}));
    let run = tokio::spawn(async move { engine.execute(req).await.unwrap() });
    let mut peak = 0;
    while !run.is_finished() {
        peak = peak.max(e.count(
            "SELECT COUNT(*) FROM executions WHERE status = 'running' AND json_extract(variables_used, '$.parent_execution_id') IS NOT NULL",
        ));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let parent = run.await.unwrap();
    assert_eq!(e.status(parent), ExecStatus::Completed);
    assert!((2..=5).contains(&peak), "peak {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_batch_cancels_children() {
    let mut e = env();
    let item = e.item("sleep 30");
    // 8 targets: 5 run, 3 wait for a batch slot.
    let targets: Vec<String> = (1..=8).map(|i| format!("10.0.2.{i}")).collect();
    let parent = e.engine.start(e.req(item, json!({"target": targets}))).unwrap();
    e.until("five children running", |c| {
        c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running' AND id != ?1", [parent], |r| r.get::<_, i64>(0)).unwrap() == 5
    })
    .await;

    let t = Instant::now();
    e.engine.cancel_batch(parent).unwrap();
    e.until("everything to stop", |c| {
        c.query_row("SELECT COUNT(*) FROM executions WHERE status IN ('pending', 'running')", [], |r| r.get::<_, i64>(0)).unwrap() == 0
    })
    .await;
    assert!(t.elapsed() < Duration::from_secs(10));
    // The batch runner rewrites the parent once its children are gone.
    e.until("parent summary", |c| {
        c.query_row("SELECT stderr FROM executions WHERE id = ?1", [parent], |r| r.get::<_, Option<String>>(0)).unwrap().as_deref()
            == Some("Batch execution cancelled by user.")
    })
    .await;

    assert_eq!(e.status(parent), ExecStatus::Cancelled);
    assert!(e.col::<String>(parent, "stdout").starts_with("Cancelled after "));
    let kids = e.children(parent);
    assert!(kids.len() >= 5 && kids.len() <= 8);
    for kid in &kids {
        assert_eq!(e.status(*kid), ExecStatus::Cancelled, "child {kid}");
    }
    let events = e.events();
    // (The runner's own closing event may still be in flight; the kill sent one already.)
    assert!(status_events(&events, parent).contains(&ExecStatus::Cancelled));
    for kid in &kids {
        assert!(status_events(&events, *kid).contains(&ExecStatus::Cancelled));
    }
    // Nothing left to do is not an error; an unknown parent is.
    e.engine.cancel_batch(parent).unwrap();
    assert!(e.engine.cancel_batch(9999).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_cancel_of_the_parent_stops_the_children() {
    let e = env();
    let item = e.item("sleep 30");
    let parent = e.engine.start(e.req(item, json!({"target": "10.0.3.1 10.0.3.2"}))).unwrap();
    e.until("children running", |c| {
        c.query_row("SELECT COUNT(*) FROM executions WHERE status = 'running' AND id != ?1", [parent], |r| r.get::<_, i64>(0)).unwrap() == 2
    })
    .await;
    e.engine.cancel(parent).unwrap();
    e.until("all stopped", |c| {
        c.query_row("SELECT COUNT(*) FROM executions WHERE status IN ('pending', 'running')", [], |r| r.get::<_, i64>(0)).unwrap() == 0
    })
    .await;
    assert_eq!(e.status(parent), ExecStatus::Cancelled);
    for kid in e.children(parent) {
        assert_eq!(e.status(kid), ExecStatus::Cancelled);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_parallel_limit_10() {
    let e = env();
    let reqs: Vec<ExecRequest> = (0..30).map(|_| e.req(e.item("sleep 0.3"), json!({}))).collect();
    let engine = Arc::clone(&e.engine);
    let run = tokio::spawn(async move { engine.execute_bulk(reqs, false).await });
    let mut peak = 0;
    while !run.is_finished() {
        peak = peak.max(e.active_count());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let ids = run.await.unwrap().unwrap();
    assert_eq!(ids.len(), 30);
    assert!((2..=10).contains(&peak), "peak {peak}");
    for id in ids {
        assert_eq!(e.status(id), ExecStatus::Completed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_returns_ids_in_input_order() {
    let e = env();
    let slow = e.item("sleep 0.5; echo slow");
    let fast = e.item("echo fast");
    let ids = e.engine.execute_bulk(vec![e.req(slow, json!({})), e.req(fast, json!({}))], false).await.unwrap();
    assert_eq!(e.col::<String>(ids[0], "stdout"), "slow\n");
    assert_eq!(e.col::<String>(ids[1], "stdout"), "fast\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_sequential_chains_output() {
    let e = env();
    let first = e.item("echo token=abc123");
    e.c.execute("UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2", params![json!({"tok": "token=(\\w+)"}).to_string(), first]).unwrap();
    let second = e.item("echo seen:{1.tok}");
    let third = e.item("sleep 0.3; echo last");
    // The first run's id is 1 in a fresh database: later items resolve {1.tok} from its outputs.
    let ids = e.engine.execute_bulk(vec![e.req(first, json!({})), e.req(second, json!({})), e.req(third, json!({}))], true).await.unwrap();
    assert_eq!(ids[0], 1);
    assert_eq!(e.col::<String>(ids[1], "stdout"), "seen:abc123\n");
    // Strictly one after the other.
    let (done, started): (String, String) = (e.col(ids[1], "completed_at"), e.col(ids[2], "started_at"));
    assert!(started >= done, "{started} < {done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_sequential_failed_item_does_not_stop_the_rest() {
    let e = env();
    let bad = e.item("exit 3");
    let good = e.item("echo ok");
    let ids = e.engine.execute_bulk(vec![e.req(bad, json!({})), e.req(good, json!({}))], true).await.unwrap();
    assert_eq!((e.status(ids[0]), e.status(ids[1])), (ExecStatus::Failed, ExecStatus::Completed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_first_error_after_all() {
    let e = env();
    let a = e.item("sleep 0.4; echo a");
    let b = e.item("sleep 0.4; echo b");
    let reqs = vec![e.req(a, json!({})), e.req(9999, json!({})), e.req(b, json!({}))];
    let err = e.engine.execute_bulk(reqs, false).await.unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");
    // The error surfaced only after the siblings finished.
    assert_eq!(e.count("SELECT COUNT(*) FROM executions WHERE status = 'completed'"), 2);
    assert_eq!(e.active_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_already_active_error_is_typed() {
    let e = env();
    let a = e.item("sleep 0.4");
    let err = e.engine.execute_bulk(vec![e.req(a, json!({})), e.req(a, json!({}))], false).await.unwrap_err();
    assert!(err.downcast_ref::<AlreadyActive>().is_some(), "{err}");
    assert_eq!(e.active_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_progress_events() {
    let mut e = env();
    let item = e.item("test {target} != 10.0.4.2");
    let parent = e.engine.execute(e.req(item, json!({"target": "10.0.4.1 10.0.4.2 10.0.4.3"}))).await.unwrap();
    let events = e.events();

    // Parent status events: pending, one running at the start, then the final one.
    assert_eq!(status_events(&events, parent), [ExecStatus::Pending, ExecStatus::Running, ExecStatus::Failed]);
    let progress: Vec<(usize, usize, usize, String)> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::BatchProgress { execution_id, completed, success, total, current_target } if *execution_id == parent => {
                Some((*completed, *success, *total, current_target.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(progress.len(), 3);
    assert_eq!(progress.iter().map(|p| p.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(progress.iter().all(|p| p.2 == 3));
    assert_eq!(progress[2].1, 2);
    let mut targets: Vec<&str> = progress.iter().map(|p| p.3.as_str()).collect();
    targets.sort();
    assert_eq!(targets, ["10.0.4.1", "10.0.4.2", "10.0.4.3"]);
    // Progress is sent after the child's own terminal event and before the parent's end.
    let last_progress = events.iter().rposition(|ev| matches!(ev, Event::BatchProgress { .. })).unwrap();
    let parent_done = events
        .iter()
        .position(|ev| matches!(ev, Event::ExecutionStatus { execution_id, status: ExecStatus::Failed, .. } if *execution_id == parent))
        .unwrap();
    assert!(last_progress < parent_done);
    let first_progress = events.iter().position(|ev| matches!(ev, Event::BatchProgress { .. })).unwrap();
    let kid_ends = events
        .iter()
        .position(|ev| matches!(ev, Event::ExecutionStatus { status: ExecStatus::Completed | ExecStatus::Failed, execution_id, .. } if *execution_id != parent))
        .unwrap();
    assert!(kid_ends < first_progress);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_sequential_chains_batch_parent_output() {
    let e = env();
    let scan = e.item("echo got:{target}");
    e.c.execute("UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2", params![json!({"got": "got:(\\S+)"}).to_string(), scan]).unwrap();
    let next = e.item("echo seen:{1.got}");
    // Item 1 fans out; the parent (id 1) holds the aggregated list, which item 2 reads.
    let reqs = vec![e.req(scan, json!({"target": "10.0.5.1 10.0.5.2"})), e.req(next, json!({}))];
    let ids = e.engine.execute_bulk(reqs, true).await.unwrap();
    assert_eq!(ids[0], 1);
    assert_eq!(e.status(ids[1]), ExecStatus::Completed, "{}", e.col::<String>(ids[1], "command"));
    let out = e.col::<String>(ids[1], "stdout");
    assert!(out.contains("10.0.5.1") && out.contains("10.0.5.2"), "{out}");

    // The aggregate was never stored: no rows for the parent, and nothing leaks to later runs.
    assert_eq!(e.count("SELECT COUNT(*) FROM execution_outputs WHERE execution_id = 1"), 0);
    let fresh = e.item("echo fresh:{got}");
    let id = e.engine.execute(e.req(fresh, json!({}))).await.unwrap();
    // Children's rows belong to their hosts and the parent has none, so `{got}` stays unresolved.
    assert_eq!(e.status(id), ExecStatus::Failed);
    let err = e.col::<String>(id, "stderr");
    assert!(err.contains("Unresolved variables: {got}"), "{err}");
    // And the in-memory entry is gone once the bulk call is over.
    let again = e.item("echo again:{1.got}");
    let id = e.engine.execute(e.req(again, json!({}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").contains("Unresolved variables: {1.got}"));
}
