use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::Engine;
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
    let dir = std::env::temp_dir().join(format!("rustabars-web-checklists-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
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

async fn req(srv: &TestServer, method: &str, path: &str, body: Option<&Value>) -> HttpResp {
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n",
        srv.addr, srv.state.token
    );
    if body.is_some() {
        raw.push_str("Content-Type: application/json\r\n");
        raw.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    raw.push_str("Connection: close\r\n\r\n");
    stream.write_all(raw.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(payload.as_bytes()).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let split = out.windows(4).position(|w| w == b"\r\n\r\n").expect("header separator");
    let head = String::from_utf8_lossy(&out[..split]);
    let body = String::from_utf8_lossy(&out[split + 4..]).to_string();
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

fn json_body(r: &HttpResp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("invalid JSON ({e}) status={}: {}", r.status, r.body))
}

#[tokio::test]
async fn groups_and_items_crud() {
    let srv = start_server().await;
    let mut sub = srv.state.bus.subscribe();

    let project_id: i64 = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('Alpha')", []).unwrap();
        conn.last_insert_rowid()
    };

    // Missing group -> 404
    let r = req(&srv, "GET", "/api/checklists/groups/999", None).await;
    assert_eq!(r.status, 404);

    // Missing item -> 404
    let r = req(&srv, "GET", "/api/checklists/items/999", None).await;
    assert_eq!(r.status, 404);

    // Create library group (project_id omitted)
    let r = req(
        &srv,
        "POST",
        "/api/checklists/groups",
        Some(&json!({ "name": "Lib Group", "description": "desc", "is_template": true, "speed_profile": "fast" })),
    )
    .await;
    assert_eq!(r.status, 200);
    let lib_gid = json_body(&r)["id"].as_i64().unwrap();

    // Create project group
    let r = req(
        &srv,
        "POST",
        "/api/checklists/groups",
        Some(&json!({ "project_id": project_id, "name": "Recon", "speed_profile": "stealth", "icon": "search", "color": "#fff" })),
    )
    .await;
    assert_eq!(r.status, 200);
    let proj_gid = json_body(&r)["id"].as_i64().unwrap();

    // Empty project_id query lists library groups
    let r = req(&srv, "GET", "/api/checklists/groups?project_id=", None).await;
    assert_eq!(r.status, 200);
    let groups = json_body(&r);
    assert_eq!(groups.as_array().unwrap().len(), 1);
    assert_eq!(groups[0]["group"]["id"], lib_gid);
    assert_eq!(groups[0]["stats"], json!({ "total": 0, "completed": 0, "percentage": 0.0 }));
    assert_eq!(groups[0]["batch_progress"], json!({}));

    // Update group
    let r = req(&srv, "PUT", &format!("/api/checklists/groups/{proj_gid}"), Some(&json!({ "name": "Recon v2" }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)["group"]["name"], "Recon v2");

    // Validation error on bad speed_profile -> 400
    let r = req(&srv, "PUT", &format!("/api/checklists/groups/{proj_gid}"), Some(&json!({ "speed_profile": "turbo" }))).await;
    assert_eq!(r.status, 400);

    // Create item
    let r = req(
        &srv,
        "POST",
        &format!("/api/checklists/groups/{proj_gid}/items"),
        Some(&json!({ "name": "Port Scan", "command_template": "nmap {target}", "output_regex": { "ports": r"(\d+)/open" } })),
    )
    .await;
    assert_eq!(r.status, 200);
    let item_id = json_body(&r)["id"].as_i64().unwrap();

    // Get item view
    let r = req(&srv, "GET", &format!("/api/checklists/items/{item_id}"), None).await;
    assert_eq!(r.status, 200);
    let iv = json_body(&r);
    assert_eq!(iv["item"]["name"], "Port Scan");
    assert_eq!(iv["execution_count"], 0);
    assert_eq!(iv["has_successful"], false);
    assert!(iv["last_status"].is_null());

    // Update item emits Event::ItemUpdated
    let r = req(&srv, "PUT", &format!("/api/checklists/items/{item_id}"), Some(&json!({ "name": "Full Port Scan" }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)["item"]["name"], "Full Port Scan");

    let ev = tokio::time::timeout(Duration::from_secs(1), sub.recv()).await.unwrap().unwrap();
    assert!(matches!(ev, Event::ItemUpdated { item_id: id } if id == item_id), "unexpected event: {ev:?}");

    // Group detail returns stats & items
    let r = req(&srv, "GET", &format!("/api/checklists/groups/{proj_gid}"), None).await;
    assert_eq!(r.status, 200);
    let gd = json_body(&r);
    assert_eq!(gd["group"]["name"], "Recon v2");
    assert_eq!(gd["stats"]["total"], 1);
    assert_eq!(gd["items"].as_array().unwrap().len(), 1);
    assert_eq!(gd["items"][0]["item"]["id"], item_id);

    // Soft delete item
    let r = req(&srv, "DELETE", &format!("/api/checklists/items/{item_id}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let r = req(&srv, "GET", &format!("/api/checklists/groups/{proj_gid}"), None).await;
    assert_eq!(json_body(&r)["items"].as_array().unwrap().len(), 0);

    // Hard delete group
    let r = req(&srv, "DELETE", &format!("/api/checklists/groups/{proj_gid}?hard=true"), None).await;
    assert_eq!(r.status, 200);
    let r = req(&srv, "GET", &format!("/api/checklists/groups/{proj_gid}"), None).await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn batch_progress_enriched_for_project_groups() {
    let srv = start_server().await;

    let (project_id, item_id, parent_id, other_item_id) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('BatchProj')", []).unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [pid]).unwrap();
        let did = conn.last_insert_rowid();
        conn.execute("INSERT INTO checklist_groups (project_id, ad_domain_id, name) VALUES (?1, ?2, 'G')", [pid, did]).unwrap();
        let gid = conn.last_insert_rowid();
        conn.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Batch Item', 'scan')", [gid]).unwrap();
        let iid = conn.last_insert_rowid();
        conn.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'Superseded Item', 'scan')", [gid]).unwrap();
        let oiid = conn.last_insert_rowid();

        // Active batch parent for item_id with 3 targets: 1 completed, 1 failed, 1 running
        conn.execute(
            "INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'running', 'batch', ?2)",
            rusqlite::params![iid, json!({ "is_batch_parent": true, "target_count": 3 }).to_string()],
        )
        .unwrap();
        let parent_id = conn.last_insert_rowid();
        let child_vars = json!({ "parent_execution_id": parent_id }).to_string();
        conn.execute("INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'completed', 'c1', ?2)", rusqlite::params![iid, child_vars]).unwrap();
        conn.execute("INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'failed', 'c2', ?2)", rusqlite::params![iid, child_vars]).unwrap();
        conn.execute("INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'running', 'c3', ?2)", rusqlite::params![iid, child_vars]).unwrap();

        // Superseded batch parent on other_item_id: a newer standalone run hides it
        conn.execute(
            "INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'completed', 'old-batch', ?2)",
            rusqlite::params![oiid, json!({ "is_batch_parent": true, "target_count": 2 }).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'completed', 'standalone', '{}')",
            [oiid],
        )
        .unwrap();

        (pid, iid, parent_id, oiid)
    };

    let r = req(&srv, "GET", &format!("/api/checklists/groups?project_id={project_id}"), None).await;
    assert_eq!(r.status, 200);
    let list = json_body(&r);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let g = &list[0];
    assert_eq!(g["ad_domain_name"], "corp.local");
    let bp = &g["batch_progress"][item_id.to_string()];
    assert_eq!(
        bp,
        &json!({
            "execution_id": parent_id,
            "status": "running",
            "total": 3,
            "completed": 2,
            "successful": 1
        })
    );
    assert!(g["batch_progress"].get(other_item_id.to_string()).is_none());
}

#[tokio::test]
async fn import_templates_and_json_export_import() {
    let srv = start_server().await;

    let (project_id, domain_id) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('ImpProj')", []).unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'lab.local')", [pid]).unwrap();
        (pid, conn.last_insert_rowid())
    };

    // Create library template group + item
    let r = req(
        &srv,
        "POST",
        "/api/checklists/groups",
        Some(&json!({ "name": "AD Recon", "is_template": true, "speed_profile": "default" })),
    )
    .await;
    let tmpl_gid = json_body(&r)["id"].as_i64().unwrap();
    let r = req(
        &srv,
        "POST",
        &format!("/api/checklists/groups/{tmpl_gid}/items"),
        Some(&json!({ "name": "BloodHound", "command_template": "bloodhound-python -d {domain}" })),
    )
    .await;
    assert_eq!(r.status, 200);

    // Import template into project with domain
    let r = req(
        &srv,
        "POST",
        &format!("/api/projects/{project_id}/checklists/import-templates"),
        Some(&json!({ "template_group_ids": [tmpl_gid], "ad_domain_id": domain_id })),
    )
    .await;
    assert_eq!(r.status, 200);
    let created = json_body(&r)["created_ids"].as_array().unwrap().clone();
    assert_eq!(created.len(), 1);
    let cloned_gid = created[0].as_i64().unwrap();

    // Check cloned group name includes domain
    let r = req(&srv, "GET", &format!("/api/checklists/groups/{cloned_gid}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)["ad_domain_name"], "lab.local");
    assert!(json_body(&r)["group"]["name"].as_str().unwrap().contains("lab.local"));

    // Export single group as attachment
    let r = req(&srv, "GET", &format!("/api/checklists/export?group_id={tmpl_gid}"), None).await;
    assert_eq!(r.status, 200);
    assert!(r.headers.get("content-disposition").is_some_and(|v| v.contains("attachment;") && v.contains("checklists_export_")));
    let exported = json_body(&r);
    assert_eq!(exported["groups"].as_array().unwrap().len(), 1);

    // Import exported JSON into project
    let r = req(
        &srv,
        "POST",
        &format!("/api/checklists/import?project_id={project_id}&ad_domain_id={domain_id}"),
        Some(&exported),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r)["created_ids"].as_array().unwrap().len(), 1);

    // Invalid import payload -> 400
    let r = req(&srv, "POST", "/api/checklists/import", Some(&json!({ "bad": true }))).await;
    assert_eq!(r.status, 400);
}

#[tokio::test]
async fn bulk_delete_groups_and_items() {
    let srv = start_server().await;

    let g1 = json_body(&req(&srv, "POST", "/api/checklists/groups", Some(&json!({ "name": "G1" }))).await)["id"].as_i64().unwrap();
    let g2 = json_body(&req(&srv, "POST", "/api/checklists/groups", Some(&json!({ "name": "G2" }))).await)["id"].as_i64().unwrap();
    let i1 = json_body(&req(&srv, "POST", &format!("/api/checklists/groups/{g1}/items"), Some(&json!({ "name": "I1", "command_template": "echo 1" }))).await)["id"].as_i64().unwrap();
    let i2 = json_body(&req(&srv, "POST", &format!("/api/checklists/groups/{g1}/items"), Some(&json!({ "name": "I2", "command_template": "echo 2" }))).await)["id"].as_i64().unwrap();

    // Bulk hard-delete items (including a non-existent id)
    let r = req(&srv, "POST", "/api/checklists/items/bulk-delete", Some(&json!({ "ids": [i1, i2, 99999], "hard": true }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "deleted": 2 }));

    // Bulk soft-delete groups
    let r = req(&srv, "POST", "/api/checklists/groups/bulk-delete", Some(&json!({ "ids": [g1, g2, 99999], "hard": false }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "deleted": 2 }));

    let g1_row = json_body(&req(&srv, "GET", &format!("/api/checklists/groups/{g1}"), None).await);
    assert_eq!(g1_row["group"]["is_trashed"], true);
}

#[tokio::test]
async fn regex_tester_matches_cmd_notice_and_invalid_pattern() {
    let srv = start_server().await;

    let r = req(
        &srv,
        "POST",
        "/api/checklists/regex-test",
        Some(&json!({
            "patterns": {
                "ports": r"(\d+)/tcp\s+open",
                "whole": "HELLO",
                "line": "^b$",
                "none": "zzz",
                "cmd_pat": "cmd:grep foo",
                "bad": "(unclosed",
                "lookaround": "a(?=b)"
            },
            "sample": "22/tcp open ssh\n80/tcp  open http\nhello\na\nb\nc"
        })),
    )
    .await;
    assert_eq!(r.status, 200);
    let body = json_body(&r);
    assert_eq!(body["matches"]["ports"], json!(["22", "80"]));
    assert_eq!(body["matches"]["whole"], json!(["hello"]));
    assert_eq!(body["matches"]["line"], json!(["b"]));
    assert!(body["matches"].get("none").is_none());
    assert!(body["notices"]["cmd_pat"].as_str().unwrap().contains("Command"));
    assert!(body["errors"]["bad"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(body["errors"]["lookaround"].as_str().is_some_and(|s| !s.is_empty()));
}
