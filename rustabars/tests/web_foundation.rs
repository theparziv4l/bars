use rustabars::db::{self, Paths};
use rustabars::events::{self, Event};
use rustabars::exec::run::{AlreadyActive, Engine, NotFound};
use rustabars::hosts::DuplicateIp;
use rustabars::model::ExecStatus;
use rustabars::web::state::{LIVE_CAP, LIVE_MARKER, LIVE_SLACK, push_live};
use rustabars::web::{self, ApiError, AppState, LiveBuffers, attachment};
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
    let dir = std::env::temp_dir().join(format!("rustabars-web-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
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
    raw_headers: Vec<(String, String)>,
    body: String,
}

async fn http_req(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&str>) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body_bytes = body.unwrap_or("").as_bytes();
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        req.push_str(&format!("Host: {addr}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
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
    let status_line = lines.next().unwrap();
    let status: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut map = HashMap::new();
    let mut raw_headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            raw_headers.push((key.clone(), val.clone()));
            map.insert(key, val);
        }
    }
    HttpResp { status, headers: map, raw_headers, body }
}

struct WsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl WsClient {
    async fn connect(addr: SocketAddr, extra_headers: &[(&str, &str)]) -> Result<Self, u16> {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let mut req = "GET /ws HTTP/1.1\r\n".to_string();
        let has_host = extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
        if !has_host {
            req.push_str(&format!("Host: {addr}\r\n"));
        }
        req.push_str("Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n");
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();

        let mut buf = Vec::new();
        let split = loop {
            let mut tmp = [0u8; 4096];
            let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp)).await.unwrap().unwrap();
            assert!(n > 0, "unexpected EOF waiting for WS handshake");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..split]);
        let status: u16 = head.split("\r\n").next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
        if status != 101 {
            return Err(status);
        }
        buf.drain(..split + 4);
        Ok(Self { stream, buf })
    }

    async fn ensure(&mut self, n: usize) {
        while self.buf.len() < n {
            let mut tmp = [0u8; 4096];
            let got = tokio::time::timeout(Duration::from_secs(3), self.stream.read(&mut tmp)).await.unwrap().unwrap();
            assert!(got > 0, "unexpected EOF reading WS frame");
            self.buf.extend_from_slice(&tmp[..got]);
        }
    }

    async fn recv_json(&mut self) -> Value {
        loop {
            self.ensure(2).await;
            let opcode = self.buf[0] & 0x0f;
            let masked = (self.buf[1] & 0x80) != 0;
            let mut len = (self.buf[1] & 0x7f) as usize;
            let mut hdr = 2usize;
            if len == 126 {
                self.ensure(4).await;
                len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                hdr = 4;
            } else if len == 127 {
                self.ensure(10).await;
                len = u64::from_be_bytes(self.buf[2..10].try_into().unwrap()) as usize;
                hdr = 10;
            }
            if masked {
                hdr += 4;
            }
            self.ensure(hdr + len).await;
            let mut payload = self.buf[hdr..hdr + len].to_vec();
            if masked {
                let mask = &self.buf[hdr - 4..hdr];
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            self.buf.drain(..hdr + len);
            if opcode == 1 {
                return serde_json::from_slice(&payload).unwrap();
            }
        }
    }
}

fn json_body(resp: &HttpResp) -> Value {
    serde_json::from_str(&resp.body).unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", resp.body))
}

