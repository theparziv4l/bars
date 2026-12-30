//! Shared state, SQLite connection pool, live output buffers, MCP handle, and API error helpers.

use crate::db::{self, Paths};
use crate::events::{Bus, Event};
use crate::exec::run::{AlreadyActive, Engine, NotFound};
use crate::hosts::DuplicateIp;
use crate::mcp;
use anyhow::{Context, Result, anyhow};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::Connection;
use serde_json::json;
use std::collections::HashMap;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast::error::RecvError;

/// Most live output kept per run. Older text is dropped; full output is read from DB after completion.
pub const LIVE_CAP: usize = 2 * 1024 * 1024;
/// How far past the cap the buffer may grow before it is trimmed (avoids trimming per line).
pub const LIVE_SLACK: usize = 256 * 1024;
pub const LIVE_MARKER: &str = "\u{2026} output truncated, full output after completion\n";

/// Minimal reusable SQLite connection pool (WAL mode) with RAII return on drop.
pub struct DbPool {
    path: PathBuf,
    idle: Arc<Mutex<Vec<Connection>>>,
}

impl DbPool {
    pub fn new(path: PathBuf) -> Self {
        Self { path, idle: Arc::new(Mutex::new(Vec::new())) }
    }

    pub fn acquire(&self) -> Result<PooledConn> {
        let conn = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let conn = match conn {
            Some(c) => c,
            None => db::open(&self.path)?,
        };
        Ok(PooledConn { conn: Some(conn), idle: Arc::clone(&self.idle) })
    }
}

pub struct PooledConn {
    conn: Option<Connection>,
    idle: Arc<Mutex<Vec<Connection>>>,
}

impl Deref for PooledConn {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("pooled connection active")
    }
}

impl DerefMut for PooledConn {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("pooled connection active")
    }
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // Never return a connection with an open transaction (e.g. after a panic).
            if conn.is_autocommit() {
                self.idle.lock().unwrap_or_else(|e| e.into_inner()).push(conn);
            }
        }
    }
}

/// Appends a line to a run's live buffer, keeping roughly `LIVE_CAP` bytes of trailing whole lines.
pub fn push_live(buf: &mut String, line: &str) {
    buf.push_str(line);
    if !line.ends_with('\n') {
        buf.push('\n');
    }
    if buf.len() <= LIVE_CAP + LIVE_SLACK {
        return;
    }
    let body = if buf.starts_with(LIVE_MARKER) { LIVE_MARKER.len() } else { 0 };
    let mut cut = buf.len() - LIVE_CAP;
    while !buf.is_char_boundary(cut) {
        cut += 1;
    }
    if let Some(nl) = buf[cut..].find('\n')
        && cut + nl + 1 < buf.len()
    {
        cut += nl + 1;
    }
    buf.replace_range(body..cut, "");
    if body == 0 {
        buf.insert_str(0, LIVE_MARKER);
    }
}

/// In-memory capped live stdout/stderr tail buffers keyed by execution id.
#[derive(Default)]
pub struct LiveBuffers {
    inner: RwLock<HashMap<i64, String>>,
}

impl LiveBuffers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, execution_id: i64, line: &str) {
        let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
        push_live(map.entry(execution_id).or_default(), line);
    }

    pub fn get(&self, execution_id: i64) -> Option<String> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).get(&execution_id).cloned()
    }

    pub fn remove(&self, execution_id: i64) {
        self.inner.write().unwrap_or_else(|e| e.into_inner()).remove(&execution_id);
    }

    /// Drops buffers for executions that are no longer pending/running (or no longer exist).
    pub fn prune_finished(&self, conn: &Connection) {
        let ids: Vec<i64> = self.inner.read().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        let mut drop_ids = Vec::new();
        for id in ids {
            let active: Result<bool, _> = conn.query_row(
                "SELECT status IN ('pending', 'running') FROM executions WHERE id = ?1",
                [id],
                |r| r.get(0),
            );
            if matches!(active, Ok(false) | Err(rusqlite::Error::QueryReturnedNoRows)) {
                drop_ids.push(id);
            }
        }
        if !drop_ids.is_empty() {
            let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
            for id in drop_ids {
                map.remove(&id);
            }
        }
    }
}

/// Live state of the optional read-only reporting MCP server.
pub struct McpState {
    pub cfg: mcp::Config,
    pub server: Option<mcp::Server>,
    pub error: Option<String>,
    pub host: String,
}

