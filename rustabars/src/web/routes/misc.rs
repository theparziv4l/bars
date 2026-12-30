//! Project/library variables, whole-library export/import, global search, and MCP settings routes.

use crate::events::Event;
use crate::model::{DiscoveredFile, Host, LibraryVariable, ProjectVariable};
use crate::web::state::{ApiError, AppState, McpState, attachment};
use crate::{ad_domains, hosts, library, mcp, search, settings, variables};
use anyhow::anyhow;
use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const LIBRARY_IMPORT_MAX_BYTES: usize = 100 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/projects/{id}/variables", get(list_project_variables).post(upsert_project_variable))
        .route("/api/variables/{id}", delete(delete_project_variable))
        .route("/api/variables/bulk-delete", post(bulk_delete_project_variables))
        .route("/api/projects/{id}/variables/import-library", post(import_library_vars_into_project))
        .route("/api/library/variables", get(list_library_variables).post(create_library_variable))
        .route("/api/library/variables/bulk-delete", post(bulk_delete_library_variables))
        .route("/api/library/variables/export", get(export_library_variables))
        .route("/api/library/variables/import", post(import_library_variables))
        .route("/api/library/variables/{id}", put(update_library_variable).delete(delete_library_variable))
        .route("/api/library/export", get(export_whole_library))
        .route(
            "/api/library/import",
            post(import_whole_library).layer(DefaultBodyLimit::max(LIBRARY_IMPORT_MAX_BYTES)),
        )
        .route("/api/search", get(global_search))
        .route("/api/settings", get(get_app_settings).put(update_app_settings))
        .route("/api/settings/mcp", get(get_mcp_settings).put(update_mcp_settings))
}

fn is_infra_err(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some() || c.downcast_ref::<std::io::Error>().is_some())
}

fn map_var_error(err: anyhow::Error) -> ApiError {
    if is_infra_err(&err) {
        return ApiError::internal(err);
    }
    let msg = format!("{err:#}");
    if msg.contains("not found") {
        ApiError::not_found(msg)
    } else if msg.contains("already exists") {
        ApiError::conflict(msg)
    } else {
        ApiError::bad_request(msg)
    }
}

fn map_bad_request_error(err: anyhow::Error) -> ApiError {
    if is_infra_err(&err) {
        return ApiError::internal(err);
    }
    ApiError::bad_request(format!("{err:#}"))
}

async fn db_call<F, T, M>(state: &AppState, map_err: M, f: F) -> Result<T, ApiError>
where
    F: FnOnce(&mut rusqlite::Connection) -> anyhow::Result<T> + Send + 'static,
    M: FnOnce(anyhow::Error) -> ApiError,
    T: Send + 'static,
{
    let db = Arc::clone(&state.db);
    let res = tokio::task::spawn_blocking(move || {
        let mut conn = db.acquire()?;
        f(&mut conn)
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("database task failed: {e}")))?;
    res.map_err(map_err)
}

fn json_attachment(filename: &str, value: &Value) -> Result<Response, ApiError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| ApiError::internal(e.into()))?;
    Ok(attachment(filename, "application/json", bytes))
}

// ------------------------------------------------------------------ project variables

#[derive(Serialize)]
struct ProjectVariableEntry {
    variable: ProjectVariable,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain_name: Option<String>,
}

