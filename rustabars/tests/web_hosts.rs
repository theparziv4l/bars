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
    let dir = std::env::temp_dir().join(format!("rustabars-web-hosts-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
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
    body: Vec<u8>,
}

impl HttpResp {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", self.text()))
    }
}

async fn http_raw(
    addr: SocketAddr,
    token: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    content_type: Option<&str>,
    body: &[u8],
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(ct) = content_type {
        req.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if !body.is_empty() || content_type.is_some() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body.is_empty() {
        stream.write_all(body).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http header separator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = raw[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut map = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    HttpResp { status, headers: map, body }
}

async fn http_json(srv: &TestServer, method: &str, path: &str, body: Option<Value>) -> HttpResp {
    let bytes = body.as_ref().map(|v| serde_json::to_vec(v).unwrap()).unwrap_or_default();
    let ct = body.as_ref().map(|_| "application/json");
    http_raw(srv.addr, &srv.state.token, method, path, &[], ct, &bytes).await
}

fn seed_project(srv: &TestServer, name: &str) -> i64 {
    let conn = srv.state.db.acquire().unwrap();
    conn.execute("INSERT INTO projects (name) VALUES (?1)", [name]).unwrap();
    conn.last_insert_rowid()
}

#[tokio::test]
async fn hosts_list_filters_and_numeric_ip_sort() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Alpha");
    let domain_id: i64 = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute(
            "INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')",
            [pid],
        )
        .unwrap();
        conn.last_insert_rowid()
    };

    let h1 = http_json(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/hosts"),
        Some(json!({
            "ip_address": "10.0.0.10",
            "hostname": "srv-ten",
            "os_info": "Windows Server 2022",
            "tags": ["web", "dc"],
            "extra_data": { "domain": "corp.local", "smb_signing": true }
        })),
    )
    .await;
    assert_eq!(h1.status, 200, "{}", h1.text());
    let h1_id = h1.json()["id"].as_i64().unwrap();

    let h2 = http_json(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/hosts"),
        Some(json!({
            "ip_address": "10.0.0.2",
            "hostname": "srv-two",
            "os_info": "Ubuntu 22.04",
            "tags": ["db"],
            "extra_data": { "smb_signing": false }
        })),
    )
    .await;
    assert_eq!(h2.status, 200);

    let h3 = http_json(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/hosts"),
        Some(json!({
            "ip_address": "10.0.0.100",
            "hostname": "srv-hundred",
            "os_info": "Windows Server 2022",
            "tags": ["smb"],
            "extra_data": { "domain": "corp.local" },
            "excluded": true
        })),
    )
    .await;
    assert_eq!(h3.status, 200);

    // Add port 445 on h1
    let svc = http_json(&srv, "POST", &format!("/api/hosts/{h1_id}/services"), Some(json!({ "port": 445, "name": "smb" }))).await;
    assert_eq!(svc.status, 200);

    // Numeric IP sort ascending: 10.0.0.2, 10.0.0.10, 10.0.0.100
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?sort_by=ip&sort_dir=asc"), None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.json();
    assert_eq!(body["total"], 3);
    let ips: Vec<&str> = body["hosts"].as_array().unwrap().iter().map(|h| h["ip_address"].as_str().unwrap()).collect();
    assert_eq!(ips, vec!["10.0.0.2", "10.0.0.10", "10.0.0.100"]);

    // Numeric IP sort descending
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?sort_by=ip&sort_dir=desc"), None).await;
    let body = r.json();
    let ips: Vec<&str> = body["hosts"].as_array().unwrap().iter().map(|h| h["ip_address"].as_str().unwrap()).collect();
    assert_eq!(ips, vec!["10.0.0.100", "10.0.0.10", "10.0.0.2"]);

    // Repeated ?tags=a&tags=b OR filter
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?tags=dc&tags=db&sort_by=ip&sort_dir=asc"), None).await;
    assert_eq!(r.status, 200);
    let body = r.json();
    let ips: Vec<&str> = body["hosts"].as_array().unwrap().iter().map(|h| h["ip_address"].as_str().unwrap()).collect();
    assert_eq!(ips, vec!["10.0.0.2", "10.0.0.10"]);

    // Comma-separated tags fallback
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?tags=db,smb&sort_by=ip&sort_dir=asc"), None).await;
    let body = r.json();
    let ips: Vec<&str> = body["hosts"].as_array().unwrap().iter().map(|h| h["ip_address"].as_str().unwrap()).collect();
    assert_eq!(ips, vec!["10.0.0.2", "10.0.0.100"]);

    // Filter by domain_id, port, smb_signing, excluded, os, search
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?domain_id={domain_id}&excluded=false"), None).await;
    assert_eq!(r.json()["total"], 1);
    assert_eq!(r.json()["hosts"][0]["ip_address"], "10.0.0.10");

    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?port=445"), None).await;
    assert_eq!(r.json()["total"], 1);
    assert_eq!(r.json()["hosts"][0]["ip_address"], "10.0.0.10");

    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?smb_signing=false"), None).await;
    assert_eq!(r.json()["total"], 1);
    assert_eq!(r.json()["hosts"][0]["ip_address"], "10.0.0.2");

    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?os=Ubuntu%2022.04"), None).await;
    assert_eq!(r.json()["total"], 1);

    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?search=hundred"), None).await;
    assert_eq!(r.json()["total"], 1);

    // Invalid port -> 400
    let r = http_json(&srv, "GET", &format!("/api/projects/{pid}/hosts?port=abc"), None).await;
    assert_eq!(r.status, 400);

    // host-tags and host-filter-options
    let tags = http_json(&srv, "GET", &format!("/api/projects/{pid}/host-tags"), None).await;
    assert_eq!(tags.status, 200);
    assert_eq!(tags.json(), json!({ "tags": ["db", "dc", "smb", "web"] }));

    let opts = http_json(&srv, "GET", &format!("/api/projects/{pid}/host-filter-options"), None).await;
    assert_eq!(opts.status, 200);
    assert_eq!(opts.json()["domain_values"], json!(["corp.local"]));
    assert_eq!(opts.json()["smb_signing_values"], json!(["false", "true", "unknown"]));
}

#[tokio::test]
async fn create_duplicate_ip_returns_409() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Dup");
    let mut rx = srv.state.bus.subscribe();

    let r1 = http_json(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/hosts"),
        Some(json!({ "ip_address": "192.168.1.5", "hostname": "box1" })),
    )
    .await;
    assert_eq!(r1.status, 200, "{}", r1.text());
    let id = r1.json()["id"].as_i64().unwrap();
    assert_eq!(r1.json()["host"]["display_name"], "box1");

    let ev = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await.unwrap().unwrap();
    assert!(matches!(ev, events::Event::HostCreated { project_id, host_id } if project_id == pid && host_id == id));

    let r2 = http_json(
        &srv,
        "POST",
        &format!("/api/projects/{pid}/hosts"),
        Some(json!({ "ip_address": "192.168.1.5", "hostname": "box2" })),
    )
    .await;
    assert_eq!(r2.status, 409, "{}", r2.text());
    assert!(r2.json()["error"].as_str().unwrap().contains("192.168.1.5"));
}

