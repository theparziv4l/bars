//! Hosts, services, timeline, script-scan, and SMB files API routes.

use crate::events::Event;
use crate::exec::run::ExecRequest;
use crate::files;
use crate::hosts::{self, DuplicateIp, HostFilter};
use crate::script_scanner;
use crate::web::state::{ApiError, AppState, attachment};
use anyhow::anyhow;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, RawQuery, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/projects/{id}/hosts", get(list_hosts).post(create_host))
        .route("/api/projects/{id}/host-tags", get(host_tags))
        .route("/api/projects/{id}/host-filter-options", get(host_filter_options))
        .route("/api/hosts/bulk-scope", post(bulk_scope))
        .route("/api/hosts/{id}", get(get_host).put(update_host).delete(delete_host))
        .route("/api/hosts/{id}/timeline", get(host_timeline))
        .route("/api/hosts/{id}/services", post(add_service))
        .route("/api/hosts/{id}/script-scan", post(host_script_scan))
        .route("/api/hosts/{id}/files/tree", get(files_tree))
        .route("/api/hosts/{id}/files/shares", get(files_shares))
        .route("/api/hosts/{id}/smb-credentials", get(smb_credentials))
        .route("/api/hosts/{id}/files/fetch", post(fetch_file))
        .route(
            "/api/hosts/{id}/files/upload",
            post(upload_file).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/api/files/{file_id}", get(file_details))
        .route("/api/files/{file_id}/text", get(file_text))
        .route("/api/files/{file_id}/download", get(file_download))
}

/// Runs a blocking DB/IO task and maps domain errors to semantic HTTP statuses.
async fn db_call<F, T>(state: &AppState, f: F) -> Result<T, ApiError>
where
    F: FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let db = Arc::clone(&state.db);
    let res = tokio::task::spawn_blocking(move || {
        let mut conn = db.acquire()?;
        f(&mut conn)
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("database task failed: {e}")))?;
    res.map_err(map_domain_err)
}

fn map_domain_err(err: anyhow::Error) -> ApiError {
    if err.chain().any(|c| c.downcast_ref::<DuplicateIp>().is_some()) {
        return ApiError::internal(err);
    }
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();
    if lower.contains("not found") || lower.contains("not downloaded locally yet") {
        return ApiError::not_found(msg);
    }
    if [
        "must be",
        "must not be",
        "invalid ",
        "too long",
        "required",
        "not allowed",
        "not viewable",
        "no mapped services",
        "host is excluded",
        "no smb credentials",
        "cannot hold",
        "path escapes",
        "refusing to write",
        "expected a json object",
        "no matching hosts",
        "host has no address",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return ApiError::bad_request(msg);
    }
    ApiError::internal(err)
}

fn percent_decode(s: &str, plus_as_space: bool) -> Result<String, ApiError> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ApiError::bad_request("invalid percent-encoding"));
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| ApiError::bad_request("invalid percent-encoding"))?;
                out.push(hex);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ApiError::bad_request("invalid UTF-8 in percent-encoded value"))
}

fn parse_query_pairs(raw: Option<&str>) -> Result<Vec<(String, String)>, ApiError> {
    let Some(raw) = raw.filter(|s| !s.is_empty()) else { return Ok(Vec::new()) };
    let mut pairs = Vec::new();
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        pairs.push((percent_decode(k, true)?, percent_decode(v, true)?));
    }
    Ok(pairs)
}

fn header_decoded(headers: &HeaderMap, name: &str) -> Result<Option<String>, ApiError> {
    let Some(val) = headers.get(name) else { return Ok(None) };
    let s = val.to_str().map_err(|_| ApiError::bad_request(format!("header {name} is not valid ASCII")))?;
    Ok(Some(percent_decode(s, false)?))
}

fn content_type_for(filename: &str) -> &'static str {
    match filename.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("txt" | "log" | "md" | "cfg" | "conf" | "ini" | "env" | "ps1" | "sh" | "bat" | "cmd" | "py" | "rs" | "go" | "sql" | "yaml" | "yml" | "toml") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("csv") => "text/csv; charset=utf-8",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// RAII guard for a unique temp directory containing the uploaded file with its exact name.