async fn list_project_variables(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
) -> Result<Json<Vec<ProjectVariableEntry>>, ApiError> {
    let rows = state
        .with_db(move |conn| {
            let vars = variables::list(conn, project_id)?;
            let domains: HashMap<i64, String> =
                ad_domains::list(conn, project_id)?.into_iter().map(|d| (d.id, d.name)).collect();
            let mut host_labels: HashMap<i64, String> = HashMap::new();
            for host_id in vars.iter().filter_map(|v| v.host_id).collect::<HashSet<_>>() {
                if let Ok(row) = hosts::get(conn, host_id) {
                    let h = row.host;
                    let label = [&h.hostname, &h.fqdn, &h.ip_address]
                        .into_iter()
                        .flatten()
                        .find(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_else(|| format!("Host #{host_id}"));
                    host_labels.insert(host_id, label);
                }
            }
            Ok(vars
                .into_iter()
                .map(|variable| {
                    let host_label = variable.host_id.and_then(|id| host_labels.get(&id).cloned());
                    let domain_name = variable.ad_domain_id.and_then(|id| domains.get(&id).cloned());
                    ProjectVariableEntry { variable, host_label, domain_name }
                })
                .collect())
        })
        .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct UpsertProjectVarBody {
    key: String,
    #[serde(default)]
    value: Value,
    var_type: Option<String>,
    host_id: Option<i64>,
    ad_domain_id: Option<i64>,
}

async fn upsert_project_variable(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    Json(body): Json<UpsertProjectVarBody>,
) -> Result<Json<Value>, ApiError> {
    if body.key.is_empty() {
        return Err(ApiError::bad_request("Key required"));
    }
    if body.value.is_null() {
        return Err(ApiError::bad_request("Value required"));
    }
    let key = body.key;
    let value = body.value;
    let var_type = body.var_type.unwrap_or_else(|| "string".to_string());
    let host_id = body.host_id;
    let ad_domain_id = body.ad_domain_id;
    let emit_key = key.clone();
    let id = db_call(&state, map_var_error, move |conn| {
        variables::upsert(conn, project_id, &key, &value, &var_type, host_id, ad_domain_id)
    })
    .await?;
    let _ = state.bus.send(Event::VariableUpdated { project_id, key: emit_key });
    Ok(Json(json!({ "id": id })))
}

async fn delete_project_variable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    db_call(&state, map_var_error, move |conn| variables::delete(conn, id)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct BulkDeleteBody {
    ids: Vec<i64>,
}

async fn bulk_delete_project_variables(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkDeleteBody>,
) -> Result<Json<Value>, ApiError> {
    let (deleted, failed) = state
        .with_db(move |conn| {
            let (mut deleted, mut failed) = (0usize, 0usize);
            for id in body.ids {
                match variables::delete(conn, id) {
                    Ok(()) => deleted += 1,
                    Err(_) => failed += 1,
                }
            }
            Ok((deleted, failed))
        })
        .await?;
    Ok(Json(json!({ "deleted": deleted, "failed": failed })))
}

#[derive(Deserialize)]
struct ImportLibraryVarsBody {
    variable_ids: Vec<i64>,
    ad_domain_id: Option<i64>,
}

async fn import_library_vars_into_project(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    Json(body): Json<ImportLibraryVarsBody>,
) -> Result<Json<Value>, ApiError> {
    let imported = state
        .with_db(move |conn| variables::import_library_into_project(conn, project_id, &body.variable_ids, body.ad_domain_id))
        .await?;
    Ok(Json(json!({ "imported": imported })))
}

// ------------------------------------------------------------------ library variables

async fn list_library_variables(State(state): State<Arc<AppState>>) -> Result<Json<Vec<LibraryVariable>>, ApiError> {
    let vars = state.with_db(|conn| variables::library_list(conn)).await?;
    Ok(Json(vars))
}

#[derive(Deserialize)]
struct CreateLibraryVarBody {
    key: String,
    #[serde(default)]
    value: Value,
    var_type: Option<String>,
    description: Option<String>,
    #[serde(default)]
    is_default_import: bool,
}

async fn create_library_variable(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateLibraryVarBody>,
) -> Result<Json<Value>, ApiError> {
    if body.key.is_empty() {
        return Err(ApiError::bad_request("Key is required"));
    }
    let var_type = body.var_type.unwrap_or_else(|| "string".to_string());
    let id = db_call(&state, map_var_error, move |conn| {
        variables::library_upsert(conn, &body.key, &body.value, &var_type, body.description.as_deref(), body.is_default_import)
    })
    .await?;
    Ok(Json(json!({ "id": id })))
}

async fn update_library_variable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    db_call(&state, map_var_error, move |conn| variables::library_update(conn, id, &patch)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_library_variable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    db_call(&state, map_var_error, move |conn| variables::library_delete(conn, id)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn bulk_delete_library_variables(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkDeleteBody>,
) -> Result<Json<Value>, ApiError> {
    let (deleted, failed) = state
        .with_db(move |conn| {
            let (mut deleted, mut failed) = (0usize, 0usize);
            for id in body.ids {
                match variables::library_delete(conn, id) {
                    Ok(()) => deleted += 1,
                    Err(_) => failed += 1,
                }
            }
            Ok((deleted, failed))
        })
        .await?;
    Ok(Json(json!({ "deleted": deleted, "failed": failed })))
}

async fn export_library_variables(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    let data = state.with_db(|conn| variables::library_export(conn)).await?;
    json_attachment("library_variables.json", &data)
}

async fn import_library_variables(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let imported = db_call(&state, map_bad_request_error, move |conn| variables::library_import(conn, &body)).await?;
    Ok(Json(json!({ "imported": imported })))
}

// ------------------------------------------------------------------ whole library

async fn export_whole_library(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    let data = state.with_db(|conn| library::export(conn)).await?;
    json_attachment("rustabars_library.json", &data)
}

async fn import_whole_library(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let report = db_call(&state, map_bad_request_error, move |conn| library::import(conn, &body)).await?;
    Ok(Json(json!({
        "groups": report.groups,
        "items": report.items,
        "flows": report.flows,
        "variables": report.variables,
        "skipped_steps": report.warnings,
    })))
}

// ------------------------------------------------------------------ global search

#[derive(Serialize)]
struct LogMatchJson {
    field: String,
    text: String,
}

#[derive(Serialize)]
struct LogHitJson {
    execution_id: i64,
    item_id: i64,
    item_name: String,
    host_id: Option<i64>,
    command: String,
    matches: Vec<LogMatchJson>,
}

#[derive(Serialize)]
struct SearchResponse {
    total: usize,
    logs: Vec<LogHitJson>,
    files: Vec<DiscoveredFile>,
    hosts: Vec<Host>,
}

async fn global_search(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<SearchResponse>, ApiError> {
    let project_id: i64 = params
        .get("project_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("project_id is required"))?
        .parse()
        .map_err(|_| ApiError::bad_request("project_id must be an integer"))?;
    let q = params.get("q").cloned().unwrap_or_default();
    let scopes_csv = params.get("scopes").map(String::as_str).unwrap_or("logs,files,hosts");
    let scopes = search::parse_scopes(scopes_csv).map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let regex = match params.get("regex").map(|s| s.trim()) {
        None | Some("") | Some("false") | Some("0") => false,
        Some("true") | Some("1") => true,
        Some(_) => return Err(ApiError::bad_request("regex must be true or false")),
    };
    let limit: i64 = match params.get("limit").filter(|s| !s.is_empty()) {
        None => 500,
        Some(s) => s.parse().map_err(|_| ApiError::bad_request("limit must be an integer"))?,
    };

    let results = db_call(&state, map_bad_request_error, move |conn| {
        search::search(conn, project_id, &q, &scopes, regex, limit)
    })
    .await?;

    let total = results.total();
    let logs = results
        .logs
        .into_iter()
        .map(|hit| LogHitJson {
            execution_id: hit.execution_id,
            item_id: hit.item_id,
            item_name: hit.item_name,
            host_id: hit.host_id,
            command: hit.command,
            matches: hit.matches.into_iter().map(|m| LogMatchJson { field: m.field, text: m.text }).collect(),
        })
        .collect();
    Ok(Json(SearchResponse { total, logs, files: results.files, hosts: results.hosts }))
}

// ------------------------------------------------------------------ MCP settings

fn mcp_status_json(st: &McpState) -> Value {
    let url = mcp::url(&st.host, st.cfg.port);
    let claude_command = mcp::claude_command(&st.cfg, &st.host);
    let mut obj = json!({
        "config": {
            "enabled": st.cfg.enabled,
            "port": st.cfg.port,
            "token": st.cfg.token,
            "lan": st.cfg.lan,
        },
        "running": st.server.is_some(),
        "host": st.host,
        "url": url,
        "claude_command": claude_command,
        "tools": mcp::tools::list(),
    });
    if let Some(server) = &st.server {
        obj["running_port"] = json!(server.port);
    }
    if let Some(err) = &st.error {
        obj["error"] = json!(err);
    }
    obj
}

async fn get_mcp_settings(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let st = state.mcp.lock().map_err(|_| ApiError::internal(anyhow!("mcp state lock poisoned")))?;
    Ok(Json(mcp_status_json(&st)))
}

#[derive(Deserialize)]
struct UpdateMcpBody {
    enabled: Option<bool>,
    port: Option<i64>,
    lan: Option<bool>,
    regenerate_token: Option<bool>,
}

async fn update_mcp_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpdateMcpBody>,
) -> Result<Json<Value>, ApiError> {
    let port = match body.port {
        None => None,
        Some(p) if (1..=65535).contains(&p) => Some(p as u16),
        Some(_) => return Err(ApiError::bad_request("port must be between 1 and 65535")),
    };
    let status = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let mut st = state.mcp.lock().map_err(|_| ApiError::internal(anyhow!("mcp state lock poisoned")))?;
        if let Some(enabled) = body.enabled {
            st.cfg.enabled = enabled;
        }
        if let Some(p) = port {
            st.cfg.port = p;
        }
        if let Some(lan) = body.lan {
            st.cfg.lan = lan;
        }
        if body.regenerate_token == Some(true) {
            st.cfg.token = mcp::new_token();
        }
        mcp::save_config(&state.paths.data, &st.cfg).map_err(ApiError::internal)?;
        st.apply(&state.paths);
        Ok(mcp_status_json(&st))
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("mcp update task failed: {e}")))??;
    Ok(Json(status))
}

// ------------------------------------------------------------------ App settings

async fn get_app_settings(State(state): State<Arc<AppState>>) -> Result<Json<settings::AppSettings>, ApiError> {
    let data = state.paths.data.clone();
    let cfg = tokio::task::spawn_blocking(move || settings::load(&data))
        .await
        .map_err(|e| ApiError::internal(anyhow!("settings load task failed: {e}")))?;
    Ok(Json(cfg))
}

#[derive(Deserialize)]
struct UpdateAppSettingsBody {
    default_timeout: Option<i64>,
}

async fn update_app_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<UpdateAppSettingsBody>,
) -> Result<Json<settings::AppSettings>, ApiError> {
    if let Some(t) = body.default_timeout
        && t < 1
    {
        return Err(ApiError::bad_request("default_timeout must be at least 1"));
    }
    let data = state.paths.data.clone();
    let cfg = tokio::task::spawn_blocking(move || -> Result<settings::AppSettings, ApiError> {
        let mut cfg = settings::load(&data);
        if let Some(t) = body.default_timeout {
            cfg.default_timeout = t;
        }
        settings::save(&data, &cfg).map_err(ApiError::internal)?;
        Ok(cfg)
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("settings update task failed: {e}")))??;
    Ok(Json(cfg))
}