#[tokio::test]
async fn bulk_scope_and_delete() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Scope");
    let mut rx = srv.state.bus.subscribe();

    let h1 = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "10.1.0.1" }))).await.json()["id"].as_i64().unwrap();
    let h2 = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "10.1.0.2" }))).await.json()["id"].as_i64().unwrap();

    // Drain HostCreated events
    let _ = rx.try_recv();
    let _ = rx.try_recv();

    let r = http_json(&srv, "POST", "/api/hosts/bulk-scope", Some(json!({ "host_ids": [h1, h2], "excluded": true }))).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json(), json!({ "updated": 2 }));

    // Should emit HostUpdated per host
    let mut updated_ids = Vec::new();
    for _ in 0..2 {
        if let Ok(events::Event::HostUpdated { project_id, host_id }) = rx.try_recv() {
            assert_eq!(project_id, pid);
            updated_ids.push(host_id);
        }
    }
    updated_ids.sort();
    assert_eq!(updated_ids, vec![h1, h2]);

    // Update single host
    let u = http_json(&srv, "PUT", &format!("/api/hosts/{h1}"), Some(json!({ "notes": "important", "tags": ["vip"] }))).await;
    assert_eq!(u.status, 200, "{}", u.text());
    assert_eq!(u.json()["host"]["notes"], "important");
    assert_eq!(u.json()["host"]["tags"], json!(["vip"]));
    assert_eq!(u.json()["host"]["excluded"], true);

    // Delete h2
    let d = http_json(&srv, "DELETE", &format!("/api/hosts/{h2}"), None).await;
    assert_eq!(d.status, 200, "{}", d.text());
    assert_eq!(d.json(), json!({ "ok": true }));

    let g = http_json(&srv, "GET", &format!("/api/hosts/{h2}"), None).await;
    assert_eq!(g.status, 404, "{}", g.text());

    // Empty bulk-scope -> 400
    let bad = http_json(&srv, "POST", "/api/hosts/bulk-scope", Some(json!({ "host_ids": [], "excluded": false }))).await;
    assert_eq!(bad.status, 400);
}

