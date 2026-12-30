use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::Engine;
use rustabars::web::{self, AppState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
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
    let dir = std::env::temp_dir().join(format!(
        "rustabars-web-misc-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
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
    headers: HashMap<String, String>,
    body: String,
}

async fn http_req(srv: &TestServer, method: &str, path: &str, body: Option<&str>) -> HttpResp {
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let body_bytes = body.unwrap_or("").as_bytes();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n",
        srv.addr, srv.state.token
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.unwrap();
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
    serde_json::from_str(&resp.body).unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", resp.body))
}

#[tokio::test]
async fn project_and_library_variables_crud_and_import() {
    let srv = start_server().await;
    let mut rx = srv.state.bus.subscribe();

    // Seed project, host, AD domain
    let (project_id, host_id, domain_id) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('Eng')", []).unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO hosts (project_id, ip_address, hostname) VALUES (?1, '10.0.0.5', 'dc01')",
            [pid],
        )
        .unwrap();
        let hid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')",
            [pid],
        )
        .unwrap();
        let did = conn.last_insert_rowid();
        (pid, hid, did)
    };

    // Validation errors -> 400
    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables"),
        Some(&json!({ "key": "", "value": "x" }).to_string()),
    )
    .await;
    assert_eq!(r.status, 400);

    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables"),
        Some(&json!({ "key": "empty_val", "value": null }).to_string()),
    )
    .await;
    assert_eq!(r.status, 400);

    // Create global, host-scoped, and domain-scoped project variables
    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables"),
        Some(&json!({ "key": "TARGET", "value": "10.0.0.5" }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let global_id = json_body(&r)["id"].as_i64().unwrap();

    // Verify Event::VariableUpdated emitted after commit
    match rx.try_recv().expect("expected VariableUpdated event") {
        Event::VariableUpdated { project_id: p, key } => {
            assert_eq!(p, project_id);
            assert_eq!(key, "TARGET");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables"),
        Some(&json!({ "key": "USER", "value": "alice", "var_type": "string", "host_id": host_id }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let host_var_id = json_body(&r)["id"].as_i64().unwrap();

    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables"),
        Some(&json!({ "key": "DC_LIST", "value": ["10.0.0.5"], "var_type": "list", "ad_domain_id": domain_id }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let domain_var_id = json_body(&r)["id"].as_i64().unwrap();

    // List project variables with host_label and domain_name
    let r = http_req(&srv, "GET", &format!("/api/projects/{project_id}/variables"), None).await;
    assert_eq!(r.status, 200);
    let list = json_body(&r).as_array().unwrap().clone();
    assert_eq!(list.len(), 3);

    let dc_row = list.iter().find(|x| x["variable"]["id"] == domain_var_id).unwrap();
    assert_eq!(dc_row["domain_name"], "corp.local");
    assert!(dc_row.get("host_label").is_none_or(Value::is_null));

    let target_row = list.iter().find(|x| x["variable"]["id"] == global_id).unwrap();
    assert_eq!(target_row["variable"]["key"], "TARGET");
    assert_eq!(target_row["variable"]["value"], "10.0.0.5");

    let user_row = list.iter().find(|x| x["variable"]["id"] == host_var_id).unwrap();
    assert_eq!(user_row["host_label"], "dc01");

    // Delete single variable + 404 on repeat
    let r = http_req(&srv, "DELETE", &format!("/api/variables/{global_id}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let r = http_req(&srv, "DELETE", &format!("/api/variables/{global_id}"), None).await;
    assert_eq!(r.status, 404);

    // Bulk delete project variables (1 existing, 1 missing)
    let r = http_req(
        &srv,
        "POST",
        "/api/variables/bulk-delete",
        Some(&json!({ "ids": [host_var_id, 999999] }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "deleted": 1, "failed": 1 }));

    // Library variables CRUD
    let r = http_req(
        &srv,
        "POST",
        "/api/library/variables",
        Some(&json!({ "key": "WORDLIST", "value": "/usr/share/wordlists/rockyou.txt", "var_type": "file", "description": "Default list", "is_default_import": true }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let lib_id1 = json_body(&r)["id"].as_i64().unwrap();

    let r = http_req(
        &srv,
        "POST",
        "/api/library/variables",
        Some(&json!({ "key": "THREADS", "value": 10, "var_type": "int" }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let lib_id2 = json_body(&r)["id"].as_i64().unwrap();

    let r = http_req(&srv, "GET", "/api/library/variables", None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r).as_array().unwrap().len(), 2);

    // Update library variable
    let r = http_req(
        &srv,
        "PUT",
        &format!("/api/library/variables/{lib_id2}"),
        Some(&json!({ "value": 20, "description": "Fast" }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));

    // Missing library variable -> 404
    let r = http_req(&srv, "PUT", "/api/library/variables/999999", Some(&json!({ "value": 1 }).to_string())).await;
    assert_eq!(r.status, 404);

    // Duplicate key rename -> 409
    let r = http_req(
        &srv,
        "PUT",
        &format!("/api/library/variables/{lib_id2}"),
        Some(&json!({ "key": "WORDLIST" }).to_string()),
    )
    .await;
    assert_eq!(r.status, 409);

    // Import library variables into project (domain scope)
    let r = http_req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/variables/import-library"),
        Some(&json!({ "variable_ids": [lib_id1, lib_id2], "ad_domain_id": domain_id }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "imported": 2 }));

    // Export library variables
    let r = http_req(&srv, "GET", "/api/library/variables/export", None).await;
    assert_eq!(r.status, 200);
    let disp = r.headers.get("content-disposition").expect("content-disposition");
    assert!(disp.contains("attachment") && disp.contains("library_variables.json"), "{disp}");
    let exported = json_body(&r);
    assert_eq!(exported["variables"].as_array().unwrap().len(), 2);

    // Delete single + bulk delete library variables
    let r = http_req(&srv, "DELETE", &format!("/api/library/variables/{lib_id1}"), None).await;
    assert_eq!(r.status, 200);
    let r = http_req(&srv, "DELETE", &format!("/api/library/variables/{lib_id1}"), None).await;
    assert_eq!(r.status, 404);

    let r = http_req(
        &srv,
        "POST",
        "/api/library/variables/bulk-delete",
        Some(&json!({ "ids": [lib_id2, 888888] }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "deleted": 1, "failed": 1 }));

    // Invalid import format -> 400
    let r = http_req(&srv, "POST", "/api/library/variables/import", Some(&json!({ "bad": [] }).to_string())).await;
    assert_eq!(r.status, 400);

    // Re-import exported library variables
    let r = http_req(&srv, "POST", "/api/library/variables/import", Some(&exported.to_string())).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "imported": 2 }));
}

#[tokio::test]
async fn whole_library_export_and_import() {
    let srv = start_server().await;

    // Seed a library checklist group, item, flow, step, and variable
    {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (NULL, 'Recon', 1)", []).unwrap();
        let gid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Nmap Quick', 'nmap {TARGET}')",
            [gid],
        )
        .unwrap();
        let iid = conn.last_insert_rowid();
        conn.execute("INSERT INTO flows (project_id, name, is_template) VALUES (NULL, 'Quick Flow', 1)", []).unwrap();
        let fid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO flow_steps (flow_id, checklist_item_id, order_index) VALUES (?1, ?2, 0)",
            [fid, iid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO library_variables (\"key\", value, var_type, description, is_default_import) VALUES ('RATE', '100', 'string', 'pkt rate', 1)",
            [],
        )
        .unwrap();
    }

    // Export whole library
    let r = http_req(&srv, "GET", "/api/library/export", None).await;
    assert_eq!(r.status, 200);
    let disp = r.headers.get("content-disposition").expect("content-disposition");
    assert!(disp.contains("attachment") && disp.contains("rustabars_library.json"), "{disp}");
    assert!(r.headers.get("content-type").is_some_and(|v| v.contains("application/json")));
    let doc = json_body(&r);
    assert_eq!(doc["checklists"]["groups"].as_array().unwrap().len(), 1);
    assert_eq!(doc["flows"]["flows"].as_array().unwrap().len(), 1);
    assert_eq!(doc["variables"]["variables"].as_array().unwrap().len(), 1);

    // Invalid library JSON -> 400
    let r = http_req(&srv, "POST", "/api/library/import", Some(&json!({ "checklists": { "groups": [{}] } }).to_string())).await;
    assert_eq!(r.status, 400);

    // Import into a clean server
    let srv2 = start_server().await;
    let r = http_req(&srv2, "POST", "/api/library/import", Some(&doc.to_string())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rep = json_body(&r);
    assert_eq!(rep["groups"], 1);
    assert_eq!(rep["items"], 1);
    assert_eq!(rep["flows"], 1);
    assert_eq!(rep["variables"], 1);
    assert_eq!(rep["skipped_steps"], json!([]));

    // Large payload (> 2 MiB default axum limit) succeeds because of 100 MB limit
    let big_desc = "a".repeat(3 * 1024 * 1024);
    let big_doc = json!({
        "variables": {
            "variables": [
                { "key": "BIG_VAR", "value": "ok", "var_type": "string", "description": big_desc }
            ]
        },
        "flows": {
            "flows": [
                {
                    "name": "Missing Item Flow",
                    "steps": [
                        { "checklist_item_name": "Does Not Exist", "order_index": 0 }
                    ]
                }
            ]
        }
    });
    let r = http_req(&srv2, "POST", "/api/library/import", Some(&big_doc.to_string())).await;
    assert_eq!(r.status, 200, "expected large library import to pass, got {}: {}", r.status, r.body);
    let rep = json_body(&r);
    assert_eq!(rep["variables"], 1);
    assert_eq!(rep["flows"], 1);
    assert_eq!(rep["skipped_steps"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn global_search_scopes_and_regex() {
    let srv = start_server().await;

    let project_id = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('SearchProj')", []).unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO hosts (project_id, ip_address, hostname, notes) VALUES (?1, '10.1.2.3', 'web01', 'secret_token_alpha')",
            [pid],
        )
        .unwrap();
        let hid = conn.last_insert_rowid();
        conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'G1')", [pid]).unwrap();
        let gid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Scan Item', 'nmap')",
            [gid],
        )
        .unwrap();
        let iid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO executions (item_id, host_id, status, command, stdout, stderr) VALUES (?1, ?2, 'completed', 'curl http://web01', 'found secret_token_beta here\nok line', 'warn xy')",
            rusqlite::params![iid, hid],
        )
        .unwrap();
        let eid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO discovered_files (host_id, execution_id, share_name, path, name, file_type) VALUES (?1, ?2, 'IPC$', '/conf/secret_token_gamma.txt', 'secret_token_gamma.txt', 'file')",
            rusqlite::params![hid, eid],
        )
        .unwrap();
        pid
    };

    // Missing project_id -> 400
    assert_eq!(http_req(&srv, "GET", "/api/search?q=secret", None).await.status, 400);
    // Missing/empty q -> 400
    assert_eq!(http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q="), None).await.status, 400);
    // Unknown scope -> 400
    assert_eq!(http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q=secret&scopes=bogus"), None).await.status, 400);
    // Bad regex -> 400
    assert_eq!(http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q=%5Bunclosed&regex=true"), None).await.status, 400);

    // Plain search across all default scopes
    let r = http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q=secret_token"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let body = json_body(&r);
    assert_eq!(body["total"], 3);
    assert_eq!(body["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
    let logs = body["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["item_name"], "Scan Item");
    assert_eq!(logs[0]["command"], "curl http://web01");
    assert!(logs[0]["execution_id"].is_i64());
    assert!(logs[0]["item_id"].is_i64());
    assert!(logs[0]["host_id"].is_i64());
    let matches = logs[0]["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["field"], "stdout");
    assert!(matches[0]["text"].as_str().unwrap().contains("secret_token_beta"));

    // Scoped search (hosts only)
    let r = http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q=secret_token&scopes=hosts"), None).await;
    assert_eq!(r.status, 200);
    let body = json_body(&r);
    assert_eq!(body["total"], 1);
    assert_eq!(body["hosts"].as_array().unwrap().len(), 1);
    assert!(body["logs"].as_array().unwrap().is_empty());
    assert!(body["files"].as_array().unwrap().is_empty());

    // Short query (LIKE fallback)
    let r = http_req(&srv, "GET", &format!("/api/search?project_id={project_id}&q=xy&scopes=logs"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)["total"], 1);

    // Regex search
    let r = http_req(
        &srv,
        "GET",
        &format!("/api/search?project_id={project_id}&q=secret_token_(alpha%7Cgamma)&regex=true&scopes=logs,files,hosts"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let body = json_body(&r);
    assert_eq!(body["total"], 2);
    assert_eq!(body["logs"].as_array().unwrap().len(), 0);
    assert_eq!(body["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn mcp_settings_get_update_toggle_and_token_rotate() {
    let srv = start_server().await;

    let free_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    // Initial GET
    let r = http_req(&srv, "GET", "/api/settings/mcp", None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let initial = json_body(&r);
    assert_eq!(initial["config"]["enabled"], false);
    assert_eq!(initial["running"], false);
    assert!(initial.get("running_port").is_none_or(Value::is_null));
    assert!(initial["host"].is_string());
    assert!(initial["url"].as_str().unwrap().ends_with("/mcp"));
    assert!(initial["claude_command"].as_str().unwrap().contains("claude mcp add"));
    assert!(!initial["tools"].as_array().unwrap().is_empty());
    let orig_token = initial["config"]["token"].as_str().unwrap().to_string();

    // Invalid ports -> 400
    assert_eq!(http_req(&srv, "PUT", "/api/settings/mcp", Some(&json!({ "port": 0 }).to_string())).await.status, 400);
    assert_eq!(http_req(&srv, "PUT", "/api/settings/mcp", Some(&json!({ "port": 65536 }).to_string())).await.status, 400);

    // Enable on ephemeral port (local only)
    let r = http_req(
        &srv,
        "PUT",
        "/api/settings/mcp",
        Some(&json!({ "enabled": true, "port": free_port, "lan": false }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let started = json_body(&r);
    assert_eq!(started["config"]["enabled"], true);
    assert_eq!(started["config"]["port"], free_port);
    assert_eq!(started["config"]["lan"], false);
    assert_eq!(started["running"], true);
    assert_eq!(started["running_port"], free_port);
    assert!(started["url"].as_str().unwrap().contains(&format!(":{free_port}/mcp")));
    assert!(srv.state.paths.data.join("mcp.txt").exists());

    // Rotate token while running
    let r = http_req(&srv, "PUT", "/api/settings/mcp", Some(&json!({ "regenerate_token": true }).to_string())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rotated = json_body(&r);
    let new_token = rotated["config"]["token"].as_str().unwrap().to_string();
    assert_ne!(new_token, orig_token);
    assert!(rotated["claude_command"].as_str().unwrap().contains(&new_token));
    assert_eq!(rotated["running"], true);
    assert_eq!(rotated["running_port"], free_port);

    // Disable
    let r = http_req(&srv, "PUT", "/api/settings/mcp", Some(&json!({ "enabled": false }).to_string())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let stopped = json_body(&r);
    assert_eq!(stopped["config"]["enabled"], false);
    assert_eq!(stopped["running"], false);
    assert!(stopped.get("running_port").is_none_or(Value::is_null));
}

#[tokio::test]
async fn app_settings_get_update_and_validation() {
    let srv = start_server().await;

    // Initial GET returns default 3600
    let r = http_req(&srv, "GET", "/api/settings", None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r)["default_timeout"], 3600);

    // Invalid values -> 400
    assert_eq!(http_req(&srv, "PUT", "/api/settings", Some(&json!({ "default_timeout": 0 }).to_string())).await.status, 400);
    assert_eq!(http_req(&srv, "PUT", "/api/settings", Some(&json!({ "default_timeout": -10 }).to_string())).await.status, 400);

    // Valid update persists and is returned on subsequent GET
    let r = http_req(&srv, "PUT", "/api/settings", Some(&json!({ "default_timeout": 1800 }).to_string())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r)["default_timeout"], 1800);

    let r = http_req(&srv, "GET", "/api/settings", None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r)["default_timeout"], 1800);
}
