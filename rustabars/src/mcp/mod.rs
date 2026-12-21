//! Read-only MCP server for report writing (Model Context Protocol, Streamable HTTP transport,
//! JSON responses only, stateless). It lets an agent read projects, hosts, run outputs, search
//! and render terminal screenshots as evidence. It never runs commands and opens the database
//! read-only, so it cannot change anything but the `evidence/` folder it saves screenshots to.
//!
//! Bound to 127.0.0.1 only. Every request needs `Authorization: Bearer <token>`; Host and Origin
//! headers are checked against localhost (DNS rebinding).

pub mod shot;
pub mod tools;

use crate::db::Paths;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 18765;
pub const SERVER_NAME: &str = "rustabars";
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_BODY: usize = 1024 * 1024;

// ---------------------------------------------------------------- settings

/// MCP settings, kept in `<data>/mcp.txt` as `on|off <port> <token>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
}

pub fn config_file(data: &Path) -> std::path::PathBuf {
    data.join("mcp.txt")
}

pub fn parse_config(s: &str) -> Option<Config> {
    let mut it = s.split_whitespace();
    let enabled = match it.next()? {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    let port = it.next()?.parse().ok().filter(|p| *p > 0)?;
    let token = it.next().filter(|t| t.len() >= 16)?.to_string();
    Some(Config { enabled, port, token })
}

/// Saved settings, or the defaults (off, [`DEFAULT_PORT`], a fresh token).
pub fn load_config(data: &Path) -> Config {
    std::fs::read_to_string(config_file(data))
        .ok()
        .as_deref()
        .and_then(parse_config)
        .unwrap_or_else(|| Config { enabled: false, port: DEFAULT_PORT, token: new_token() })
}

/// Writes the settings readable only by the user (the token guards loot).
pub fn save_config(data: &Path, cfg: &Config) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let line = format!("{} {} {}", if cfg.enabled { "on" } else { "off" }, cfg.port, cfg.token);
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(config_file(data))?;
    f.write_all(line.as_bytes())?;
    Ok(())
}

/// 32 hex characters from /dev/urandom.
pub fn new_token() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // No urandom: time and pid are weak but still unique per start.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        b = (t ^ ((std::process::id() as u128) << 64)).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// The `claude mcp add` line shown in Settings, ready to paste in a terminal.
pub fn claude_command(cfg: &Config) -> String {
    format!(
        "claude mcp add --transport http {SERVER_NAME} {} --header \"Authorization: Bearer {}\"",
        url(cfg.port),
        cfg.token
    )
}

// ---------------------------------------------------------------- server

/// A running server; dropping it stops it.
pub struct Server {
    pub port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// Binds 127.0.0.1:`port` and serves requests one at a time on its own thread with its own
    /// read-only connection to `paths.db_file()`.
    pub fn start(paths: &Paths, port: u16, token: &str) -> Result<Server> {
        let conn = open_read_only(&paths.db_file())?;
        let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("bind 127.0.0.1:{port}"))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = Ctx { conn, paths: paths.clone(), port, token: token.to_string() };
        let flag = stop.clone();
        let thread = std::thread::Builder::new().name("mcp".into()).spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(s) = stream {
                    let _ = serve(s, &ctx);
                }
            }
        })?;
        Ok(Server { port, stop, thread: Some(thread) })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the blocking accept.
        let _ = TcpStream::connect_timeout(&(std::net::Ipv4Addr::LOCALHOST, self.port).into(), Duration::from_secs(1));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn open_read_only(db: &Path) -> Result<Connection> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("open {} read-only", db.display()))?;
    c.busy_timeout(Duration::from_secs(5))?;
    Ok(c)
}

pub struct Ctx {
    pub conn: Connection,
    pub paths: Paths,
    pub port: u16,
    pub token: String,
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, body: &[u8], extra: &str) -> std::io::Result<()> {
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len())?;
    s.write_all(body)?;
    s.flush()
}

fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn local_origin(o: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "https://127.0.0.1", "https://localhost"]
        .iter()
        .any(|p| o.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(':')))
}