#[tokio::test]
async fn add_service_and_timeline() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Svc");
    let hid = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "10.2.0.1" }))).await.json()["id"].as_i64().unwrap();

    let s = http_json(
        &srv,
        "POST",
        &format!("/api/hosts/{hid}/services"),
        Some(json!({ "port": 80, "protocol": "tcp", "name": "http", "product": "nginx", "version": "1.24", "state": "open" })),
    )
    .await;
    assert_eq!(s.status, 200, "{}", s.text());
    assert!(s.json()["id"].as_i64().unwrap() > 0);

    // Invalid port -> 400
    let bad = http_json(&srv, "POST", &format!("/api/hosts/{hid}/services"), Some(json!({ "port": 99999 }))).await;
    assert_eq!(bad.status, 400);

    // Seed two executions (one live, one soft-deleted)
    let (item_id, exec_id): (i64, i64) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'Recon')", [pid]).unwrap();
        let gid = conn.last_insert_rowid();
        conn.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'HTTP Probe', 'curl {ip}')", [gid]).unwrap();
        let iid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, exit_code) VALUES (?1, ?2, 1, 'completed', 'curl 10.2.0.1', 0)",
            rusqlite::params![iid, hid],
        )
        .unwrap();
        let eid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO executions (item_id, host_id, version, status, command, deleted_at) VALUES (?1, ?2, 2, 'failed', 'old', '2026-01-01 00:00:00')",
            rusqlite::params![iid, hid],
        )
        .unwrap();
        (iid, eid)
    };

    // GET /api/hosts/{id} returns host + non-deleted execution summaries with item_name
    let g = http_json(&srv, "GET", &format!("/api/hosts/{hid}"), None).await;
    assert_eq!(g.status, 200, "{}", g.text());
    let body = g.json();
    assert_eq!(body["host"]["service_count"], 1);
    assert_eq!(body["host"]["services"][0]["port"], 80);
    let execs = body["executions"].as_array().unwrap();
    assert_eq!(execs.len(), 1);
    assert_eq!(execs[0]["id"], exec_id);
    assert_eq!(execs[0]["item_id"], item_id);
    assert_eq!(execs[0]["item_name"], "HTTP Probe");
    assert_eq!(execs[0]["exit_code"], 0);
    assert_eq!(execs[0]["command"], "curl 10.2.0.1");

    // Timeline
    let tl = http_json(&srv, "GET", &format!("/api/hosts/{hid}/timeline?limit=50"), None).await;
    assert_eq!(tl.status, 200, "{}", tl.text());
    assert!(tl.json().as_array().unwrap().iter().any(|e| e["id"] == exec_id));

    // Script scan launches execution with nmap command
    let scan = http_json(
        &srv,
        "POST",
        &format!("/api/hosts/{hid}/script-scan"),
        Some(json!({ "service_names": ["http"], "timing": 3 })),
    )
    .await;
    assert_eq!(scan.status, 200, "{}", scan.text());
    let cmd = scan.json()["command"].as_str().unwrap().to_string();
    assert!(cmd.contains("nmap -sV") && cmd.contains("-p 80") && cmd.contains("-T3"), "{cmd}");
    let scan_eid = scan.json()["execution_id"].as_i64().unwrap();
    assert!(scan_eid > 0);
    // Cancel the spawned nmap so cleanup is clean
    let _ = srv.state.engine.cancel(scan_eid);
}