#[tokio::test]
async fn auth_guards_api_ws_and_origin() {
    let srv = start_server().await;

    // Unauthenticated status & protected endpoints
    let r = http_req(srv.addr, "GET", "/api/auth/status", &[], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "authenticated": false }));

    let r = http_req(srv.addr, "GET", "/api/running", &[], None).await;
    assert_eq!(r.status, 401);
    assert!(json_body(&r).get("error").is_some());

    let r = http_req(srv.addr, "GET", "/api/unknown", &[], None).await;
    assert_eq!(r.status, 401);

    // Mismatched Origin on login -> 403
    let r = http_req(
        srv.addr,
        "POST",
        "/api/auth/login",
        &[("Origin", "http://evil.example")],
        Some(&json!({ "token": srv.state.token }).to_string()),
    )
    .await;
    assert_eq!(r.status, 403);

    // Invalid token login -> 401 with delay
    let t0 = Instant::now();
    let r = http_req(srv.addr, "POST", "/api/auth/login", &[], Some(&json!({ "token": "wrong" }).to_string())).await;
    assert_eq!(r.status, 401);
    assert!(t0.elapsed() >= Duration::from_millis(180), "expected ~200ms login delay, got {:?}", t0.elapsed());

    // Valid token login sets HttpOnly; SameSite=Strict cookie
    let origin = format!("http://{}", srv.addr);
    let r = http_req(
        srv.addr,
        "POST",
        "/api/auth/login",
        &[("Origin", &origin)],
        Some(&json!({ "token": srv.state.token }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "ok": true }));
    let set_cookie = r.headers.get("set-cookie").expect("set-cookie header");
    assert!(set_cookie.contains("rustabars_session="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
    assert!(set_cookie.contains("Path=/"), "{set_cookie}");
    let cookie_pair = set_cookie.split(';').next().unwrap();

    // Cookie authenticates /api/running and /api/auth/status
    let r = http_req(srv.addr, "GET", "/api/running", &[("Cookie", cookie_pair)], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "execution_ids": [] }));

    let r = http_req(srv.addr, "GET", "/api/auth/status", &[("Cookie", cookie_pair)], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "authenticated": true }));

    // Bearer token authenticates /api/running
    let auth_hdr = format!("Bearer {}", srv.state.token);
    let r = http_req(srv.addr, "GET", "/api/running", &[("Authorization", &auth_hdr)], None).await;
    assert_eq!(r.status, 200);

    // Mutating request with mismatched Origin -> 403
    let r = http_req(
        srv.addr,
        "PUT",
        "/api/ui/look",
        &[("Cookie", cookie_pair), ("Origin", "http://attacker.invalid")],
        Some(&json!({ "theme": "dark", "zoom": 1.0 }).to_string()),
    )
    .await;
    assert_eq!(r.status, 403);

    // Logout with mismatched Origin -> 403; valid logout clears cookie
    let r = http_req(srv.addr, "POST", "/api/auth/logout", &[("Cookie", cookie_pair), ("Origin", "http://evil.local")], None).await;
    assert_eq!(r.status, 403);

    let r = http_req(srv.addr, "POST", "/api/auth/logout", &[("Cookie", cookie_pair), ("Origin", &origin)], None).await;
    assert_eq!(r.status, 200);
    let cleared = r.headers.get("set-cookie").expect("cleared cookie");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");

    // WebSocket auth & origin guards
    assert_eq!(WsClient::connect(srv.addr, &[]).await.err(), Some(401));
    assert_eq!(WsClient::connect(srv.addr, &[("Authorization", &auth_hdr), ("Origin", "http://evil.example")]).await.err(), Some(403));
    assert!(WsClient::connect(srv.addr, &[("Cookie", cookie_pair), ("Origin", &origin)]).await.is_ok());
}

