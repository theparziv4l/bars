mod common;

use rusqlite::{Connection, params};
use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::{AlreadyActive, Engine, ExecRequest, startup_sweep};
use rustabars::exec::spawn::{SpawnSpec, run};
use rustabars::model::ExecStatus;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};

struct Env {
    engine: Arc<Engine>,
    c: Connection,
    paths: Paths,
    project: i64,
    dir: PathBuf,
    rx: broadcast::Receiver<Event>,
}

/// A file database (the engine opens its own connections), one project whose folder exists.
fn env() -> Env {
    let root = common::tmp("run");
    let paths = Paths::under(&root);
    paths.ensure().unwrap();
    let c = db::open(&paths.db_file()).unwrap();
    let project = common::seed_project(&c, "P");
    let dir = root.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    c.execute("UPDATE projects SET extra_data = ?1 WHERE id = ?2", params![json!({"project_path": dir}).to_string(), project]).unwrap();
    let bus = events::bus();
    let rx = bus.subscribe();
    let engine = Engine::new(paths.clone(), bus);
    Env { engine, c, paths, project, dir, rx }
}

impl Env {
    fn item(&self, command: &str) -> i64 {
        common::seed_item(&self.c, Some(self.project), command)
    }

    fn req(&self, item: i64) -> ExecRequest {
        ExecRequest {
            item_id: item,
            host_id: None,
            variables: Map::new(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: None,
        }
    }

    fn with_vars(&self, item: i64, vars: Value) -> ExecRequest {
        ExecRequest { variables: vars.as_object().unwrap().clone(), ..self.req(item) }
    }

    fn status(&self, id: i64) -> ExecStatus {
        self.c.query_row("SELECT status FROM executions WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    }

    fn col<T: rusqlite::types::FromSql>(&self, id: i64, col: &str) -> T {
        self.c.query_row(&format!("SELECT {col} FROM executions WHERE id = ?1"), [id], |r| r.get(0)).unwrap()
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

    async fn until_status(&self, id: i64, want: ExecStatus) {
        self.until(&format!("{id} to be {want}"), |c| {
            c.query_row("SELECT status FROM executions WHERE id = ?1", [id], |r| r.get::<_, ExecStatus>(0)).unwrap() == want
        })
        .await;
    }

    fn exclude_host(&self, ip: &str) -> i64 {
        let id = common::seed_host(&self.c, self.project, ip);
        self.c.execute("UPDATE hosts SET excluded = 1 WHERE id = ?1", [id]).unwrap();
        id
    }

    fn tmp_files(&self) -> Vec<String> {
        std::fs::read_dir(self.paths.tmp_dir()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    }
}

fn statuses(events: &[Event], id: i64) -> Vec<ExecStatus> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ExecutionStatus { execution_id, status, .. } if *execution_id == id => Some(*status),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lifecycle_pending_running_completed() {
    let mut e = env();
    let item = e.item("echo hi; echo oops >&2");
    let id = e.engine.execute(e.req(item)).await.unwrap();

    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<i64>(id, "exit_code"), 0);
    assert_eq!(e.col::<String>(id, "stdout"), "hi\n");
    assert_eq!(e.col::<String>(id, "stderr"), "oops\n");
    assert_eq!(e.col::<String>(id, "command"), "echo hi; echo oops >&2");
    assert_eq!(e.col::<i64>(id, "version"), 1);
    assert!(e.col::<Option<String>>(id, "started_at").is_some());
    assert!(e.col::<Option<String>>(id, "completed_at").is_some());
    let ev = e.events();
    assert_eq!(statuses(&ev, id), [ExecStatus::Pending, ExecStatus::Running, ExecStatus::Completed]);
    assert!(ev.iter().any(|x| matches!(x, Event::Output { stderr: false, line, .. } if line == "hi\n")));
    assert!(ev.iter().any(|x| matches!(x, Event::Output { stderr: true, line, .. } if line == "oops\n")));

    // The next run of the same item is version 2.
    let again = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.col::<i64>(again, "version"), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exit_nonzero_failed() {
    let e = env();
    let item = e.item("echo out; exit 3");
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert_eq!(e.col::<i64>(id, "exit_code"), 3);
    assert_eq!(e.col::<String>(id, "stdout"), "out\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_active_guard() {
    let e = env();
    let item = e.item("sleep 30");
    let first = e.engine.start(e.req(item)).unwrap();

    let err = e.engine.start(e.req(item)).unwrap_err();
    assert_eq!(err.downcast_ref::<AlreadyActive>().map(|a| a.0), Some(first));
    assert_eq!(err.to_string(), format!("Execution already active for item/host scope: {first}"));
    // A different host is a different scope; no host only matches no host.
    let host = common::seed_host(&e.c, e.project, "10.0.0.1");
    let on_host = e.engine.start(ExecRequest { host_id: Some(host), ..e.req(item) }).unwrap();
    assert_ne!(on_host, first);
    let rows: i64 = e.c.query_row("SELECT COUNT(*) FROM executions", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 2, "the refused start left no row");

    // Once the first run ended, the same scope can start again.
    e.engine.cancel(first).unwrap();
    e.until_status(first, ExecStatus::Cancelled).await;
    let again = e.engine.start(e.req(item)).unwrap();
    e.engine.cancel(again).unwrap();
    e.engine.cancel(on_host).unwrap();
    e.until_status(again, ExecStatus::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preflight_excluded_target_fails() {
    let mut e = env();
    let host = e.exclude_host("10.0.0.9");
    let marker = e.dir.join("ran");
    let item = e.item(&format!("touch {} # {{target}}", marker.display()));

    let id = e.engine.execute(e.with_vars(item, json!({"target": "10.0.0.9"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").contains("excluded from scope"));
    assert_eq!(e.col::<Option<i64>>(id, "exit_code"), None);
    assert_eq!(e.col::<Option<String>>(id, "started_at"), None);
    assert_eq!(e.col::<String>(id, "command"), "(pending)");
    assert!(!marker.exists(), "a refused run never spawns");
    assert_eq!(statuses(&e.events(), id), [ExecStatus::Pending, ExecStatus::Failed]);

    // An excluded host cannot be the run's host either.
    let id = e.engine.execute(ExecRequest { host_id: Some(host), ..e.req(item) }).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").starts_with("This host is excluded from scope."));

    // An excluded entry is dropped from a list and the rest runs.
    let item = e.item("echo {target}");
    let id = e.engine.execute(e.with_vars(item, json!({"target": "10.0.0.1 10.0.0.9"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n");

    // Hostnames count, not only IPs.
    e.c.execute("UPDATE hosts SET hostname = 'dc01' WHERE id = ?1", [host]).unwrap();
    let id = e.engine.execute(e.with_vars(item, json!({"target": "dc01"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exclusion_after_full_resolution() {
    let e = env();
    e.exclude_host("10.0.0.9");
    // F13: the excluded IP arrives from a project variable, not from the caller.
    e.c.execute(
        "INSERT INTO project_variables (project_id, \"key\", value) VALUES (?1, 'target', '\"10.0.0.9\"')",
        [e.project],
    )
    .unwrap();
    let marker = e.dir.join("ran");
    let item = e.item(&format!("touch {}; echo {{target}}", marker.display()));
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").contains("excluded from scope"));
    assert!(!marker.exists());

    // So does a literal address in the command itself.
    e.c.execute("DELETE FROM project_variables", []).unwrap();
    let item = e.item(&format!("touch {}; echo 10.0.0.9", marker.display()));
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").contains("10.0.0.9"));
    assert!(!marker.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scope_fails_closed_without_a_project() {
    let e = env();
    let item = common::seed_item(&e.c, None, "echo {target}");
    let id = e.engine.execute(e.with_vars(item, json!({"target": "10.0.0.1"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert!(e.col::<String>(id, "stderr").starts_with("Cannot determine project scope for target filtering"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unresolved_placeholder_fails_no_spawn() {
    let mut e = env();
    let marker = e.dir.join("ran");
    let item = e.item(&format!("touch {}; echo {{nope}}", marker.display()));
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert_eq!(e.col::<String>(id, "stderr"), "Unresolved variables: {nope}");
    assert_eq!(e.col::<i64>(id, "exit_code"), -1);
    assert!(e.col::<String>(id, "command").contains("{nope}"));
    assert!(e.col::<Option<String>>(id, "started_at").is_some());
    assert!(e.col::<Option<String>>(id, "completed_at").is_some());
    assert!(!marker.exists());
    assert_eq!(statuses(&e.events(), id), [ExecStatus::Pending, ExecStatus::Failed]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_while_queued_never_spawns() {
    let e = env();
    // Fill the ten global slots.
    let busy: Vec<i64> = (0..10).map(|_| e.engine.start(e.req(e.item("sleep 30"))).unwrap()).collect();
    for id in &busy {
        e.until_status(*id, ExecStatus::Running).await;
    }
    let marker = e.dir.join("ran");
    let queued = e.engine.start(e.req(e.item(&format!("touch {}", marker.display())))).unwrap();
    // It is already running in the database while it waits for a slot.
    e.until_status(queued, ExecStatus::Running).await;
    e.engine.cancel(queued).unwrap();
    e.until_status(queued, ExecStatus::Cancelled).await;
    assert_eq!(e.col::<String>(queued, "stderr"), "[Cancelled] Execution cancelled by user.");
    assert_eq!(e.col::<i64>(queued, "exit_code"), -1);
    assert!(!marker.exists());
    e.engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_running_marks_cancelled() {
    let e = env();
    let item = e.item("echo started; sleep 30");
    let id = e.engine.start(e.req(item)).unwrap();
    let mut rx = e.rx.resubscribe();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.unwrap().unwrap() {
            Event::Output { line, .. } if line == "started\n" => break,
            _ => {}
        }
    }
    let t = Instant::now();
    e.engine.cancel(id).unwrap();
    e.until_status(id, ExecStatus::Cancelled).await;
    assert!(t.elapsed() < Duration::from_secs(10));
    assert_eq!(e.col::<i64>(id, "exit_code"), -1);
    assert_eq!(e.col::<String>(id, "stdout"), "started\n", "partial output is kept");
    assert!(e.col::<String>(id, "stderr").ends_with("\n[Cancelled] Execution cancelled by user."));
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.unwrap().unwrap() {
            Event::ExecutionStatus { execution_id, status, .. } if execution_id == id && status.is_terminal() => {
                assert_eq!(status, ExecStatus::Cancelled);
                break;
            }
            _ => {}
        }
    }

    // Nothing is running any more: cancelling again finds a terminal row.
    e.until("registry to empty", |_| e.engine.cancel(id).is_err()).await;
    assert_eq!(e.engine.cancel(id).unwrap_err().to_string(), "Execution not running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_of_a_stale_row_cancels_it_in_the_database() {
    let mut e = env();
    let item = e.item("echo");
    e.c.execute("INSERT INTO executions (item_id, status, command, stderr) VALUES (?1, 'running', 'x', 'partial')", [item]).unwrap();
    let id = e.c.last_insert_rowid();
    e.engine.cancel(id).unwrap();
    assert_eq!(e.status(id), ExecStatus::Cancelled);
    assert_eq!(e.col::<String>(id, "stderr"), "partial\nCancelled (stale execution).");
    assert_eq!(statuses(&e.events(), id), [ExecStatus::Cancelled]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_marks_timeout() {
    let e = env();
    let item = e.item("sleep 30");
    e.c.execute("UPDATE checklist_items SET timeout = 1 WHERE id = ?1", [item]).unwrap();
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Timeout);
    assert_eq!(e.col::<i64>(id, "exit_code"), -1);
    assert!(e.col::<String>(id, "stderr").contains("[Timeout] Command exceeded 1 seconds"));

    // A flow step can shorten it further.
    let item = e.item("sleep 30");
    let id = e.engine.execute(ExecRequest { timeout_override: Some(1), ..e.req(item) }).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Timeout);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finalize_runs_parse_inject_discovery_in_order() {
    let mut e = env();
    let item = e.item("echo 'Found 10.0.0.77 vuln-alert'");
    e.c.execute(
        "UPDATE checklist_items SET output_regex = ?1, storage_policy = ?2 WHERE id = ?3",
        params![
            json!({"found": "Found (\\S+)"}).to_string(),
            json!({"variable_mapping": {"found": "found_ip"}}).to_string(),
            item
        ],
    )
    .unwrap();
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);

    let parsed: Value = serde_json::from_str(&e.col::<String>(id, "parsed_output")).unwrap();
    assert_eq!(parsed["found"]["value"], json!(["10.0.0.77"]));
    let (val, ty): (String, String) =
        e.c.query_row("SELECT value, data_type FROM execution_outputs WHERE execution_id = ?1 AND \"key\" = 'found'", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((val.as_str(), ty.as_str()), (r#"["10.0.0.77"]"#, "list"));
    let var: String =
        e.c.query_row("SELECT value FROM project_variables WHERE project_id = ?1 AND \"key\" = 'found_ip'", [e.project], |r| r.get(0)).unwrap();
    assert_eq!(var, r#"["10.0.0.77"]"#);
    let host: String = e.c.query_row("SELECT ip_address FROM hosts WHERE project_id = ?1", [e.project], |r| r.get(0)).unwrap();
    assert_eq!(host, "10.0.0.77");

    // Live events first (output), then the finalize ones in pipeline order, the status last.
    let kinds: Vec<&str> = e
        .events()
        .iter()
        .map(|x| match x {
            Event::ExecutionStatus { status, .. } if *status == ExecStatus::Completed => "done",
            Event::ExecutionStatus { .. } => "status",
            Event::Output { .. } => "output",
            Event::VariableUpdated { .. } => "variable",
            Event::HostCreated { .. } => "host",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["status", "status", "output", "variable", "host", "done"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn extractor_cmd_gets_stdout_on_stdin() {
    let e = env();
    let host = common::seed_host(&e.c, e.project, "10.0.0.1");
    let item = e.item("printf 'abc\\n'");
    e.c.execute("UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2", params![json!({"shout": "cmd:tr a-z A-Z"}).to_string(), item]).unwrap();
    let id = e.engine.execute(ExecRequest { host_id: Some(host), ..e.req(item) }).await.unwrap();
    let parsed: Value = serde_json::from_str(&e.col::<String>(id, "parsed_output")).unwrap();
    assert_eq!(parsed["shout"]["value"], "ABC");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finalize_degrades_never_leaves_running() {
    let mut e = env();
    let item = e.item("echo 'v 1.2.3.4'");
    e.c.execute(
        "UPDATE checklist_items SET output_regex = ?1, storage_policy = ?2 WHERE id = ?3",
        params![json!({"v": "v (\\S+)"}).to_string(), json!({"variable_mapping": {"v": "ver"}}).to_string(), item],
    )
    .unwrap();
    e.c.execute_batch("CREATE TRIGGER boom BEFORE INSERT ON project_variables BEGIN SELECT RAISE(ABORT, 'boom'); END").unwrap();
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "v 1.2.3.4\n");
    let outputs: i64 = e.c.query_row("SELECT COUNT(*) FROM execution_outputs WHERE execution_id = ?1", [id], |r| r.get(0)).unwrap();
    assert_eq!(outputs, 0, "the guarded block rolled back as a whole");
    assert!(e.col::<String>(id, "parsed_output").contains("\"v\""), "parsed_output survives");
    assert_eq!(statuses(&e.events(), id).last(), Some(&ExecStatus::Completed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_after_commit() {
    let mut e = env();
    let item = e.item("sleep 1; echo done");
    // Check the database from a second connection at the moment each event arrives.
    let path = e.paths.db_file();
    let mut rx = e.rx.resubscribe();
    let watcher = tokio::spawn(async move {
        let c = db::open(&path).unwrap();
        let mut seen = Vec::new();
        loop {
            let Ok(Event::ExecutionStatus { execution_id, status, .. }) = rx.recv().await else { continue };
            let (db_status, stdout, completed): (ExecStatus, Option<String>, Option<String>) = c
                .query_row("SELECT status, stdout, completed_at FROM executions WHERE id = ?1", [execution_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            seen.push((status, db_status, stdout, completed.is_some()));
            if status.is_terminal() {
                return seen;
            }
        }
    });
    let id = e.engine.start(e.req(item)).unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(20), watcher).await.unwrap().unwrap();
    let who: Vec<_> = seen.iter().map(|s| s.0).collect();
    assert_eq!(who, [ExecStatus::Pending, ExecStatus::Running, ExecStatus::Completed]);
    // When an event arrives, the committed row is at least at that status: the row may already
    // have moved on (the watcher can be scheduled late), but never lags the event.
    let rank = |s: ExecStatus| match s {
        ExecStatus::Pending => 0,
        ExecStatus::Running => 1,
        _ => 2,
    };
    for (event, in_db, _, _) in &seen {
        assert!(rank(*in_db) >= rank(*event), "event {event} arrived while the row was {in_db}");
    }
    // A terminal status is final: nothing can move past it.
    assert_eq!(seen[2], (ExecStatus::Completed, ExecStatus::Completed, Some("done\n".into()), true));
    let _ = (id, e.events());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tmp_files_removed() {
    let e = env();
    let item = e.item("cat {targets}; echo; cat {cfg}");
    e.c.execute("UPDATE checklist_items SET parameter_schema = ?1 WHERE id = ?2", params![json!({"cfg": {"type": "file", "extension": "conf"}}).to_string(), item]).unwrap();
    let id = e.engine.execute(e.with_vars(item, json!({"targets": "10.0.0.1 10.0.0.2", "cfg": ["a", "b"]}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n10.0.0.2\na\nb\n", "both files existed while it ran");
    assert!(e.col::<String>(id, "command").contains(&format!("batch_{id}_targets.txt")));
    assert_eq!(e.tmp_files(), Vec::<String>::new());

    // Also when the run is refused after the files were written.
    e.exclude_host("10.0.0.9");
    let item = e.item("cat {targets}; echo 10.0.0.9");
    let id = e.engine.execute(e.with_vars(item, json!({"targets": "10.0.0.1"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert_eq!(e.tmp_files(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn targets_resolve_from_host_tags() {
    let e = env();
    let a = common::seed_host(&e.c, e.project, "10.0.0.1");
    let b = common::seed_host(&e.c, e.project, "10.0.0.2");
    let skipped = common::seed_host(&e.c, e.project, "10.0.0.3");
    let other = common::seed_host(&e.c, e.project, "10.0.0.4");
    for (h, tags) in [(a, r#"["web"]"#), (b, r#"["web","ssh"]"#), (skipped, r#"["web"]"#), (other, r#"["ssh"]"#)] {
        e.c.execute("UPDATE hosts SET tags = ?1 WHERE id = ?2", params![tags, h]).unwrap();
    }
    e.c.execute("UPDATE hosts SET excluded = 1 WHERE id = ?1", [skipped]).unwrap();
    let item = e.item("cat {targets}");
    e.c.execute("UPDATE checklist_items SET target_filter = ?1 WHERE id = ?2", params![json!({"tags": ["web"]}).to_string(), item]).unwrap();
    // An empty `targets` from the caller does not block tag resolution.
    let id = e.engine.execute(e.with_vars(item, json!({"targets": ""}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n10.0.0.2\n");
    let used: Value = serde_json::from_str(&e.col::<String>(id, "variables_used")).unwrap();
    assert_eq!(used["targets"], json!(["10.0.0.1", "10.0.0.2"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_targets_go_to_the_batch_fan_out() {
    let e = env();
    let item = e.item("echo {target}");
    let id = e.engine.execute(e.with_vars(item, json!({"target": "10.0.0.1 10.0.0.2"}))).await.unwrap();
    // The parent only summarises: one child per target runs (details in tests/exec_batch.rs).
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "command"), "Batch Execution: 2 targets (concurrency=5)");
    // With `{targets}` in the command it is one run over the file.
    let item = e.item("cat {targets}");
    let id = e.engine.execute(e.with_vars(item, json!({"target": "10.0.0.1 10.0.0.2"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n10.0.0.2\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn template_run_syncs_to_the_project_item() {
    let mut e = env();
    let template = common::seed_item(&e.c, None, "echo hello 10.0.0.55");
    let project_item = e.item("echo project");
    e.c.execute("UPDATE checklist_items SET name = 'Tpl' WHERE id IN (?1, ?2)", params![template, project_item]).unwrap();
    // Same group name ('Group') and item name: the project item is the sync target.
    e.c.execute("UPDATE checklist_items SET output_regex = ?1, storage_policy = ?2 WHERE id = ?3", params![json!({"first": "hello (\\S+)"}).to_string(), json!({"variable_mapping": {"first": "greeted"}}).to_string(), project_item]).unwrap();
    let id = e.engine.execute(e.with_vars(template, json!({"project_id": e.project}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);

    let (clone, status, version, flow): (i64, ExecStatus, i64, String) = e
        .c
        .query_row("SELECT id, status, version, flow_execution_id FROM executions WHERE item_id = ?1", [project_item], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap();
    assert_eq!((status, version, flow.as_str()), (ExecStatus::Completed, 1, format!("sync_from_{id}").as_str()));
    assert_eq!(e.col::<String>(clone, "stdout"), "hello 10.0.0.55\n");
    // Discovery ran for the clone only (the template run has no project), and the extractor injected.
    let host: String = e.c.query_row("SELECT ip_address FROM hosts WHERE project_id = ?1", [e.project], |r| r.get(0)).unwrap();
    assert_eq!(host, "10.0.0.55");
    let var: String = e.c.query_row("SELECT value FROM project_variables WHERE \"key\" = 'greeted'", [], |r| r.get(0)).unwrap();
    assert_eq!(var, r#"["10.0.0.55"]"#);
    assert!(e.events().iter().any(|x| matches!(x, Event::ItemUpdated { item_id } if *item_id == project_item)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_sweep_cancels_active() {
    let e = env();
    let item = e.item("echo");
    let mut ids = Vec::new();
    for status in ["pending", "running", "completed"] {
        e.c.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, ?2, 'x')", params![item, status]).unwrap();
        ids.push(e.c.last_insert_rowid());
    }
    e.c.execute("UPDATE executions SET stderr = 'old' WHERE id = ?1", [ids[1]]).unwrap();
    e.c.execute("INSERT INTO flows (name) VALUES ('f')", []).unwrap();
    let flow = e.c.last_insert_rowid();
    for (id, status, error) in [("a", "pending", None), ("b", "running", Some("earlier")), ("c", "paused", None), ("d", "completed", None)] {
        e.c.execute("INSERT INTO flow_executions (id, flow_id, status, error) VALUES (?1, ?2, ?3, ?4)", params![id, flow, status, error]).unwrap();
    }

    startup_sweep(&e.c).unwrap();

    assert_eq!([e.status(ids[0]), e.status(ids[1]), e.status(ids[2])], [ExecStatus::Cancelled, ExecStatus::Cancelled, ExecStatus::Completed]);
    assert_eq!(e.col::<String>(ids[1], "stderr"), "old\nCancelled: application restarted while execution was active.");
    assert!(e.col::<Option<String>>(ids[0], "completed_at").is_some());
    let flow_row = |id: &str| -> (String, Option<String>) {
        e.c.query_row("SELECT status, error FROM flow_executions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    let msg = "Cancelled: application restarted while flow was active.";
    assert_eq!(flow_row("a"), ("cancelled".into(), Some(msg.into())));
    assert_eq!(flow_row("b"), ("cancelled".into(), Some(format!("earlier\n{msg}"))));
    assert_eq!(flow_row("c").0, "paused");
    assert_eq!(flow_row("d").0, "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_running() {
    let e = env();
    let a = e.engine.start(e.req(e.item("sleep 30"))).unwrap();
    let b = e.engine.start(e.req(e.item("sleep 30"))).unwrap();
    e.until_status(a, ExecStatus::Running).await;
    e.until_status(b, ExecStatus::Running).await;
    let engine = Arc::clone(&e.engine);
    tokio::task::spawn_blocking(move || engine.shutdown()).await.unwrap();
    // shutdown waits for the runs to finalize.
    assert_eq!(e.status(a), ExecStatus::Cancelled);
    assert_eq!(e.status(b), ExecStatus::Cancelled);
}

/// A8: after shutdown nothing new starts, and no row is left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_launches_after_shutdown() {
    let e = env();
    let item = e.item("echo hi");
    let engine = Arc::clone(&e.engine);
    tokio::task::spawn_blocking(move || engine.shutdown()).await.unwrap();
    let err = e.engine.start(e.req(item)).unwrap_err();
    assert!(err.to_string().contains("shutting down"), "{err:#}");
    assert!(e.engine.execute(e.req(item)).await.is_err());
    let live: i64 = e.c.query_row("SELECT COUNT(*) FROM executions WHERE status IN ('pending', 'running')", [], |r| r.get(0)).unwrap();
    assert_eq!(live, 0);
    assert!(e.engine.running_ids().is_empty());
}

/// P5: the live runs, for the shell's "N running" indicator.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_ids_lists_live_runs() {
    let e = env();
    assert!(e.engine.running_ids().is_empty());
    let a = e.engine.start(e.req(e.item("sleep 30"))).unwrap();
    let b = e.engine.start(e.req(e.item("sleep 30"))).unwrap();
    assert_eq!(e.engine.running_ids(), vec![a, b]);
    e.until_status(a, ExecStatus::Running).await;
    e.engine.cancel(a).unwrap();
    e.engine.cancel(b).unwrap();
    e.until_status(a, ExecStatus::Cancelled).await;
    e.until_status(b, ExecStatus::Cancelled).await;
    let end = Instant::now() + Duration::from_secs(5);
    while !e.engine.running_ids().is_empty() {
        assert!(Instant::now() < end, "registry never emptied");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// F14: only a real timeout is Timeout, not a command that prints the marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f14_timeout_marker_in_stderr_is_not_a_timeout() {
    let e = env();
    let item = e.item("echo '[Timeout] not really' >&2; exit 1");
    let id = e.engine.execute(e.req(item)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert_eq!(e.col::<i64>(id, "exit_code"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f13_command_check_is_boundary_aware() {
    let e = env();
    e.exclude_host("10.0.0.9");
    let host = e.exclude_host("10.0.0.10");
    e.c.execute("UPDATE hosts SET hostname = 'DC01', fqdn = 'dc01.Corp.local' WHERE id = ?1", [host]).unwrap();
    for hit in [
        "echo //10.0.0.9/share",
        "echo http://10.0.0.9/",
        "echo user@10.0.0.9",
        "echo 10.0.0.9:445",
        "echo 10.0.0.9/24",
        "echo \"10.0.0.9\"",
        "echo http://dc01:8080/",
        "echo DC01.CORP.LOCAL",
        "echo user@Dc01",
        // A trailing dot ends the sentence, it does not make a longer name.
        "echo scanning 10.0.0.9.",
        "echo (10.0.0.9).",
        "echo dc01.",
    ] {
        let id = e.engine.execute(e.req(e.item(hit))).await.unwrap();
        assert_eq!(e.status(id), ExecStatus::Failed, "{hit} must be refused");
        assert!(e.col::<String>(id, "stderr").contains("excluded from scope"), "{hit}");
    }
    for miss in ["echo 10.0.0.90", "echo 110.0.0.9", "echo 10.0.0.9.5", "echo dc011", "echo mydc01", "echo dc01-old"] {
        let id = e.engine.execute(e.req(e.item(miss))).await.unwrap();
        assert_eq!(e.status(id), ExecStatus::Completed, "{miss} must run");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn f13_checks_variable_values_the_command_uses() {
    let e = env();
    e.exclude_host("10.0.0.9");
    // A variable that is not `target`: the value shows up in the rendered command.
    let item = e.item("echo {url}");
    let id = e.engine.execute(e.with_vars(item, json!({"url": "http://10.0.0.9/admin"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    // A file parameter reaches the command only as a path: its content is still checked.
    let item = e.item("cat {cfg}");
    e.c.execute("UPDATE checklist_items SET parameter_schema = ?1 WHERE id = ?2", params![json!({"cfg": {"type": "file"}}).to_string(), item]).unwrap();
    let id = e.engine.execute(e.with_vars(item, json!({"cfg": "host=10.0.0.9"}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    assert_eq!(e.tmp_files(), Vec::<String>::new());
    // A variable the command does not use is not a problem.
    let item = e.item("echo ok");
    let id = e.engine.execute(e.with_vars(item, json!({"hosts_alive": ["10.0.0.9", "10.0.0.1"]}))).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_override_replaces_the_template() {
    let e = env();
    e.exclude_host("10.0.0.9");
    let item = e.item("echo template");
    let over = |cmd: &str| ExecRequest { command_override: Some(cmd.into()), ..e.with_vars(item, json!({"who": "me"})) };

    let id = e.engine.execute(over("echo hi {who}")).await.unwrap();
    assert_eq!(e.col::<String>(id, "command"), "echo hi me");
    assert_eq!(e.col::<String>(id, "stdout"), "hi me\n");

    // Rendering, unresolved placeholders and the scope check apply to the override too.
    let id = e.engine.execute(over("echo {nope}")).await.unwrap();
    assert_eq!(e.col::<String>(id, "stderr"), "Unresolved variables: {nope}");
    let id = e.engine.execute(over("echo 10.0.0.9")).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Failed);
    // `{targets}` in the override means one file-based run.
    let id = e.engine.execute(ExecRequest { command_override: Some("cat {targets}".into()), ..e.with_vars(item, json!({"target": "10.0.0.1 10.0.0.2"})) }).await.unwrap();
    assert_eq!(e.col::<String>(id, "stdout"), "10.0.0.1\n10.0.0.2\n");
    // The item's own template is `echo template` and was never used; an empty override is unset.
    let id = e.engine.execute(ExecRequest { command_override: Some(String::new()), ..e.req(item) }).await.unwrap();
    assert_eq!(e.col::<String>(id, "stdout"), "template\n");
}

/// The row is flipped to cancelled in the database only (flow stop, pause) while the process
/// runs: finalize keeps cancelled and the canceller's completed_at, and still stores the output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_in_db_during_run_not_overwritten_and_keeps_completed_at() {
    let e = env();
    let item = e.item("sleep 1; echo late");
    let id = e.engine.start(e.req(item)).unwrap();
    e.until_status(id, ExecStatus::Running).await;
    let mut rx = e.rx.resubscribe();
    e.c.execute("UPDATE executions SET status = 'cancelled', completed_at = '2000-01-01 00:00:00.000' WHERE id = ?1", [id]).unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.unwrap().unwrap() {
            Event::ExecutionStatus { execution_id, status, .. } if execution_id == id && status.is_terminal() => {
                assert_eq!(status, ExecStatus::Cancelled);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(e.status(id), ExecStatus::Cancelled);
    assert_eq!(e.col::<String>(id, "completed_at"), "2000-01-01 00:00:00.000");
    assert_eq!(e.col::<String>(id, "stdout"), "late\n");
    assert_eq!(e.col::<i64>(id, "exit_code"), 0);
}

// ---- spawn fixes granted to this task

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spawn_strips_all_trailing_cr() {
    let spec = SpawnSpec { command: "printf 'a\\r\\r\\nb\\rc\\r\\r'".into(), cwd: None, stdin: None, timeout: Duration::from_secs(10) };
    let (_tx, rx) = watch::channel(false);
    let mut lines = Vec::new();
    run(spec, |_, l| lines.push(l.to_string()), rx).await.unwrap();
    // Every trailing \r goes; an embedded one stays.
    assert_eq!(lines, ["a", "b\rc"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spawn_empty_cwd_is_current_dir() {
    let spec = SpawnSpec { command: "pwd".into(), cwd: Some(PathBuf::new()), stdin: None, timeout: Duration::from_secs(10) };
    let (_tx, rx) = watch::channel(false);
    let res = run(spec, |_, _| {}, rx).await.unwrap();
    assert_eq!(res.exit_code, Some(0), "{res:?}");
    assert_eq!(res.stdout.trim_end(), std::env::current_dir().unwrap().to_str().unwrap());
}

/// A1: runs that finalize at the same moment must all keep their enrichment. The write
/// phase takes the write lock up front, so no run sees BUSY_SNAPSHOT and loses its hosts,
/// outputs or variables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_finalizes_keep_every_runs_enrichment() {
    const RUNS: i64 = 10;
    for round in 0..3 {
        let mut e = env();
        let mut ids = Vec::new();
        for n in 1..=RUNS {
            let item = e.item(&format!("sleep 0.3; echo 'Found 10.{round}.{n}.1 vuln-alert'"));
            e.c.execute(
                "UPDATE checklist_items SET name = ?1, output_regex = ?2, storage_policy = ?3 WHERE id = ?4",
                params![
                    format!("Item {n}"),
                    json!({"found": "Found (\\S+)"}).to_string(),
                    json!({"variable_mapping": {"found": format!("found_{n}")}}).to_string(),
                    item
                ],
            )
            .unwrap();
            ids.push(e.engine.start(e.req(item)).unwrap());
        }
        // The terminal status event is sent after the enrichment commit: wait for every run's.
        let mut done = 0;
        let end = Instant::now() + Duration::from_secs(60);
        while done < ids.len() {
            assert!(Instant::now() < end, "timed out waiting for the runs");
            match e.rx.try_recv() {
                Ok(Event::ExecutionStatus { status: ExecStatus::Completed, .. }) => done += 1,
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        let count = |sql: &str| e.c.query_row(sql, [e.project], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM hosts WHERE project_id = ?1"), RUNS, "hosts, round {round}");
        assert_eq!(count("SELECT COUNT(*) FROM project_variables WHERE project_id = ?1"), RUNS, "variables, round {round}");
        let outputs: i64 = e.c.query_row("SELECT COUNT(*) FROM execution_outputs", [], |r| r.get(0)).unwrap();
        assert_eq!(outputs, RUNS, "outputs, round {round}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uses_configured_default_timeout_when_item_uses_default() {
    let e = env();
    rustabars::settings::save(&e.paths.data, &rustabars::settings::AppSettings { default_timeout: 1 }).unwrap();

    // Item with timeout = 0 uses global default (1s) and times out.
    let slow = e.item("sleep 5");
    let id = e.engine.execute(e.req(slow)).await.unwrap();
    assert_eq!(e.status(id), ExecStatus::Timeout);
    let stderr: String = e.col(id, "stderr");
    assert!(stderr.contains("Command exceeded 1 seconds"), "stderr: {stderr}");

    // Item with explicit timeout = 10 overrides global default (1s) and succeeds.
    let custom = e.item("sleep 2; echo ok");
    e.c.execute("UPDATE checklist_items SET timeout = 10 WHERE id = ?1", [custom]).unwrap();
    let id2 = e.engine.execute(e.req(custom)).await.unwrap();
    assert_eq!(e.status(id2), ExecStatus::Completed);
}
