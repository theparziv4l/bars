//! Read-only MCP server for report writing (Model Context Protocol, Streamable HTTP transport,
//! JSON responses only, stateless). It lets an agent read projects, hosts, run outputs, search
//! and render terminal screenshots as evidence. It never runs commands and opens the database
//! read-only, so it cannot change anything but the `evidence/` folder it saves screenshots to.
//!
//! Bound to 127.0.0.1, or to every interface when LAN access is on. Every MCP request needs
//! `Authorization: Bearer <token>`. Local only: Host and Origin must be localhost (DNS rebinding).
//! Files (screenshots, project files) are fetched with `GET /files/<key>/<name>`, where the key
//! is a random, expiring link handed out by a tool call.

pub mod shot;
pub mod tools;

use crate::db::Paths;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 18765;
pub const SERVER_NAME: &str = "rustabars";
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_BODY: usize = 1024 * 1024;
/// How long a download link stays valid.
pub const LINK_TTL: Duration = Duration::from_secs(3600);

// ---------------------------------------------------------------- settings

/// MCP settings, kept in `<data>/mcp.txt` as `on|off <port> <token> [lan|local]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
    /// Listen on every interface so other machines can connect.
    pub lan: bool,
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
    let lan = it.next() == Some("lan");
    Some(Config { enabled, port, token, lan })
}

/// Saved settings, or the defaults (off, [`DEFAULT_PORT`], a fresh token).
pub fn load_config(data: &Path) -> Config {
    std::fs::read_to_string(config_file(data))
        .ok()
        .as_deref()
        .and_then(parse_config)
        .unwrap_or_else(|| Config { enabled: false, port: DEFAULT_PORT, token: new_token(), lan: false })
}

/// Writes the settings readable only by the user (the token guards loot).
pub fn save_config(data: &Path, cfg: &Config) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let on = if cfg.enabled { "on" } else { "off" };
    let line = format!("{on} {} {} {}", cfg.port, cfg.token, if cfg.lan { "lan" } else { "local" });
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

pub fn url(host: &str, port: u16) -> String {
    format!("http://{host}:{port}/mcp")
}

/// The address other machines reach this one on: the source address of the default route
/// (a UDP connect sends no packet).
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:80").ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

/// The host clients should use: the LAN address when LAN access is on, else 127.0.0.1.
pub fn client_host(cfg: &Config) -> String {
    match cfg.lan.then(lan_ip).flatten() {
        Some(ip) => ip.to_string(),
        None => "127.0.0.1".into(),
    }
}

/// The `claude mcp add` line shown in Settings, ready to paste in a terminal.
pub fn claude_command(cfg: &Config, host: &str) -> String {
    format!(
        "claude mcp add --transport http {SERVER_NAME} {} --header \"Authorization: Bearer {}\"",
        url(host, cfg.port),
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
    /// Binds `port` on 127.0.0.1 (or on every interface when `lan`) and serves requests one at
    /// a time on its own thread with its own read-only connection to `paths.db_file()`.
    pub fn start(paths: &Paths, port: u16, token: &str, lan: bool) -> Result<Server> {
        let conn = open_read_only(&paths.db_file())?;
        let addr = if lan { "0.0.0.0" } else { "127.0.0.1" };
        let listener = TcpListener::bind((addr, port)).with_context(|| format!("bind {addr}:{port}"))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = Ctx {
            conn,
            paths: paths.clone(),
            port,
            token: token.to_string(),
            lan,
            host: Default::default(),
            links: Default::default(),
        };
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
    pub lan: bool,
    /// Host header of the request being served: download links point back the same way.
    pub host: RefCell<String>,
    /// Download key -> file and when the link expires.
    pub links: RefCell<HashMap<String, (PathBuf, Instant)>>,
}

impl Ctx {
    /// A download URL for `path` (a file the caller already checked), valid for [`LINK_TTL`].
    pub fn file_link(&self, path: &Path) -> String {
        let now = Instant::now();
        let mut links = self.links.borrow_mut();
        links.retain(|_, (_, until)| *until > now);
        let key = new_token();
        links.insert(key.clone(), (path.to_path_buf(), now + LINK_TTL));
        let name: String = path
            .file_name()
            .map(|n| n.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect())
            .unwrap_or_else(|| "file".into());
        let host = self.host.borrow();
        let host = if host.is_empty() { format!("127.0.0.1:{}", self.port) } else { host.clone() };
        format!("http://{host}/files/{key}/{name}")
    }

    fn linked_file(&self, key: &str) -> Option<PathBuf> {
        let links = self.links.borrow();
        links.get(key).filter(|(_, until)| *until > Instant::now()).map(|(p, _)| p.clone())
    }
}

fn mime_of(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("txt" | "log" | "nmap" | "gnmap" | "csv" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, body: &[u8], extra: &str) -> std::io::Result<()> {
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len())?;
    s.write_all(body)?;
    s.flush()
}

fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn local_host(host: &str, port: u16) -> bool {
    [format!("127.0.0.1:{port}"), format!("localhost:{port}")].iter().any(|h| h == host)
}

/// `scheme://host[:port]` -> `host[:port]`.
fn origin_host(o: &str) -> &str {
    o.split_once("://").map_or(o, |x| x.1).trim_end_matches('/')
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
    // Local only: Host must be localhost (blocks DNS rebinding). With LAN access any Host is
    // fine, and a browser Origin must be local or the same host.
    let host_ok = cx.lan || local_host(&host, cx.port);
    let origin_ok = origin.as_deref().is_none_or(|o| local_origin(o) || (cx.lan && origin_host(o) == host));
    if !host_ok || !origin_ok {
        return respond(&mut s, "403 Forbidden", "application/json", &json_err("Host or Origin not allowed"), "");
    }
    let path = target.split('?').next().unwrap_or("");
    if let Some(rest) = path.strip_prefix("/files/") {
        let key = rest.split('/').next().unwrap_or("");
        if method != "GET" {
            return respond(&mut s, "405 Method Not Allowed", "application/json", &json_err("GET only"), "Allow: GET\r\n");
        }
        return match cx.linked_file(key).map(|p| (std::fs::read(&p), p)) {
            Some((Ok(bytes), p)) => {
                let name = p.file_name().map(|n| n.to_string_lossy().replace('"', "_")).unwrap_or_default();
                respond(&mut s, "200 OK", mime_of(&p), &bytes, &format!("Content-Disposition: attachment; filename=\"{name}\"\r\n"))
            }
            _ => respond(&mut s, "404 Not Found", "application/json", &json_err("unknown or expired link; ask the MCP tool for a new one"), ""),
        };
    }
    if path != "/mcp" {
        return respond(&mut s, "404 Not Found", "application/json", &json_err("not found, use /mcp"), "");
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
    *cx.host.borrow_mut() = host;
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
        let mut c = Config { enabled: true, port: 9000, token: "a".repeat(32), lan: false };
        // Files from before the LAN option count as local.
        assert_eq!(parse_config(&format!("on 9000 {}", c.token)), Some(c.clone()));
        c.lan = true;
        assert_eq!(parse_config(&format!("on 9000 {} lan", c.token)), Some(c));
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
        assert_eq!(origin_host("http://10.0.0.2:18765"), "10.0.0.2:18765");
    }

    #[test]
    fn command_has_url_and_token() {
        let c = Config { enabled: true, port: 1234, token: "t".repeat(32), lan: true };
        let cmd = claude_command(&c, "192.168.1.20");
        assert!(cmd.contains("http://192.168.1.20:1234/mcp"));
        assert!(cmd.contains(&format!("Bearer {}", c.token)));
    }
}
