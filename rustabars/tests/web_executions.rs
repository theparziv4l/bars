use rustabars::db::{self, Paths};
use rustabars::events;
use rustabars::exec::run::Engine;
use rustabars::web::{self, AppState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    dir: PathBuf,
    _collector: tokio::task::JoinHandle<()>,
    _server: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.state.engine.shutdown();
        self._collector.abort();
        self._server.abort();
        if let Ok(mut m) = self.state.mcp.lock() {
            m.server = None;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_server() -> TestServer {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("rustabars-web-exec-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    let paths = Paths::under(&dir);
    paths.ensure().unwrap();
    drop(db::open(&paths.db_file()).unwrap());

    let bus = events::bus();
    let engine = Engine::new(paths.clone(), bus.clone());
    let token = web::new_token_256();
    let state = AppState::new(paths, bus, engine, token).unwrap();
    let collector = state.spawn_live_collector();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = web::router(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    TestServer { addr, state, dir, _collector: collector, _server: server }
}

struct HttpResp {
    status: u16,
    body: String,
}

async fn http_req(addr: SocketAddr, token: &str, method: &str, path: &str, body: Option<&Value>) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body_str = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n");
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_str.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_str.is_empty() {
        stream.write_all(body_str.as_bytes()).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http header separator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head.split("\r\n").next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();
    HttpResp { status, body }
}

fn json_body(resp: &HttpResp) -> Value {
    serde_json::from_str(&resp.body).unwrap_or_else(|e| panic!("invalid JSON ({e}) [status {}]: {}", resp.status, resp.body))
}

fn seed_project_and_group(srv: &TestServer) -> (i64, i64) {
    let conn = srv.state.db.acquire().unwrap();
    conn.execute("INSERT INTO projects (name) VALUES ('ExecProj')", []).unwrap();
    let project_id = conn.last_insert_rowid();
    std::fs::create_dir_all(srv.state.paths.projects.join("ExecProj")).unwrap();
    conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'ExecGroup')", [project_id]).unwrap();
    let group_id = conn.last_insert_rowid();
    (project_id, group_id)
}

fn add_item(srv: &TestServer, group_id: i64, name: &str, cmd: &str) -> i64 {
    let conn = srv.state.db.acquire().unwrap();
    conn.execute(
        "INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, ?2, ?3)",
        rusqlite::params![group_id, name, cmd],
    )
    .unwrap();
    conn.last_insert_rowid()
}

async fn wait_for_status(srv: &TestServer, exec_id: i64, expected: &[&str]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let r = http_req(srv.addr, &srv.state.token, "GET", &format!("/api/executions/{exec_id}"), None).await;
        assert_eq!(r.status, 200, "body: {}", r.body);
        let j = json_body(&r);
        let status = j["execution"]["status"].as_str().unwrap_or("");
        if expected.contains(&status) {
            return j;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {expected:?}, last status={status}, body={j}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn start_and_get_execution_with_live_buffer() {
    let srv = start_server().await;
    let (_proj, group) = seed_project_and_group(&srv);
    let item = add_item(&srv, group, "Live Echo", "echo live-marker; sleep 0.5; echo done-marker");

    // Missing item -> 404
    let r = http_req(srv.addr, &srv.state.token, "POST", "/api/executions", Some(&json!({ "item_id": 99999 }))).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Missing execution -> 404
    let r = http_req(srv.addr, &srv.state.token, "GET", "/api/executions/99999", None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Start valid execution
    let r = http_req(srv.addr, &srv.state.token, "POST", "/api/executions", Some(&json!({ "item_id": item }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let exec_id = json_body(&r)["execution_id"].as_i64().unwrap();

    // Duplicate start while active -> 409
    let dup = http_req(srv.addr, &srv.state.token, "POST", "/api/executions", Some(&json!({ "item_id": item }))).await;
    assert_eq!(dup.status, 409, "{}", dup.body);

    // While pending/running, live_output must be attached from state.live
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_live = false;
    while Instant::now() < deadline {
        let r = http_req(srv.addr, &srv.state.token, "GET", &format!("/api/executions/{exec_id}"), None).await;
        assert_eq!(r.status, 200);
        let j = json_body(&r);
        assert_eq!(j["item_name"], "Live Echo");
        if j["live_output"].as_str().is_some_and(|s| s.contains("live-marker")) {
            let st = j["execution"]["status"].as_str().unwrap();
            assert!(st == "pending" || st == "running", "unexpected status with live_output: {st}");
            saw_live = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_live, "expected live_output containing live-marker while active");

    // Once completed, stdout is persisted and live_output is omitted
    let done = wait_for_status(&srv, exec_id, &["completed"]).await;
    assert_eq!(done["item_name"], "Live Echo");
    assert!(done["execution"]["stdout"].as_str().unwrap_or("").contains("done-marker"));
    assert!(done.get("live_output").is_none() || done["live_output"].is_null());

    // command_override + stdin + variables + timeout_override
    let r = http_req(
        srv.addr,
        &srv.state.token,
        "POST",
        "/api/executions",
        Some(&json!({
            "item_id": item,
            "variables": { "msg": "from-var" },
            "command_override": "printf '%s:' {msg}; cat",
            "stdin": "from-stdin",
            "timeout_override": 15
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let ov_id = json_body(&r)["execution_id"].as_i64().unwrap();
    let ov_done = wait_for_status(&srv, ov_id, &["completed"]).await;
    let out = ov_done["execution"]["stdout"].as_str().unwrap_or("");
    assert!(out.contains("from-var:from-stdin"), "stdout was: {out:?}");
}

#[tokio::test]
async fn bulk_start_returns_started_and_errors() {
    let srv = start_server().await;
    let (_proj, group) = seed_project_and_group(&srv);
    let item1 = add_item(&srv, group, "Bulk One", "echo one");
    let item2 = add_item(&srv, group, "Bulk Two", "echo two");

    let r = http_req(
        srv.addr,
        &srv.state.token,
        "POST",
        "/api/executions/bulk",
        Some(&json!({ "item_ids": [item1, 99999, item2] })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let j = json_body(&r);
    let started = j["started"].as_array().unwrap();
    let errors = j["errors"].as_array().unwrap();
    assert_eq!(started.len(), 2, "{j}");
    assert_eq!(errors.len(), 1, "{j}");
    assert_eq!(errors[0]["item_id"], 99999);
    assert!(!errors[0]["error"].as_str().unwrap_or("").is_empty());

    let started_map: HashMap<i64, i64> = started
        .iter()
        .map(|e| (e["item_id"].as_i64().unwrap(), e["execution_id"].as_i64().unwrap()))
        .collect();
    assert!(started_map.contains_key(&item1));
    assert!(started_map.contains_key(&item2));

    for exec_id in started_map.values() {
        wait_for_status(&srv, *exec_id, &["completed"]).await;
    }
}

#[tokio::test]
async fn item_execution_history_ordered() {
    let srv = start_server().await;
    let (proj, group) = seed_project_and_group(&srv);
    let item = add_item(&srv, group, "Hist Item", "echo h");

    let (id1, id2, id3, deleted_id, host_id) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.5')", [proj]).unwrap();
        let host_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, exit_code, created_at, started_at, completed_at)
             VALUES (?1, NULL, 1, 'completed', 'c1', 0, '2026-01-01 00:00:01', '2026-01-01 00:00:01', '2026-01-01 00:00:02')",
            [item],
        )
        .unwrap();
        let id1 = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, exit_code, created_at, started_at, completed_at)
             VALUES (?1, ?2, 2, 'failed', 'c2', 1, '2026-01-01 00:00:05', '2026-01-01 00:00:05', '2026-01-01 00:00:06')",
            rusqlite::params![item, host_id],
        )
        .unwrap();
        let id2 = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, exit_code, created_at, started_at, completed_at)
             VALUES (?1, ?2, 3, 'completed', 'c3', 0, '2026-01-01 00:00:05', '2026-01-01 00:00:05', '2026-01-01 00:00:07')",
            rusqlite::params![item, host_id],
        )
        .unwrap();
        let id3 = conn.last_insert_rowid();

        // Soft-deleted newest row must be excluded
        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, created_at, deleted_at)
             VALUES (?1, NULL, 4, 'completed', 'c4', '2026-01-02 00:00:00', '2026-01-02 00:00:01')",
            [item],
        )
        .unwrap();
        let deleted_id = conn.last_insert_rowid();

        (id1, id2, id3, deleted_id, host_id)
    };

    let del_r = http_req(srv.addr, &srv.state.token, "GET", &format!("/api/executions/{deleted_id}"), None).await;
    assert_eq!(del_r.status, 404, "soft-deleted execution should return 404: {}", del_r.body);

    let r = http_req(srv.addr, &srv.state.token, "GET", &format!("/api/items/{item}/executions"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let arr = json_body(&r).as_array().unwrap().clone();
    assert_eq!(arr.len(), 3, "{arr:?}");

    assert_eq!(
        arr[0],
        json!({
            "id": id3,
            "version": 3,
            "status": "completed",
            "started_at": "2026-01-01 00:00:05",
            "completed_at": "2026-01-01 00:00:07",
            "exit_code": 0,
            "host_id": host_id
        })
    );
    assert_eq!(arr[1]["id"], id2);
    assert_eq!(arr[1]["status"], "failed");
    assert_eq!(arr[1]["exit_code"], 1);
    assert_eq!(arr[1]["host_id"], host_id);
    assert_eq!(arr[2]["id"], id1);
    assert_eq!(arr[2]["host_id"], Value::Null);
}

#[tokio::test]
async fn cancel_and_delete_finished_refuses_active_with_409() {
    let srv = start_server().await;
    let (_proj, group) = seed_project_and_group(&srv);
    let item = add_item(&srv, group, "Long Sleep", "sleep 30");

    // Delete missing -> 404
    let r = http_req(srv.addr, &srv.state.token, "DELETE", "/api/executions/99999", None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Cancel missing -> 404
    let r = http_req(srv.addr, &srv.state.token, "POST", "/api/executions/99999/cancel", None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Cancel-batch missing -> 404
    let r = http_req(srv.addr, &srv.state.token, "POST", "/api/executions/99999/cancel-batch", None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Start long run
    let r = http_req(srv.addr, &srv.state.token, "POST", "/api/executions", Some(&json!({ "item_id": item }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let exec_id = json_body(&r)["execution_id"].as_i64().unwrap();

    wait_for_status(&srv, exec_id, &["running"]).await;

    // Delete while active -> 409
    let r = http_req(srv.addr, &srv.state.token, "DELETE", &format!("/api/executions/{exec_id}"), None).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Cancel -> 200 { ok: true }
    let r = http_req(srv.addr, &srv.state.token, "POST", &format!("/api/executions/{exec_id}/cancel"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));

    wait_for_status(&srv, exec_id, &["cancelled"]).await;

    // Cancel already-cancelled -> 409
    let r = http_req(srv.addr, &srv.state.token, "POST", &format!("/api/executions/{exec_id}/cancel"), None).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Delete finished -> 200 { ok: true }
    let r = http_req(srv.addr, &srv.state.token, "DELETE", &format!("/api/executions/{exec_id}"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));

    // Confirm gone
    let r = http_req(srv.addr, &srv.state.token, "GET", &format!("/api/executions/{exec_id}"), None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    // Batch cancel
    let batch_item = add_item(&srv, group, "Batch Sleep", "echo {target}; sleep 30");
    let r = http_req(
        srv.addr,
        &srv.state.token,
        "POST",
        "/api/executions",
        Some(&json!({
            "item_id": batch_item,
            "variables": { "target": ["10.0.0.1", "10.0.0.2"] }
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let parent_id = json_body(&r)["execution_id"].as_i64().unwrap();
    wait_for_status(&srv, parent_id, &["running"]).await;

    let r = http_req(srv.addr, &srv.state.token, "POST", &format!("/api/executions/{parent_id}/cancel-batch"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    wait_for_status(&srv, parent_id, &["cancelled"]).await;
}