impl McpState {
    /// Stops any running MCP server, recomputes the advertised client host, and starts a new
    /// server when `self.cfg.enabled` is true.
    pub fn apply(&mut self, paths: &Paths) {
        self.server = None;
        self.error = None;
        self.host = mcp::client_host(&self.cfg);
        if self.cfg.enabled {
            match mcp::Server::start(paths, self.cfg.port, &self.cfg.token, self.cfg.lan) {
                Ok(server) => self.server = Some(server),
                Err(err) => self.error = Some(format!("{err:#}")),
            }
        }
    }
}

pub struct AppState {
    pub paths: Paths,
    pub db: Arc<DbPool>,
    pub bus: Bus,
    pub engine: Arc<Engine>,
    pub live: Arc<LiveBuffers>,
    pub mcp: Arc<Mutex<McpState>>,
    pub token: String,
    pub session_id: String,
}

impl AppState {
    pub fn new(paths: Paths, bus: Bus, engine: Arc<Engine>, token: String) -> Result<Arc<Self>> {
        let db = Arc::new(DbPool::new(paths.db_file()));
        // Warm one connection and guarantee the database file exists before MCP opens read-only.
        let _ = db.acquire().context("open database pool")?;
        let cfg = mcp::load_config(&paths.data);
        let mut mcp_state = McpState { cfg, server: None, error: None, host: String::new() };
        mcp_state.apply(&paths);
        Ok(Arc::new(Self {
            paths,
            db,
            bus,
            engine,
            live: Arc::new(LiveBuffers::new()),
            mcp: Arc::new(Mutex::new(mcp_state)),
            token,
            session_id: new_token_256(),
        }))
    }

    pub async fn with_db<F, T>(&self, f: F) -> Result<T, ApiError>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db = Arc::clone(&self.db);
        let res = tokio::task::spawn_blocking(move || {
            let mut conn = db.acquire()?;
            f(&mut conn)
        })
        .await
        .map_err(|e| ApiError::internal(anyhow!("database task failed: {e}")))?;
        res.map_err(ApiError::internal)
    }

    /// Subscribes to the event bus to feed live output buffers and free them on completion.
    pub fn spawn_live_collector(&self) -> tokio::task::JoinHandle<()> {
        let mut sub = self.bus.subscribe();
        let live = Arc::clone(&self.live);
        let db = Arc::clone(&self.db);
        tokio::spawn(async move {
            loop {
                match sub.recv().await {
                    Ok(Event::Output { execution_id, line, .. }) => live.push(execution_id, &line),
                    Ok(Event::ExecutionStatus { execution_id, status, .. }) if status.is_terminal() => {
                        live.remove(execution_id);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        let live = Arc::clone(&live);
                        let db = Arc::clone(&db);
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Ok(conn) = db.acquire() {
                                live.prune_finished(&conn);
                            }
                        })
                        .await;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }
}

/// JSON error response `{ "error": "<message>" }`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self { status, message: msg.into() }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, msg)
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg)
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, msg)
    }

    /// Maps known domain errors (`NotFound`, `AlreadyActive`, `DuplicateIp`) to 404/409.
    pub fn internal(err: anyhow::Error) -> Self {
        for cause in err.chain() {
            if cause.downcast_ref::<NotFound>().is_some() {
                return Self::not_found(cause.to_string());
            }
            if cause.downcast_ref::<AlreadyActive>().is_some() || cause.downcast_ref::<DuplicateIp>().is_some() {
                return Self::conflict(cause.to_string());
            }
        }
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// 64 lowercase hex chars (256 bits) from `/dev/urandom`; falls back to time + pid + counter.
pub fn new_token_256() -> String {
    static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(0);
    let mut b = [0u8; 32];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let pid = std::process::id() as u128;
        let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed) as u128;
        b[..16].copy_from_slice(&(t ^ (pid << 64)).to_le_bytes());
        b[16..].copy_from_slice(&(t.wrapping_mul(6364136223846793005) ^ seq).to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Builds a binary download response with a sanitized `Content-Disposition: attachment` header.
pub fn attachment(filename: &str, content_type: &str, bytes: Vec<u8>) -> Response {
    let clean: String = filename
        .chars()
        .map(|c| match c {
            '"' | '\r' | '\n' | '\\' | '/' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let clean = clean.trim();
    let safe_name = if clean.is_empty() { "download" } else { clean };
    let disp = format!("attachment; filename=\"{safe_name}\"");
    let mut resp = (StatusCode::OK, bytes).into_response();
    if let Ok(v) = HeaderValue::from_str(content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&disp) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}