struct UploadTemp {
    dir: PathBuf,
    file: PathBuf,
}

impl UploadTemp {
    fn create(tmp_root: &FsPath, filename: &str, bytes: &[u8]) -> Result<Self, ApiError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(tmp_root).map_err(|e| ApiError::internal(e.into()))?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = tmp_root.join(format!("upload-{}-{}-{nanos}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| ApiError::internal(e.into()))?;
        let file = dir.join(filename);
        let guard = Self { dir, file };
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&guard.file)
            .map_err(|e| ApiError::internal(e.into()))?;
        f.write_all(bytes).map_err(|e| ApiError::internal(e.into()))?;
        Ok(guard)
    }
}

impl Drop for UploadTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn non_empty(s: String) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

// ---------------------------------------------------------------- hosts

async fn list_hosts(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let pairs = parse_query_pairs(raw.as_deref())?;
    let mut filter = HostFilter::default();
    let mut domain_param: Option<String> = None;
    let mut sort_by: Option<String> = None;
    let mut sort_dir: Option<String> = None;

    for (k, v) in pairs {
        match k.as_str() {
            "search" => filter.search = non_empty(v),
            "status" => filter.status = non_empty(v),
            "os" | "os_info" => filter.os_info = non_empty(v),
            "smb_signing" => filter.smb_signing = non_empty(v),
            "domain_id" | "domain" => domain_param = non_empty(v),
            "port" => {
                if let Some(p) = non_empty(v) {
                    let parsed = p.parse::<i64>().map_err(|_| ApiError::bad_request("port must be an integer"))?;
                    filter.port = Some(parsed);
                }
            }
            "excluded" => match v.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => filter.excluded = Some(true),
                "false" | "0" => filter.excluded = Some(false),
                "" => filter.excluded = None,
                _ => return Err(ApiError::bad_request("excluded must be true or false")),
            },
            "tags" => {
                for t in v.split(',') {
                    let t = t.trim();
                    if !t.is_empty() {
                        filter.tags.push(t.to_string());
                    }
                }
            }
            "sort_by" | "sort" => sort_by = non_empty(v),
            "sort_dir" => sort_dir = non_empty(v),
            _ => {}
        }
    }

    if let Some(s) = sort_by {
        let mapped = match s.as_str() {
            "ip" | "ip_address" => "ip_address",
            "host" => "host",
            "os" | "os_info" => "os_info",
            "smb_signing" => "smb_signing",
            "services" | "service_count" => "service_count",
            "runs" | "execution_count" => "execution_count",
            "files" | "file_count" => "file_count",
            "discovered_at" => "discovered_at",
            _ => "discovered_at",
        };
        filter.sort = Some(mapped.to_string());
        filter.desc = sort_dir.as_deref().is_some_and(|d| d.eq_ignore_ascii_case("desc"));
    }

    let body = db_call(&state, move |c| {
        if let Some(d) = domain_param {
            if let Ok(dom_id) = d.parse::<i64>() {
                let name: Option<String> = c
                    .query_row(
                        "SELECT name FROM ad_domains WHERE id = ?1 AND deleted_at IS NULL",
                        params![dom_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(name) = name else {
                    return Ok(json!({ "hosts": [], "total": 0 }));
                };
                filter.domain = Some(name);
            } else {
                filter.domain = Some(d);
            }
        }
        let (rows, total) = hosts::list(c, project_id, &filter)?;
        let hosts: Vec<Value> = rows.iter().map(hosts::HostRow::to_json).collect();
        Ok(json!({ "hosts": hosts, "total": total }))
    })
    .await?;
    Ok(Json(body))
}

async fn host_tags(State(state): State<Arc<AppState>>, Path(project_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let tags = db_call(&state, move |c| hosts::project_tags(c, project_id)).await?;
    Ok(Json(json!({ "tags": tags })))
}

async fn host_filter_options(State(state): State<Arc<AppState>>, Path(project_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let opts = db_call(&state, move |c| hosts::filter_options(c, project_id)).await?;
    Ok(Json(opts))
}

async fn create_host(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (id, host) = db_call(&state, move |c| {
        let id = hosts::create(c, project_id, &body)?;
        let host = hosts::get(c, id)?.to_json();
        Ok((id, host))
    })
    .await?;
    let _ = state.bus.send(Event::HostCreated { project_id, host_id: id });
    Ok(Json(json!({ "id": id, "host": host })))
}

#[derive(Deserialize)]
struct BulkScopeReq {
    host_ids: Vec<i64>,
    excluded: bool,
}

async fn bulk_scope(State(state): State<Arc<AppState>>, Json(req): Json<BulkScopeReq>) -> Result<Json<Value>, ApiError> {
    if req.host_ids.is_empty() {
        return Err(ApiError::bad_request("host_ids must not be empty"));
    }
    let ids = req.host_ids;
    let excluded = req.excluded;
    let (updated, targets) = db_call(&state, move |c| {
        let ids_json = serde_json::to_string(&ids)?;
        let targets: Vec<(i64, i64)> = c
            .prepare("SELECT id, project_id FROM hosts WHERE deleted_at IS NULL AND id IN (SELECT value FROM json_each(?1))")?
            .query_map(params![ids_json], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let updated = hosts::set_excluded(c, &ids, excluded)?;
        Ok((updated, targets))
    })
    .await?;
    for (host_id, project_id) in targets {
        let _ = state.bus.send(Event::HostUpdated { project_id, host_id });
    }
    Ok(Json(json!({ "updated": updated })))
}

async fn get_host(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let body = db_call(&state, move |c| {
        let host = hosts::get(c, id)?.to_json();
        let executions: Vec<Value> = c
            .prepare(
                "SELECT e.id, e.item_id, ci.name AS item_name, e.version, e.status, e.command, \
                        e.exit_code, e.created_at, e.started_at, e.completed_at, \
                        e.flow_execution_id, e.flow_step_index \
                 FROM executions e \
                 LEFT JOIN checklist_items ci ON ci.id = e.item_id \
                 WHERE e.host_id = ?1 AND e.deleted_at IS NULL \
                 ORDER BY e.created_at DESC, e.id DESC",
            )?
            .query_map(params![id], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "item_id": r.get::<_, i64>(1)?,
                    "item_name": r.get::<_, Option<String>>(2)?,
                    "version": r.get::<_, i64>(3)?,
                    "status": r.get::<_, String>(4)?,
                    "command": r.get::<_, String>(5)?,
                    "exit_code": r.get::<_, Option<i64>>(6)?,
                    "created_at": r.get::<_, Option<String>>(7)?,
                    "started_at": r.get::<_, Option<String>>(8)?,
                    "completed_at": r.get::<_, Option<String>>(9)?,
                    "flow_execution_id": r.get::<_, Option<String>>(10)?,
                    "flow_step_index": r.get::<_, Option<i64>>(11)?,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(json!({ "host": host, "executions": executions }))
    })
    .await?;
    Ok(Json(body))
}

async fn update_host(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (project_id, host) = db_call(&state, move |c| {
        hosts::update(c, id, &patch)?;
        let row = hosts::get(c, id)?;
        Ok((row.host.project_id, row.to_json()))
    })
    .await?;
    let _ = state.bus.send(Event::HostUpdated { project_id, host_id: id });
    Ok(Json(json!({ "host": host })))
}

async fn delete_host(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let project_id = db_call(&state, move |c| {
        let project_id = hosts::get(c, id)?.host.project_id;
        hosts::delete(c, id)?;
        Ok(project_id)
    })
    .await?;
    let _ = state.bus.send(Event::HostUpdated { project_id, host_id: id });
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TimelineQuery {
    limit: Option<i64>,
}

async fn host_timeline(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<TimelineQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = q.limit.unwrap_or(100);
    let data = db_call(&state, move |c| hosts::timeline(c, id, limit)).await?;
    Ok(Json(data))
}

async fn add_service(
    State(state): State<Arc<AppState>>,
    Path(host_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let (service_id, project_id) = db_call(&state, move |c| {
        let project_id = hosts::get(c, host_id)?.host.project_id;
        let service_id = hosts::add_service(c, host_id, &body)?;
        Ok((service_id, project_id))
    })
    .await?;
    let _ = state.bus.send(Event::HostUpdated { project_id, host_id });
    Ok(Json(json!({ "id": service_id })))
}

#[derive(Deserialize, Default)]
struct ScriptScanReq {
    service_names: Option<Vec<String>>,
    timing: Option<i64>,
    extra_args: Option<String>,
}

async fn host_script_scan(
    State(state): State<Arc<AppState>>,
    Path(host_id): Path<i64>,
    body: Option<Json<ScriptScanReq>>,
) -> Result<Json<Value>, ApiError> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let timing = req.timing.unwrap_or(4);
    if !(0..=5).contains(&timing) {
        return Err(ApiError::bad_request("timing must be between 0 and 5"));
    }
    let extra_args = req.extra_args.unwrap_or_default();
    let service_names = req.service_names;

    let (item_id, command) = db_call(&state, move |c| {
        let (project_id, command) =
            script_scanner::host_script_scan_command(c, host_id, service_names.as_deref(), timing, &extra_args)?;
        let item_id = script_scanner::host_script_scan_item(c, project_id)?;
        Ok((item_id, command))
    })
    .await?;

    let engine = Arc::clone(&state.engine);
    let command_for_exec = command.clone();
    let execution_id = tokio::task::spawn_blocking(move || {
        engine.start(ExecRequest {
            item_id,
            host_id: Some(host_id),
            variables: Map::new(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: Some(command_for_exec),
        })
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("script scan task failed: {e}")))?
    .map_err(map_domain_err)?;

    Ok(Json(json!({ "execution_id": execution_id, "command": command })))
}

// ---------------------------------------------------------------- SMB files

async fn files_tree(State(state): State<Arc<AppState>>, Path(host_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let data = db_call(&state, move |c| files::tree(c, host_id)).await?;
    Ok(Json(data))
}

async fn files_shares(State(state): State<Arc<AppState>>, Path(host_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let data = db_call(&state, move |c| files::list_shares(c, host_id)).await?;
    Ok(Json(data))
}

async fn smb_credentials(State(state): State<Arc<AppState>>, Path(host_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let creds = db_call(&state, move |c| files::resolve_smb_credentials(c, host_id)).await?;
    Ok(Json(json!({
        "username": creds.username,
        "password": creds.password,
        "domain": creds.domain,
        "source": creds.source,
        "domain_name": creds.domain_name,
    })))
}

async fn file_details(State(state): State<Arc<AppState>>, Path(file_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let data = db_call(&state, move |c| files::file_details(c, file_id)).await?;
    Ok(Json(data))
}

async fn file_text(State(state): State<Arc<AppState>>, Path(file_id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let paths = state.paths.clone();
    let (text, truncated) = db_call(&state, move |c| files::view_text(c, &paths, file_id)).await?;
    Ok(Json(json!({ "text": text, "truncated": truncated })))
}

async fn file_download(State(state): State<Arc<AppState>>, Path(file_id): Path<i64>) -> Result<Response, ApiError> {
    let paths = state.paths.clone();
    let (name, bytes) = db_call(&state, move |c| {
        let details = files::file_details(c, file_id)?;
        let name = details.get("name").and_then(Value::as_str).unwrap_or("download").to_string();
        let path = files::local_copy_path(c, &paths, file_id)?;
        let bytes = std::fs::read(&path)?;
        Ok((name, bytes))
    })
    .await?;
    let ct = content_type_for(&name);
    Ok(attachment(&name, ct, bytes))
}

#[derive(Deserialize)]
struct FetchFileReq {
    file_id: Option<i64>,
    share: String,
    remote_path: String,
    username: Option<String>,
    password: Option<String>,
    domain: Option<String>,
}

async fn fetch_file(
    State(state): State<Arc<AppState>>,
    Path(host_id): Path<i64>,
    Json(req): Json<FetchFileReq>,
) -> Result<Json<Value>, ApiError> {
    let share = req.share.trim().to_string();
    let remote_path = req.remote_path.trim().to_string();
    if share.is_empty() || remote_path.is_empty() {
        return Err(ApiError::bad_request("share and remote_path are required"));
    }

    let paths = state.paths.clone();
    let file_id = req.file_id;
    let local_path = db_call(&state, move |c| {
        if let Some(fid) = file_id {
            let owner: Option<i64> = c
                .query_row("SELECT host_id FROM discovered_files WHERE id = ?1", params![fid], |r| r.get(0))
                .optional()?;
            if owner != Some(host_id) {
                return Err(anyhow!("File not found"));
            }
        }
        let (username, password, domain) = match req.username.as_deref().filter(|s| !s.is_empty()) {
            Some(u) => (u.to_string(), req.password.unwrap_or_default(), req.domain.unwrap_or_default()),
            None => {
                let resolved = files::resolve_smb_credentials(c, host_id)?;
                (resolved.username, resolved.password, resolved.domain)
            }
        };
        let dom = (!domain.is_empty()).then_some(domain.as_str());
        let local = files::fetch_smb(c, &paths, host_id, &share, &remote_path, &username, &password, dom)?;
        if let Some(fid) = file_id {
            files::record_download(c, fid, &local)?;
        }
        Ok(local)
    })
    .await?;

    let mut resp = json!({ "ok": true, "local_path": local_path.to_string_lossy() });
    if let Some(fid) = file_id {
        resp["file_id"] = json!(fid);
    }
    Ok(Json(resp))
}

async fn upload_file(
    State(state): State<Arc<AppState>>,
    Path(host_id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let share = header_decoded(&headers, "x-smb-share")?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("X-Smb-Share header is required"))?;
    let remote_dir = header_decoded(&headers, "x-smb-remote-dir")?
        .ok_or_else(|| ApiError::bad_request("X-Smb-Remote-Dir header is required"))?;
    let filename = header_decoded(&headers, "x-smb-filename")?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("X-Smb-Filename header is required"))?;

    if filename == "." || filename.contains('/') || filename.contains('\\') || filename.contains('\0') || filename.contains("..") {
        return Err(ApiError::bad_request("X-Smb-Filename must not contain path separators or '..'"));
    }

    let user_hdr = header_decoded(&headers, "x-smb-user")?;
    let pass_hdr = header_decoded(&headers, "x-smb-password")?;
    let domain_hdr = header_decoded(&headers, "x-smb-domain")?;

    let paths = state.paths.clone();
    let db = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || {
        // Keep temp creation and RAII cleanup inside spawn_blocking so client disconnect
        // cannot delete the file while smbclient is still running.
        let temp = UploadTemp::create(&paths.tmp_dir(), &filename, &body)?;
        let conn = db.acquire().map_err(ApiError::internal)?;
        let (username, password, domain) = match user_hdr.as_deref().filter(|s| !s.is_empty()) {
            Some(u) => (u.to_string(), pass_hdr.unwrap_or_default(), domain_hdr.unwrap_or_default()),
            None => {
                let resolved = files::resolve_smb_credentials(&conn, host_id).map_err(map_domain_err)?;
                (resolved.username, resolved.password, resolved.domain)
            }
        };
        let dom = (!domain.is_empty()).then_some(domain.as_str());
        let res = files::upload_smb(&conn, &paths, host_id, &share, &remote_dir, &temp.file, &username, &password, dom)
            .map_err(map_domain_err);
        drop(conn);
        drop(temp);
        res
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("upload task failed: {e}")))??;

    Ok(Json(json!({ "ok": true })))
}