#[tokio::test]
async fn files_tree_shares_details_and_text() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Files");
    let hid = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "10.3.0.1", "hostname": "fs01" }))).await.json()["id"].as_i64().unwrap();

    // Write a real local downloaded file under <projects>/Files/files/10.3.0.1/SYSVOL/notes.txt
    let local_dir = srv.state.paths.projects.join("Files").join("files").join("10.3.0.1").join("SYSVOL");
    std::fs::create_dir_all(&local_dir).unwrap();
    let local_file = local_dir.join("notes.txt");
    std::fs::write(&local_file, "hello smb world\nline 2\n").unwrap();

    let (file_id, unfetched_id): (i64, i64) = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name, file_type, is_readable, is_writable, permissions) \
             VALUES (?1, 'SYSVOL', '', 'SYSVOL', 'share', 1, 0, '{\"access_level\":\"READ\",\"share_type\":\"smb\"}')",
            [hid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name, file_type, size, local_path) \
             VALUES (?1, 'SYSVOL', '', 'notes.txt', 'file', 23, ?2)",
            rusqlite::params![hid, local_file.to_string_lossy()],
        )
        .unwrap();
        let fid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name, file_type, size) \
             VALUES (?1, 'SYSVOL', 'scripts', 'deploy.ps1', 'file', 100)",
            [hid],
        )
        .unwrap();
        let uid = conn.last_insert_rowid();
        (fid, uid)
    };

    // Shares
    let sh = http_json(&srv, "GET", &format!("/api/hosts/{hid}/files/shares"), None).await;
    assert_eq!(sh.status, 200, "{}", sh.text());
    assert_eq!(sh.json()["shares"][0]["name"], "SYSVOL");
    assert_eq!(sh.json()["shares"][0]["file_count"], 2);

    // Tree
    let tr = http_json(&srv, "GET", &format!("/api/hosts/{hid}/files/tree"), None).await;
    assert_eq!(tr.status, 200, "{}", tr.text());
    assert_eq!(tr.json()["SYSVOL"]["children"]["notes.txt"]["id"], file_id);
    assert_eq!(tr.json()["SYSVOL"]["children"]["scripts"]["children"]["deploy.ps1"]["id"], unfetched_id);

    // Details
    let det = http_json(&srv, "GET", &format!("/api/files/{file_id}"), None).await;
    assert_eq!(det.status, 200, "{}", det.text());
    assert_eq!(det.json()["name"], "notes.txt");
    assert_eq!(det.json()["full_path"], "/SYSVOL/notes.txt");

    // Text view
    let tx = http_json(&srv, "GET", &format!("/api/files/{file_id}/text"), None).await;
    assert_eq!(tx.status, 200, "{}", tx.text());
    assert_eq!(tx.json(), json!({ "text": "hello smb world\nline 2\n", "truncated": false }));

    // Download attachment
    let dl = http_json(&srv, "GET", &format!("/api/files/{file_id}/download"), None).await;
    assert_eq!(dl.status, 200);
    assert!(dl.headers["content-disposition"].contains("notes.txt"));
    assert_eq!(dl.body, b"hello smb world\nline 2\n");

    // Unfetched download -> 404
    let miss = http_json(&srv, "GET", &format!("/api/files/{unfetched_id}/download"), None).await;
    assert_eq!(miss.status, 404, "{}", miss.text());

    // SMB credentials fallback (none configured)
    let cr = http_json(&srv, "GET", &format!("/api/hosts/{hid}/smb-credentials"), None).await;
    assert_eq!(cr.status, 200, "{}", cr.text());
    assert_eq!(cr.json()["source"], "none");
}

