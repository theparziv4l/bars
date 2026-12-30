use rustabars::db::{self, Paths};
use rustabars::events;
use rustabars::exec::run::Engine;
use rustabars::flows;
use rustabars::web::{self, AppState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    dir: PathBuf,
    _collector: tokio::task::JoinHandle<()>,
    _flow_listener: tokio::task::JoinHandle<()>,
    _server: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self._flow_listener.abort();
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
    let dir = std::env::temp_dir().join(format!("rustabars-web-flows-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    let paths = Paths::under(&dir);
    paths.ensure().unwrap();
    drop(db::open(&paths.db_file()).unwrap());

    let bus = events::bus();
    let engine = Engine::new(paths.clone(), bus.clone());
    let flow_listener = flows::engine::spawn_listener(engine.clone());
    let token = web::new_token_256();
    let state = AppState::new(paths, bus, engine, token).unwrap();
    let collector = state.spawn_live_collector();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = web::router(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    TestServer { addr, state, dir, _collector: collector, _flow_listener: flow_listener, _server: server }
}

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

async fn req(srv: &TestServer, method: &str, path: &str, body: Option<Value>) -> HttpResp {
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let body_str = body.as_ref().map(|b| b.to_string()).unwrap_or_default();
    let mut raw_req = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n", srv.addr, srv.state.token);
    if body.is_some() {
        raw_req.push_str("Content-Type: application/json\r\n");
        raw_req.push_str(&format!("Content-Length: {}\r\n", body_str.len()));
    }
    raw_req.push_str("Connection: close\r\n\r\n");
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    if !body_str.is_empty() {
        stream.write_all(body_str.as_bytes()).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http header separator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    HttpResp { status, headers, body }
}

fn json_body(resp: &HttpResp) -> Value {
    serde_json::from_str(&resp.body).unwrap_or_else(|e| panic!("invalid JSON ({e}) [status {}]: {}", resp.status, resp.body))
}

#[tokio::test]
async fn flows_crud_and_clone_into_project() {
    let srv = start_server().await;

    // Seed project, AD domain, library group+item, and matching project group+item.
    let (project_id, domain_id, lib_item_id, proj_item_id) = {
        let c = srv.state.db.acquire().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('Eng')", []).unwrap();
        let p = c.last_insert_rowid();
        c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
        let d = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (NULL, 'LibG', 1)", []).unwrap();
        let lg = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Ping', 'echo ok')", [lg]).unwrap();
        let li = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_groups (project_id, ad_domain_id, name, is_template) VALUES (?1, ?2, 'ProjG', 0)", [p, d]).unwrap();
        let pg = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Ping', 'echo proj')", [pg]).unwrap();
        let pi = c.last_insert_rowid();
        (p, d, li, pi)
    };

    // Create library flow
    let r = req(
        &srv,
        "POST",
        "/api/flows",
        Some(json!({
            "name": "Recon Flow",
            "description": "initial",
            "is_template": true,
            "is_default_import": true,
            "requires_auth": false,
            "tags": ["recon"]
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let lib_flow_id = json_body(&r)["id"].as_i64().unwrap();

    // Add a step to library flow via graph save
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{lib_flow_id}/graph"),
        Some(json!({
            "steps": [{
                "checklist_item_id": lib_item_id,
                "input_mapping": {},
                "on_failure": "stop",
                "target_mode": "inherit",
                "target_filter": {},
                "ui_position": { "x": 100, "y": 50 }
            }],
            "edges": []
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // List library flows (omitted and empty project_id)
    let r = req(&srv, "GET", "/api/flows", None).await;
    assert_eq!(r.status, 200);
    let list = json_body(&r);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["flow"]["id"], lib_flow_id);
    assert_eq!(list[0]["step_count"], 1);
    assert!(list[0].get("latest_run").is_none() || list[0]["latest_run"].is_null());

    let r = req(&srv, "GET", "/api/flows?project_id=", None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r).as_array().unwrap().len(), 1);

    // Get flow details + 404 check
    let r = req(&srv, "GET", &format!("/api/flows/{lib_flow_id}"), None).await;
    assert_eq!(r.status, 200);
    let detail = json_body(&r);
    assert_eq!(detail["flow"]["name"], "Recon Flow");
    assert_eq!(detail["steps"].as_array().unwrap().len(), 1);
    assert_eq!(detail["steps"][0]["item"]["name"], "Ping");

    let r = req(&srv, "GET", "/api/flows/999999", None).await;
    assert_eq!(r.status, 404);

    // Update metadata
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{lib_flow_id}"),
        Some(json!({ "name": "Recon Flow v2", "description": "updated", "tags": ["recon", "ad"] })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let updated = json_body(&r);
    assert_eq!(updated["flow"]["name"], "Recon Flow v2");
    assert_eq!(updated["flow"]["description"], "updated");
    assert_eq!(updated["flow"]["tags"], json!(["recon", "ad"]));

    // Clone into project with AD domain
    let r = req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/flows/import-templates"),
        Some(json!({ "flow_ids": [lib_flow_id], "ad_domain_id": domain_id })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let created_ids = json_body(&r)["created_ids"].as_array().unwrap().clone();
    assert_eq!(created_ids.len(), 1);
    let proj_flow_id = created_ids[0].as_i64().unwrap();

    // Project list includes cloned flow with ad_domain_name
    let r = req(&srv, "GET", &format!("/api/flows?project_id={project_id}"), None).await;
    assert_eq!(r.status, 200);
    let plist = json_body(&r);
    assert_eq!(plist.as_array().unwrap().len(), 1);
    assert_eq!(plist[0]["flow"]["id"], proj_flow_id);
    assert_eq!(plist[0]["ad_domain_name"], "corp.local");
    assert_eq!(plist[0]["step_count"], 1);

    // Step was re-pointed to the project's matching item
    let r = req(&srv, "GET", &format!("/api/flows/{proj_flow_id}"), None).await;
    assert_eq!(r.status, 200);
    let pdetail = json_body(&r);
    assert_eq!(pdetail["ad_domain_name"], "corp.local");
    assert_eq!(pdetail["steps"][0]["step"]["checklist_item_id"], proj_item_id);

    // Create two more flows and test single delete + bulk delete
    let r = req(&srv, "POST", "/api/flows", Some(json!({ "name": "Extra 1" }))).await;
    let e1 = json_body(&r)["id"].as_i64().unwrap();
    let r = req(&srv, "POST", "/api/flows", Some(json!({ "name": "Extra 2" }))).await;
    let e2 = json_body(&r)["id"].as_i64().unwrap();

    let r = req(&srv, "DELETE", &format!("/api/flows/{e1}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    assert_eq!(req(&srv, "GET", &format!("/api/flows/{e1}"), None).await.status, 404);

    let r = req(&srv, "POST", "/api/flows/bulk-delete", Some(json!({ "ids": [e2, 999999] }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "deleted": 1, "failed": 1 }));
}

#[tokio::test]
async fn save_graph_preserves_f1_and_rejects_cycles() {
    let srv = start_server().await;
    let (item1, item2) = {
        let c = srv.state.db.acquire().unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (NULL, 'G', 1)", []).unwrap();
        let g = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Step One', 'echo one')", [g]).unwrap();
        let i1 = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Step Two', 'echo {arg}')", [g]).unwrap();
        let i2 = c.last_insert_rowid();
        (i1, i2)
    };

    let r = req(&srv, "POST", "/api/flows", Some(json!({ "name": "DAG", "is_template": true }))).await;
    let flow_id = json_body(&r)["id"].as_i64().unwrap();

    // Save graph with F1 non-edge input mappings (item-name ref, literal, multi-placeholder)
    let f1_mapping = json!({
        "arg": "{Step One.stdout}",
        "literal": "static-value",
        "multi": "{Step One.host}:{Step One.port}",
        "parsed": { "source": "{0.stdout}", "parser": "(ok)" }
    });
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [
                {
                    "checklist_item_id": item1,
                    "input_mapping": {},
                    "on_failure": "continue",
                    "target_mode": "inherit",
                    "target_filter": {},
                    "ui_position": { "x": 10, "y": 20 }
                },
                {
                    "checklist_item_id": item2,
                    "input_mapping": f1_mapping,
                    "condition": "\"{0.stdout}\" != \"\"",
                    "on_failure": "stop",
                    "timeout_override": 30,
                    "target_mode": "filtered",
                    "target_filter": { "tags": ["web"] },
                    "ui_position": { "x": 10, "y": 180 }
                }
            ],
            "edges": [[0, 1]]
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));

    // Verify order_index derived from DAG and F1 mappings stored verbatim
    let r = req(&srv, "GET", &format!("/api/flows/{flow_id}"), None).await;
    let detail = json_body(&r);
    let steps = detail["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["step"]["order_index"], 0);
    assert_eq!(steps[1]["step"]["order_index"], 1);
    assert_eq!(steps[1]["step"]["input_mapping"], f1_mapping);
    assert_eq!(steps[1]["step"]["timeout_override"], 30);
    assert_eq!(steps[1]["step"]["target_mode"], "filtered");
    assert_eq!(steps[1]["step"]["target_filter"], json!({ "tags": ["web"] }));
    assert_eq!(detail["flow"]["flow_definition"]["edges"], json!([{ "source": 0, "target": 1 }]));

    // Reject cycle with 400
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [
                { "checklist_item_id": item1 },
                { "checklist_item_id": item2 }
            ],
            "edges": [[0, 1], [1, 0]]
        })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(json_body(&r)["error"].as_str().unwrap().to_lowercase().contains("cycle"));

    // Reject out-of-bounds edge with 400
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [{ "checklist_item_id": item1 }],
            "edges": [[0, 5]]
        })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Reject invalid timeout_override with 400
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [{ "checklist_item_id": item1, "timeout_override": 0 }],
            "edges": []
        })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);
}

#[tokio::test]
async fn export_and_import_flows() {
    let srv = start_server().await;
    let item_id = {
        let c = srv.state.db.acquire().unwrap();
        c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (NULL, 'G', 1)", []).unwrap();
        let g = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'KnownItem', 'echo hi')", [g]).unwrap();
        c.last_insert_rowid()
    };

    let r = req(&srv, "POST", "/api/flows", Some(json!({ "name": "ExportMe", "is_template": true, "tags": ["t1"] }))).await;
    let flow_id = json_body(&r)["id"].as_i64().unwrap();
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [{ "checklist_item_id": item_id, "input_mapping": { "x": "y" } }],
            "edges": []
        })),
    )
    .await;
    assert_eq!(r.status, 200);

    // Export single flow as attachment
    let r = req(&srv, "GET", &format!("/api/flows/export?flow_id={flow_id}"), None).await;
    assert_eq!(r.status, 200);
    assert!(r.headers.get("content-type").unwrap().contains("application/json"));
    assert!(r.headers.get("content-disposition").unwrap().contains("attachment;"));
    let exported = json_body(&r);
    assert_eq!(exported["flows"].as_array().unwrap().len(), 1);
    assert_eq!(exported["flows"][0]["name"], "ExportMe");
    assert_eq!(exported["flows"][0]["steps"][0]["checklist_item_name"], "KnownItem");

    // Import into a project with one valid step and one missing item -> warning returned
    let project_id = {
        let c = srv.state.db.acquire().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('Imp')", []).unwrap();
        c.last_insert_rowid()
    };
    let import_doc = json!({
        "flows": [
            exported["flows"][0].clone(),
            {
                "name": "Partial",
                "steps": [{ "checklist_item_name": "MissingItem" }]
            }
        ]
    });
    let r = req(&srv, "POST", &format!("/api/flows/import?project_id={project_id}"), Some(import_doc)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let report = json_body(&r);
    assert_eq!(report["count"], 1);
    assert!(!report["warnings"].as_array().unwrap().is_empty());

    // Invalid import payload -> 400
    let r = req(&srv, "POST", "/api/flows/import", Some(json!({ "wrong": [] }))).await;
    assert_eq!(r.status, 400, "{}", r.body);
}

#[tokio::test]
async fn start_pause_resume_cancel_and_run_status_with_fallback() {
    let srv = start_server().await;
    let (project_id, host_id, item1, item2, fallback_exec_id) = {
        let c = srv.state.db.acquire().unwrap();
        let p = rustabars::projects::create(
            &c,
            &srv.state.paths,
            &rustabars::projects::NewProject {
                name: "RunP".into(),
                description: None,
                scope: json!({}),
                status: rustabars::model::ProjectStatus::Active,
            },
        )
        .unwrap();
        c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.1')", [p]).unwrap();
        let h = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (?1, 'G', 0)", [p]).unwrap();
        let g = c.last_insert_rowid();
        // Step 1 sleeps briefly so pause/resume/cancel can act on an active run
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Slow', 'sleep 30')", [g]).unwrap();
        let i1 = c.last_insert_rowid();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'After', 'echo done')", [g]).unwrap();
        let i2 = c.last_insert_rowid();
        // Prior standalone execution for item2 on this host (fallback target)
        c.execute("INSERT INTO executions (item_id, host_id, status, command) VALUES (?1, ?2, 'completed', 'echo old')", [i2, h]).unwrap();
        let fb = c.last_insert_rowid();
        (p, h, i1, i2, fb)
    };

    let r = req(&srv, "POST", "/api/flows", Some(json!({ "project_id": project_id, "name": "LiveFlow" }))).await;
    let flow_id = json_body(&r)["id"].as_i64().unwrap();
    let r = req(
        &srv,
        "PUT",
        &format!("/api/flows/{flow_id}/graph"),
        Some(json!({
            "steps": [
                { "checklist_item_id": item1 },
                { "checklist_item_id": item2 }
            ],
            "edges": [[0, 1]]
        })),
    )
    .await;
    assert_eq!(r.status, 200);

    // Start flow
    let r = req(
        &srv,
        "POST",
        &format!("/api/flows/{flow_id}/start"),
        Some(json!({ "host_id": host_id, "variables": { "foo": "bar" } })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let run_id = json_body(&r)["flow_execution_id"].as_str().unwrap().to_string();

    // GET runs list
    let r = req(&srv, "GET", &format!("/api/flows/{flow_id}/runs"), None).await;
    assert_eq!(r.status, 200);
    let runs = json_body(&r);
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["id"], run_id);

    // GET /api/flows?project_id= populates latest_run
    let r = req(&srv, "GET", &format!("/api/flows?project_id={project_id}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)[0]["latest_run"]["id"], run_id);

    // GET /api/flow-runs/{run_id} includes step status + fallback_execution_id for unstarted step 2
    let r = req(&srv, "GET", &format!("/api/flow-runs/{run_id}"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let view = json_body(&r);
    assert_eq!(view["run"]["id"], run_id);
    assert_eq!(view["run"]["status"], "running");
    assert_eq!(view["flow"]["id"], flow_id);
    let steps = view["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert!(steps[0]["status"]["execution_id"].is_i64());
    assert!(steps[0].get("fallback_execution_id").is_none() || steps[0]["fallback_execution_id"].is_null());
    assert!(steps[1]["status"]["execution_id"].is_null());
    assert_eq!(steps[1]["fallback_execution_id"], fallback_exec_id);

    // 404 on missing run
    assert_eq!(req(&srv, "GET", "/api/flow-runs/no-such-run", None).await.status, 404);

    // Pause
    let r = req(&srv, "POST", &format!("/api/flow-runs/{run_id}/pause"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let r = req(&srv, "GET", &format!("/api/flow-runs/{run_id}"), None).await;
    assert_eq!(json_body(&r)["run"]["status"], "paused");

    // Resume
    let r = req(&srv, "POST", &format!("/api/flow-runs/{run_id}/resume"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let r = req(&srv, "GET", &format!("/api/flow-runs/{run_id}"), None).await;
    assert_eq!(json_body(&r)["run"]["status"], "running");

    // Cancel
    let r = req(&srv, "POST", &format!("/api/flow-runs/{run_id}/cancel"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let r = req(&srv, "GET", &format!("/api/flow-runs/{run_id}"), None).await;
    assert_eq!(json_body(&r)["run"]["status"], "cancelled");

    // Pausing an already-cancelled run returns 409
    let r = req(&srv, "POST", &format!("/api/flow-runs/{run_id}/pause"), None).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Give spawned tasks a moment to clean up before Drop
    tokio::time::sleep(Duration::from_millis(50)).await;
}
