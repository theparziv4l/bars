use rustabars::db::{self, Paths};
use rustabars::events;
use rustabars::exec::run::Engine;
use rustabars::hosts;
use rustabars::web::{self, AppState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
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
        "rustabars-web-projects-{}-{}",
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

async fn req(srv: &TestServer, method: &str, path: &str, body: Option<&Value>) -> HttpResp {
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    let body_str = body.map(|v| v.to_string()).unwrap_or_default();
    let mut raw_req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n",
        srv.addr, srv.state.token
    );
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
    serde_json::from_str(&resp.body).unwrap_or_else(|e| panic!("invalid JSON ({e}) [{}]: {}", resp.status, resp.body))
}

#[tokio::test]
async fn projects_crud_and_rename() {
    let srv = start_server().await;

    // Empty name -> 400
    let r = req(&srv, "POST", "/api/projects", Some(&json!({ "name": "   " }))).await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Invalid DNS servers -> 400 (no project left behind)
    let r = req(
        &srv,
        "POST",
        "/api/projects",
        Some(&json!({ "name": "BadDns", "dns_servers": "not-an-ip" })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);

    let list = req(&srv, "GET", "/api/projects", None).await;
    assert_eq!(list.status, 200);
    assert_eq!(json_body(&list).as_array().unwrap().len(), 0);

    // Create project without DNS servers (must not touch network)
    let r = req(
        &srv,
        "POST",
        "/api/projects",
        Some(&json!({
            "name": "Acme Pentest",
            "description": "Q4 external",
            "domains": ["corp.local", "corp.local", ""]
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let created = json_body(&r);
    let pid = created["id"].as_i64().unwrap();
    assert_eq!(created["summary"]["project"]["name"], "Acme Pentest");
    assert_eq!(created["summary"]["project"]["description"], "Q4 external");
    assert_eq!(created["summary"]["project"]["status"], "planning");
    assert_eq!(created["summary"]["host_count"], 0);
    assert_eq!(created["summary"]["progress"], 0.0);
    assert_eq!(created["summary"]["item_count"], 0);
    assert_eq!(created["summary"]["done_count"], 0);
    assert_eq!(created["dns_results"], json!([]));

    // GET /api/projects/{id}
    let r = req(&srv, "GET", &format!("/api/projects/{pid}"), None).await;
    assert_eq!(r.status, 200);
    let got = json_body(&r);
    assert_eq!(got["summary"]["project"]["id"], pid);
    assert_eq!(got["dns_servers"], json!([]));

    // Missing project -> 404
    assert_eq!(req(&srv, "GET", "/api/projects/99999", None).await.status, 404);

    // Invalid status filter -> 400
    assert_eq!(req(&srv, "GET", "/api/projects?status=bogus", None).await.status, 400);

    // PUT rename + status + scope + extra_data
    let r = req(
        &srv,
        "PUT",
        &format!("/api/projects/{pid}"),
        Some(&json!({
            "name": "Acme Renamed",
            "status": "active",
            "scope": { "ips": ["10.0.0.1"], "cidrs": ["10.0.0.0/24"] },
            "extra_data": { "client": "Acme Inc" }
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let updated = json_body(&r);
    assert_eq!(updated["summary"]["project"]["name"], "Acme Renamed");
    assert_eq!(updated["summary"]["project"]["status"], "active");
    assert_eq!(updated["summary"]["project"]["scope"]["ips"], json!(["10.0.0.1"]));
    assert_eq!(updated["summary"]["project"]["extra_data"]["client"], "Acme Inc");

    // Bad status update -> 400
    let r = req(&srv, "PUT", &format!("/api/projects/{pid}"), Some(&json!({ "status": "nope" }))).await;
    assert_eq!(r.status, 400);

    // Bad name update -> 400
    let r = req(&srv, "PUT", &format!("/api/projects/{pid}"), Some(&json!({ "name": "" }))).await;
    assert_eq!(r.status, 400);

    // Filtered list
    let r = req(&srv, "GET", "/api/projects?status=active&search=renamed", None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r).as_array().unwrap().len(), 1);

    let r = req(&srv, "GET", "/api/projects?status=completed", None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r).as_array().unwrap().len(), 0);

    // Delete -> 200, subsequent GET/PUT/DELETE -> 404
    let r = req(&srv, "DELETE", &format!("/api/projects/{pid}"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    assert_eq!(req(&srv, "GET", &format!("/api/projects/{pid}"), None).await.status, 404);
    assert_eq!(req(&srv, "PUT", &format!("/api/projects/{pid}"), Some(&json!({ "name": "X" }))).await.status, 404);
    assert_eq!(req(&srv, "DELETE", &format!("/api/projects/{pid}"), None).await.status, 404);
}

#[tokio::test]
async fn export_and_import_roundtrip() {
    let srv = start_server().await;

    let created = json_body(
        &req(&srv, "POST", "/api/projects", Some(&json!({ "name": "Export Me", "domains": ["example.local"] }))).await,
    );
    let pid = created["id"].as_i64().unwrap();

    // Add a host so we can verify child rows travel too
    {
        let conn = srv.state.db.acquire().unwrap();
        let hid = hosts::create(&conn, pid, &json!({ "ip_address": "10.10.10.5", "hostname": "web01" })).unwrap();
        conn.execute(
            "INSERT INTO services (host_id, port, protocol, name, state) VALUES (?1, 80, 'tcp', 'http', 'open')",
            [hid],
        )
        .unwrap();
    }

    // Export
    let exp = req(&srv, "GET", &format!("/api/projects/{pid}/export"), None).await;
    assert_eq!(exp.status, 200, "{}", exp.body);
    assert!(exp.headers.get("content-type").is_some_and(|v| v.contains("application/json")));
    let disp = exp.headers.get("content-disposition").expect("content-disposition header");
    assert!(disp.starts_with("attachment; filename=\"Export_Me_"), "{disp}");
    assert!(disp.ends_with(".rustabars.json\""), "{disp}");

    let doc: Value = serde_json::from_str(&exp.body).unwrap();
    assert_eq!(doc["format"], "rustabars-project");
    assert_eq!(doc["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(doc["ad_domains"].as_array().unwrap().len(), 1);

    // Export missing project -> 404
    assert_eq!(req(&srv, "GET", "/api/projects/99999/export", None).await.status, 404);

    // Bad import doc -> 400
    let bad = req(&srv, "POST", "/api/projects/import", Some(&json!({ "format": "wrong", "version": 1 }))).await;
    assert_eq!(bad.status, 400, "{}", bad.body);

    // Valid import roundtrip
    let imp = req(&srv, "POST", "/api/projects/import", Some(&doc)).await;
    assert_eq!(imp.status, 200, "{}", imp.body);
    let rep = json_body(&imp);
    let new_pid = rep["project_id"].as_i64().unwrap();
    assert_ne!(new_pid, pid);
    assert!(rep["project_name"].as_str().unwrap().contains("Export Me"));
    assert!(rep["warnings"].is_array());

    let got = json_body(&req(&srv, "GET", &format!("/api/projects/{new_pid}"), None).await);
    assert_eq!(got["summary"]["host_count"], 1);
    let domains = json_body(&req(&srv, "GET", &format!("/api/projects/{new_pid}/ad-domains"), None).await);
    assert_eq!(domains["domains"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn import_refused_while_running() {
    let srv = start_server().await;

    let created = json_body(&req(&srv, "POST", "/api/projects", Some(&json!({ "name": "Active Proj" }))).await);
    let pid = created["id"].as_i64().unwrap();
    let doc = json_body(&req(&srv, "GET", &format!("/api/projects/{pid}/export"), None).await);

    // Insert a running execution in the DB (also mirrors engine active guard)
    {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'G')", [pid]).unwrap();
        let gid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'I', 'sleep 5')",
            [gid],
        )
        .unwrap();
        let iid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO executions (item_id, status, command) VALUES (?1, 'running', 'sleep 5')",
            [iid],
        )
        .unwrap();
    }

    let imp = req(&srv, "POST", "/api/projects/import", Some(&doc)).await;
    assert_eq!(imp.status, 409, "{}", imp.body);
    assert!(json_body(&imp)["error"].as_str().unwrap().to_lowercase().contains("running"));
}

#[tokio::test]
async fn export_ips_and_services() {
    let srv = start_server().await;

    let created = json_body(&req(&srv, "POST", "/api/projects", Some(&json!({ "name": "Scan Targets" }))).await);
    let pid = created["id"].as_i64().unwrap();

    let (h1, h2);
    {
        let conn = srv.state.db.acquire().unwrap();
        h1 = hosts::create(&conn, pid, &json!({ "ip_address": "10.0.0.10", "hostname": "a" })).unwrap();
        h2 = hosts::create(&conn, pid, &json!({ "ip_address": "10.0.0.20", "hostname": "b" })).unwrap();
        conn.execute(
            "INSERT INTO services (host_id, port, protocol, name, state) VALUES (?1, 80, 'tcp', 'http', 'open'), (?2, 445, 'tcp', 'smb', 'open'), (?1, 9999, 'tcp', 'weirdsvc', 'open')",
            [h1, h2],
        )
        .unwrap();
    }

    // Empty host_ids -> 400
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/export-ips"), Some(&json!({ "host_ids": [] }))).await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Selected host_ids
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/export-ips"), Some(&json!({ "host_ids": [h1] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let msg = json_body(&r)["message"].as_str().unwrap().to_string();
    assert!(msg.contains("Exported 1 IP"), "{msg}");

    // Export all IPs (empty body)
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/export-ips"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(json_body(&r)["message"].as_str().unwrap().contains("Exported 2 IPs"));

    // Export services
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/export-services"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let msg = json_body(&r)["message"].as_str().unwrap().to_string();
    assert!(msg.contains("Exported 3 services"), "{msg}");

    // Check written files exist in project folder
    let proj_dir = srv.state.db.acquire().unwrap();
    let dir = rustabars::projects::project_path(&proj_dir, pid).unwrap();
    drop(proj_dir);
    assert_eq!(std::fs::read_to_string(dir.join("scope/targets.txt")).unwrap(), "10.0.0.10\n10.0.0.20\n");
    assert_eq!(std::fs::read_to_string(dir.join("services/http_open_hosts.txt")).unwrap(), "10.0.0.10\n");
    assert_eq!(std::fs::read_to_string(dir.join("services/http_open_ports.txt")).unwrap(), "80");

    // Script scan endpoint
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/script-scan"), Some(&json!({ "host_ids": [h1, h2] }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let scan = json_body(&r);
    assert!(scan["group_id"].as_i64().unwrap() > 0);
    assert_eq!(scan["item_ids"].as_array().unwrap().len(), 2);
    assert_eq!(scan["skipped"], json!(["weirdsvc"]));

    // Invalid extra_args -> 400
    let r = req(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/script-scan"),
        Some(&json!({ "extra_args": "; rm -rf /" })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Missing project -> 404
    assert_eq!(req(&srv, "POST", "/api/projects/99999/export-services", None).await.status, 404);
    assert_eq!(req(&srv, "POST", "/api/projects/99999/export-ips", None).await.status, 404);
}

#[tokio::test]
async fn smb_creds_roundtrip() {
    let srv = start_server().await;

    let created = json_body(&req(&srv, "POST", "/api/projects", Some(&json!({ "name": "SMB Proj" }))).await);
    let pid = created["id"].as_i64().unwrap();

    // Defaults are empty strings
    let r = req(&srv, "GET", &format!("/api/projects/{pid}/smb-credentials"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "username": "", "password": "", "domain": "" }));

    // Save credentials
    let r = req(
        &srv,
        "PUT",
        &format!("/api/projects/{pid}/smb-credentials"),
        Some(&json!({ "username": "alice", "password": "s3cr3t!", "domain": "CORP" })),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));

    let r = req(&srv, "GET", &format!("/api/projects/{pid}/smb-credentials"), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "username": "alice", "password": "s3cr3t!", "domain": "CORP" }));

    // Missing project -> 404
    assert_eq!(req(&srv, "GET", "/api/projects/99999/smb-credentials", None).await.status, 404);
    assert_eq!(
        req(&srv, "PUT", "/api/projects/99999/smb-credentials", Some(&json!({ "username": "x", "password": "y", "domain": "z" }))).await.status,
        404
    );
}

#[tokio::test]
async fn ad_domains_crud_and_dns_servers() {
    let srv = start_server().await;

    let created = json_body(&req(&srv, "POST", "/api/projects", Some(&json!({ "name": "AD Proj" }))).await);
    let pid = created["id"].as_i64().unwrap();

    // Empty name -> 400
    let r = req(&srv, "POST", &format!("/api/projects/{pid}/ad-domains"), Some(&json!({ "name": "  " }))).await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Create parent domain
    let r = req(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/ad-domains"),
        Some(&json!({
            "name": "corp.local",
            "netbios_name": "CORP",
            "dc_ip": "10.0.0.5",
            "dc_fqdn": "dc01.corp.local",
            "description": "Root domain",
            "trust_type": "parent",
            "auto_import": true
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let d1 = json_body(&r);
    let d1_id = d1["id"].as_i64().unwrap();
    assert_eq!(d1["domain"]["name"], "corp.local");
    assert_eq!(d1["domain"]["netbios_name"], "CORP");

    // Create child domain
    let r = req(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/ad-domains"),
        Some(&json!({
            "name": "sub.corp.local",
            "trust_type": "child",
            "parent_domain_id": d1_id
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let d2_id = json_body(&r)["id"].as_i64().unwrap();

    // Add a domain-scoped variable to verify GET /ad-domains returns it
    {
        let conn = srv.state.db.acquire().unwrap();
        rustabars::variables::upsert(&conn, pid, "pdcip", &json!("10.0.0.5"), "string", None, Some(d1_id)).unwrap();
    }

    // Invalid DNS server -> 400
    let r = req(&srv, "PUT", &format!("/api/projects/{pid}/dns-servers"), Some(&json!({ "text": "10.0.0.53, bad.host" }))).await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Resolve with no DNS servers set returns ok=false cleanly (no network call)
    let r = req(&srv, "POST", &format!("/api/ad-domains/{d1_id}/resolve"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let res = json_body(&r);
    assert_eq!(res["ok"], false);
    assert_eq!(res["updated"], false);
    assert!(res["summary"].as_str().unwrap().contains("no DNS servers"));

    // Valid DNS servers (deduplicated)
    let r = req(&srv, "PUT", &format!("/api/projects/{pid}/dns-servers"), Some(&json!({ "text": "10.0.0.53, 10.0.0.54 10.0.0.53" }))).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r), json!({ "servers": ["10.0.0.53", "10.0.0.54"] }));

    // List AD domains includes dns_servers and per-domain variables
    let r = req(&srv, "GET", &format!("/api/projects/{pid}/ad-domains"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let body = json_body(&r);
    assert_eq!(body["dns_servers"], json!(["10.0.0.53", "10.0.0.54"]));
    let doms = body["domains"].as_array().unwrap();
    assert_eq!(doms.len(), 2);
    assert_eq!(doms[0]["domain"]["id"], d1_id);
    assert_eq!(doms[0]["variables"].as_array().unwrap().len(), 1);
    assert_eq!(doms[0]["variables"][0]["key"], "pdcip");
    assert_eq!(doms[1]["domain"]["parent_domain_id"], d1_id);

    // Update domain
    let r = req(
        &srv,
        "PUT",
        &format!("/api/ad-domains/{d2_id}"),
        Some(&json!({ "description": "Child unit", "dc_ip": "10.0.1.5" })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(json_body(&r)["domain"]["description"], "Child unit");
    assert_eq!(json_body(&r)["domain"]["dc_ip"], "10.0.1.5");

    // Self-parent update -> 400
    let r = req(&srv, "PUT", &format!("/api/ad-domains/{d2_id}"), Some(&json!({ "parent_domain_id": d2_id }))).await;
    assert_eq!(r.status, 400, "{}", r.body);

    // Clear DNS servers
    let r = req(&srv, "PUT", &format!("/api/projects/{pid}/dns-servers"), Some(&json!({ "text": "" }))).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "servers": [] }));

    // Delete domains
    assert_eq!(req(&srv, "DELETE", &format!("/api/ad-domains/{d2_id}"), None).await.status, 200);
    assert_eq!(req(&srv, "DELETE", &format!("/api/ad-domains/{d2_id}"), None).await.status, 404);
    assert_eq!(req(&srv, "POST", &format!("/api/ad-domains/{d2_id}/resolve"), None).await.status, 404);
    assert_eq!(req(&srv, "PUT", &format!("/api/ad-domains/{d2_id}"), Some(&json!({ "name": "x" }))).await.status, 404);
}