#[tokio::test]
async fn smb_upload_and_fetch_routes() {
    let srv = start_server().await;
    let pid = seed_project(&srv, "Smb");
    let hid = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "127.0.0.1" }))).await.json()["id"].as_i64().unwrap();

    // Missing required X-Smb-Share -> 400
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload"),
        &[("X-Smb-Remote-Dir", ""), ("X-Smb-Filename", "a.txt")],
        Some("application/octet-stream"),
        b"payload",
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());

    // Path separator in X-Smb-Filename -> 400
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload"),
        &[
            ("X-Smb-Share", "SHARE"),
            ("X-Smb-Remote-Dir", ""),
            ("X-Smb-Filename", "sub%2Fevil.txt"),
            ("X-Smb-User", "u"),
            ("X-Smb-Password", "p"),
        ],
        Some("application/octet-stream"),
        b"payload",
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());

    // Traversal `..` in X-Smb-Filename -> 400
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload"),
        &[
            ("X-Smb-Share", "SHARE"),
            ("X-Smb-Remote-Dir", ""),
            ("X-Smb-Filename", ".."),
            ("X-Smb-User", "u"),
            ("X-Smb-Password", "p"),
        ],
        Some("application/octet-stream"),
        b"payload",
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());

    // Blank X-Smb-Filename -> 400
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload"),
        &[("X-Smb-Share", "SHARE"), ("X-Smb-Remote-Dir", ""), ("X-Smb-Filename", "   ")],
        Some("application/octet-stream"),
        b"payload",
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());

    // Credentials ONLY in query string must NOT be accepted (no creds configured -> error)
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload?username=admin&password=secret"),
        &[("X-Smb-Share", "SHARE"), ("X-Smb-Remote-Dir", ""), ("X-Smb-Filename", "test.txt")],
        Some("application/octet-stream"),
        b"payload",
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.json()["error"].as_str().unwrap().contains("No SMB credentials"), "{}", r.text());

    // Fetch missing share/remote_path -> 400
    let r = http_json(&srv, "POST", &format!("/api/hosts/{hid}/files/fetch"), Some(json!({ "share": "", "remote_path": "a.txt" }))).await;
    assert_eq!(r.status, 400, "{}", r.text());

    // Fetch with mismatched or missing file_id -> 404
    let hid2 = http_json(&srv, "POST", &format!("/api/projects/{pid}/hosts"), Some(json!({ "ip_address": "127.0.0.2" }))).await.json()["id"].as_i64().unwrap();
    let other_file_id: i64 = {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute(
            "INSERT INTO discovered_files (host_id, share_name, path, name, file_type) VALUES (?1, 'SYSVOL', '', 'secret.txt', 'file')",
            [hid2],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let r = http_json(
        &srv,
        "POST",
        &format!("/api/hosts/{hid}/files/fetch"),
        Some(json!({ "file_id": other_file_id, "share": "SYSVOL", "remote_path": "secret.txt", "username": "u", "password": "p" })),
    )
    .await;
    assert_eq!(r.status, 404, "mismatched file_id should return 404: {}", r.text());

    let r = http_json(
        &srv,
        "POST",
        &format!("/api/hosts/{hid}/files/fetch"),
        Some(json!({ "file_id": 999999, "share": "SYSVOL", "remote_path": "missing.txt", "username": "u", "password": "p" })),
    )
    .await;
    assert_eq!(r.status, 404, "missing file_id should return 404: {}", r.text());

    // Fetch with creds only in query string must NOT be accepted
    let r = http_json(
        &srv,
        "POST",
        &format!("/api/hosts/{hid}/files/fetch?username=admin&password=secret"),
        Some(json!({ "share": "SYSVOL", "remote_path": "a.txt" })),
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.json()["error"].as_str().unwrap().contains("No SMB credentials"), "{}", r.text());

    // Ensure no leftover upload temp dirs remain after upload (with percent-decoded UTF-8 headers & body)
    let tmp_before = std::fs::read_dir(srv.state.paths.tmp_dir()).map(|d| d.count()).unwrap_or(0);
    let r = http_raw(
        srv.addr,
        &srv.state.token,
        "POST",
        &format!("/api/hosts/{hid}/files/upload"),
        &[
            ("X-Smb-Share", "DOCS"),
            ("X-Smb-Remote-Dir", "sub%20dir"),
            ("X-Smb-Filename", "hello%20world.txt"),
            ("X-Smb-User", "alice"),
            ("X-Smb-Password", "p%40ss"),
            ("X-Smb-Domain", "CORP"),
        ],
        Some("application/octet-stream"),
        b"upload-content",
    )
    .await;
    let tmp_after = std::fs::read_dir(srv.state.paths.tmp_dir()).map(|d| d.count()).unwrap_or(0);
    assert_eq!(tmp_before, tmp_after, "upload temp file/dir was leaked");
    // Whether real smbclient exists or not, header parsing succeeded (not 400).
    assert_ne!(r.status, 400, "valid upload headers should not return 400: {}", r.text());
}