fn serve(mut s: TcpStream, cx: &Ctx) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let (mut len, mut host, mut origin, mut auth) = (0usize, String::new(), None, String::new());
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let v = v.trim().to_string();
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => len = v.parse().unwrap_or(usize::MAX),
                "host" => host = v,
                "origin" => origin = Some(v),
                "authorization" => auth = v,
                _ => {}
            }
        }
    }
    let json_err = |msg: &str| json!({"error": msg}).to_string().into_bytes();
    if target.split('?').next() != Some("/mcp") {
        return respond(&mut s, "404 Not Found", "application/json", &json_err("not found, use /mcp"), "");
    }
    let host_ok = [format!("127.0.0.1:{}", cx.port), format!("localhost:{}", cx.port)].contains(&host);
    if !host_ok || origin.as_deref().is_some_and(|o| !local_origin(o)) {
        return respond(&mut s, "403 Forbidden", "application/json", &json_err("non-local Host or Origin"), "");
    }
    let given = auth.strip_prefix("Bearer ").unwrap_or("");
    if !eq_ct(given, &cx.token) {
        return respond(&mut s, "401 Unauthorized", "application/json", &json_err("bad or missing bearer token"), "WWW-Authenticate: Bearer\r\n");
    }
    if method != "POST" {
        return respond(&mut s, "405 Method Not Allowed", "application/json", &json_err("POST only"), "Allow: POST\r\n");
    }
    if len > MAX_BODY {
        return respond(&mut s, "413 Payload Too Large", "application/json", &json_err("body too large"), "");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    let reply = match serde_json::from_slice::<Value>(&body) {
        Err(e) => Some(rpc_error(Value::Null, -32700, &format!("parse error: {e}"))),
        Ok(Value::Array(batch)) => {
            let out: Vec<Value> = batch.iter().filter_map(|m| handle(cx, m)).collect();
            (!out.is_empty()).then_some(Value::Array(out))
        }
        Ok(msg) => handle(cx, &msg),
    };
    match reply {
        Some(v) => respond(&mut s, "200 OK", "application/json", v.to_string().as_bytes(), ""),
        None => respond(&mut s, "202 Accepted", "application/json", b"", ""),
    }
}

// ---------------------------------------------------------------- JSON-RPC

fn rpc_error(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

/// One JSON-RPC message; None for notifications and responses (nothing to send back).
pub fn handle(cx: &Ctx, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return None; // a response from the client
    };
    let params = msg.get("params").cloned().unwrap_or(json!({}));
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let v = if PROTOCOL_VERSIONS.contains(&asked) { asked } else { PROTOCOL_VERSIONS[0] };
            json!({
                "protocolVersion": v,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": SERVER_NAME, "title": "Rustabars reporting (read-only)", "version": env!("CARGO_PKG_VERSION")},
                "instructions": tools::INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools::list()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            tools::call(cx, name, &args)
        }
        "resources/list" => json!({"resources": []}),
        "prompts/list" => json!({"prompts": []}),
        _ => return Some(rpc_error(id, -32601, &format!("method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_rejects_junk() {
        let c = Config { enabled: true, port: 9000, token: "a".repeat(32) };
        let line = format!("on 9000 {}", c.token);
        assert_eq!(parse_config(&line), Some(c));
        assert_eq!(parse_config("on 0 aaaaaaaaaaaaaaaaaaaa"), None);
        assert_eq!(parse_config("maybe 9000 aaaaaaaaaaaaaaaaaaaa"), None);
        assert_eq!(parse_config("on 9000 short"), None);
        assert_eq!(new_token().len(), 32);
    }

    #[test]
    fn origin_check() {
        assert!(local_origin("http://localhost:5173"));
        assert!(local_origin("http://127.0.0.1"));
        assert!(!local_origin("http://localhost.evil.com"));
        assert!(!local_origin("https://example.com"));
    }

    #[test]
    fn command_has_url_and_token() {
        let c = Config { enabled: true, port: 1234, token: "t".repeat(32) };
        let cmd = claude_command(&c);
        assert!(cmd.contains("http://127.0.0.1:1234/mcp"));
        assert!(cmd.contains(&format!("Bearer {}", c.token)));
    }
}