#[tokio::test]
async fn look_endpoint_roundtrip() {
    let srv = start_server().await;
    let auth_hdr = format!("Bearer {}", srv.state.token);

    let r = http_req(srv.addr, "GET", "/api/ui/look", &[("Authorization", &auth_hdr)], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "theme": "system", "zoom": 1.0 }));

    let r = http_req(
        srv.addr,
        "PUT",
        "/api/ui/look",
        &[("Authorization", &auth_hdr)],
        Some(&json!({ "theme": "light", "zoom": 1.25 }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    let saved = std::fs::read_to_string(srv.state.paths.data.join("ui.txt")).unwrap();
    assert_eq!(saved, "light 1.25");

    let r = http_req(srv.addr, "GET", "/api/ui/look", &[("Authorization", &auth_hdr)], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(json_body(&r), json!({ "theme": "light", "zoom": 1.25 }));

    // Clamping high zoom
    let r = http_req(
        srv.addr,
        "PUT",
        "/api/ui/look",
        &[("Authorization", &auth_hdr)],
        Some(&json!({ "theme": "dark", "zoom": 9.0 }).to_string()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(std::fs::read_to_string(srv.state.paths.data.join("ui.txt")).unwrap(), "dark 3.00");

    // Invalid theme -> 400
    let r = http_req(
        srv.addr,
        "PUT",
        "/api/ui/look",
        &[("Authorization", &auth_hdr)],
        Some(&json!({ "theme": "neon", "zoom": 1.0 }).to_string()),
    )
    .await;
    assert_eq!(r.status, 400);
}

#[tokio::test]
async fn ws_batches_output_and_caps_live_buffer() {
    let srv = start_server().await;
    let auth_hdr = format!("Bearer {}", srv.state.token);
    let mut ws = WsClient::connect(srv.addr, &[("Authorization", &auth_hdr)]).await.expect("WS connect");

    let hello = ws.recv_json().await;
    assert_eq!(hello, json!({ "type": "hello", "running_ids": [] }));

    // Burst output lines for coalescing
    let _ = srv.state.bus.send(Event::Output { execution_id: 7, stderr: false, line: "line1".into() });
    let _ = srv.state.bus.send(Event::Output { execution_id: 7, stderr: false, line: "line2\n".into() });
    let _ = srv.state.bus.send(Event::Output { execution_id: 7, stderr: false, line: "line3".into() });
    let _ = srv.state.bus.send(Event::Output { execution_id: 7, stderr: true, line: "err1".into() });
    let _ = srv.state.bus.send(Event::Output { execution_id: 8, stderr: false, line: "other".into() });

    let batch = ws.recv_json().await;
    assert_eq!(batch["type"], "output_batch");
    assert_eq!(
        batch["items"],
        json!([
            { "execution_id": 7, "stderr": false, "text": "line1\nline2\nline3\n" },
            { "execution_id": 7, "stderr": true, "text": "err1\n" },
            { "execution_id": 8, "stderr": false, "text": "other\n" }
        ])
    );

    // Wait briefly for live collector to observe output, then verify terminal event drops buffer
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(srv.state.live.get(7).as_deref(), Some("line1\nline2\nline3\nerr1\n"));

    let _ = srv.state.bus.send(Event::ExecutionStatus {
        execution_id: 7,
        item_id: 1,
        project_id: Some(1),
        status: ExecStatus::Completed,
    });
    let ev = ws.recv_json().await;
    assert_eq!(
        ev,
        json!({
            "type": "execution_status",
            "execution_id": 7,
            "item_id": 1,
            "project_id": 1,
            "status": "completed"
        })
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(srv.state.live.get(7).is_none(), "live buffer should drop on terminal status");

    // LiveBuffers 2 MiB cap + marker + single marker on repeated overflow
    let live = LiveBuffers::new();
    let line = format!("{}\n", "x".repeat(99));
    let count = (LIVE_CAP + LIVE_SLACK) / 100 + 50;
    for _ in 0..count {
        live.push(42, &line);
    }
    let buf = live.get(42).unwrap();
    assert!(buf.starts_with(LIVE_MARKER));
    assert!(buf.len() <= LIVE_CAP + LIVE_SLACK + LIVE_MARKER.len(), "buf len {}", buf.len());
    assert!(buf.ends_with(&line));
    for _ in 0..count {
        live.push(42, &line);
    }
    assert_eq!(live.get(42).unwrap().matches(LIVE_MARKER).count(), 1);

    // prune_finished removes completed and vanished execution rows
    {
        let conn = srv.state.db.acquire().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        conn.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'true')", []).unwrap();
        conn.execute("INSERT INTO executions (item_id, status, command) VALUES (1, 'completed', 'a'), (1, 'running', 'b')", []).unwrap();
        live.push(1, "done");
        live.push(2, "active");
        live.push(999, "gone");
        live.prune_finished(&conn);
    }
    assert!(live.get(1).is_none());
    assert!(live.get(999).is_none());
    assert_eq!(live.get(2).as_deref(), Some("active\n"));
}

#[tokio::test]
async fn unknown_api_route_returns_json_404_and_spa_fallback_html() {
    let srv = start_server().await;
    let auth_hdr = format!("Bearer {}", srv.state.token);

    let r = http_req(srv.addr, "GET", "/api/does-not-exist", &[("Authorization", &auth_hdr)], None).await;
    assert_eq!(r.status, 404);
    assert!(json_body(&r).get("error").is_some());

    let r = http_req(srv.addr, "GET", "/project/123", &[], None).await;
    assert_eq!(r.status, 200);
    assert!(r.headers.get("content-type").is_some_and(|v| v.contains("text/html")));
    assert_eq!(r.headers.get("cache-control").map(String::as_str), Some("no-cache"));
    assert!(r.body.to_ascii_lowercase().contains("<!doctype html>"), "{}", r.body);

    // Ensure raw_headers isn't dead and ApiError / attachment helpers work as expected
    assert!(!r.raw_headers.is_empty());
    assert_eq!(ApiError::internal(anyhow::Error::new(NotFound(5))).status, axum::http::StatusCode::NOT_FOUND);
    assert_eq!(ApiError::internal(anyhow::Error::new(AlreadyActive(5))).status, axum::http::StatusCode::CONFLICT);
    assert_eq!(ApiError::internal(anyhow::Error::new(DuplicateIp("10.0.0.1".into()))).status, axum::http::StatusCode::CONFLICT);

    let dl = attachment("bad\"name\r\n/file.txt", "text/plain", b"hi".to_vec());
    let disp = dl.headers().get("content-disposition").unwrap().to_str().unwrap();
    assert_eq!(disp, "attachment; filename=\"bad_name___file.txt\"");
}

#[test]
fn push_live_preserves_tail_of_single_huge_line() {
    let mut buf = String::new();
    let tail = "TAIL_MARKER_END";
    let huge = format!("{}{tail}", "a".repeat(LIVE_CAP + LIVE_SLACK + 1024));
    push_live(&mut buf, &huge);

    assert!(buf.starts_with(LIVE_MARKER));
    assert!(buf.ends_with(&format!("{tail}\n")));
    assert_eq!(buf.len(), LIVE_MARKER.len() + LIVE_CAP, "expected marker + trailing LIVE_CAP slice");
}
