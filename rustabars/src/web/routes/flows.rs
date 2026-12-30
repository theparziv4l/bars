//! Flows CRUD, graph save, template cloning, JSON import/export, and flow engine run routes.

use crate::exec::run::{AlreadyActive, NotFound};
use crate::flows::engine::{self, BatchProgress, FlowStart, StepStatus};
use crate::flows::{self, StepInput};
use crate::hosts::DuplicateIp;
use crate::model::{ChecklistItem, ExecStatus, Flow, FlowExecution, FlowStep, OnFailure, TargetMode};
use crate::web::state::{ApiError, AppState, attachment};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::routing::{get, post, put};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

const IMPORT_BODY_LIMIT: usize = 100 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/flows", get(list_flows).post(create_flow))
        .route("/api/flows/bulk-delete", post(bulk_delete_flows))
        .route("/api/flows/export", get(export_flows))
        .route(
            "/api/flows/import",
            post(import_flows).layer(DefaultBodyLimit::max(IMPORT_BODY_LIMIT)),
        )
        .route("/api/flows/{id}", get(get_flow).put(update_flow).delete(delete_flow))
        .route("/api/flows/{id}/graph", put(save_graph))
        .route("/api/flows/{id}/start", post(start_flow))
        .route("/api/flows/{id}/runs", get(list_runs))
        .route("/api/projects/{id}/flows/import-templates", post(import_templates))
        .route("/api/flow-runs/{run_id}", get(get_run))
        .route("/api/flow-runs/{run_id}/pause", post(pause_run))
        .route("/api/flow-runs/{run_id}/resume", post(resume_run))
        .route("/api/flow-runs/{run_id}/cancel", post(cancel_run))
}

#[derive(Debug, Deserialize)]
struct ListFlowsQuery {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ExportFlowsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    flow_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ImportFlowsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    ad_domain_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BulkDeleteBody {
    ids: Vec<i64>,
}

#[derive(Debug, Deserialize)]
struct ImportTemplatesBody {
    flow_ids: Vec<i64>,
    #[serde(default)]
    ad_domain_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct FlowListEntry {
    flow: Flow,
    #[serde(skip_serializing_if = "Option::is_none")]
    ad_domain_name: Option<String>,
    step_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_run: Option<FlowExecution>,
}

#[derive(Debug, Serialize)]
struct FlowStepPair {
    step: FlowStep,
    item: ChecklistItem,
}

#[derive(Debug, Serialize)]
struct FlowDetail {
    flow: Flow,
    #[serde(skip_serializing_if = "Option::is_none")]
    ad_domain_name: Option<String>,
    steps: Vec<FlowStepPair>,
}

#[derive(Debug, Serialize)]
struct BatchProgressJson {
    total: i64,
    completed: i64,
    successful: i64,
}

impl From<BatchProgress> for BatchProgressJson {
    fn from(b: BatchProgress) -> Self {
        Self { total: b.total, completed: b.completed, successful: b.successful }
    }
}

#[derive(Debug, Serialize)]
struct StepStatusJson {
    step_id: i64,
    order_index: i64,
    item_id: i64,
    status: Option<ExecStatus>,
    execution_id: Option<i64>,
    started_at: Option<String>,
    completed_at: Option<String>,
    exit_code: Option<i64>,
    batch: Option<BatchProgressJson>,
}

impl From<StepStatus> for StepStatusJson {
    fn from(s: StepStatus) -> Self {
        Self {
            step_id: s.step_id,
            order_index: s.order_index,
            item_id: s.item_id,
            status: s.status,
            execution_id: s.execution_id,
            started_at: s.started_at,
            completed_at: s.completed_at,
            exit_code: s.exit_code,
            batch: s.batch.map(BatchProgressJson::from),
        }
    }
}

#[derive(Debug, Serialize)]
struct FlowRunStepView {
    step: FlowStep,
    item: ChecklistItem,
    status: StepStatusJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_execution_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct FlowRunView {
    run: FlowExecution,
    flow: Flow,
    steps: Vec<FlowRunStepView>,
}

fn parse_opt_i64(field: &str, raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(s) => s.parse::<i64>().map(Some).map_err(|_| ApiError::bad_request(format!("Invalid {field}"))),
    }
}

fn parse_json<T: for<'de> Deserialize<'de>>(bytes: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(bytes).map_err(|e| ApiError::bad_request(format!("Invalid JSON body: {e}")))
}

fn parse_json_object(bytes: &Bytes) -> Result<Map<String, Value>, ApiError> {
    match parse_json::<Value>(bytes)? {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::bad_request("Request body must be a JSON object")),
    }
}

/// Maps flow/engine errors to semantic HTTP status codes (404/409/400/500).
fn map_flow_err(err: anyhow::Error) -> ApiError {
    for cause in err.chain() {
        if cause.downcast_ref::<NotFound>().is_some() {
            return ApiError::not_found(cause.to_string());
        }
        if cause.downcast_ref::<AlreadyActive>().is_some() || cause.downcast_ref::<DuplicateIp>().is_some() {
            return ApiError::conflict(cause.to_string());
        }
    }
    if err.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some()) {
        return ApiError::internal(err);
    }
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();
    if lower.starts_with("flow not found")
        || lower.starts_with("flow execution not found")
        || (lower.starts_with("flow ") && lower.contains(" not found"))
    {
        return ApiError::not_found(msg);
    }
    if lower.starts_with("cannot pause flow in ")
        || lower.starts_with("cannot resume flow in ")
        || lower.starts_with("cannot stop flow in ")
        || lower.contains("no paused step recorded")
    {
        return ApiError::conflict(msg);
    }
    ApiError::bad_request(msg)
}

fn run_flow_db<F, T>(state: &AppState, f: F) -> impl std::future::Future<Output = Result<T, ApiError>>
where
    F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
    T: Send + 'static,
{
    let db = Arc::clone(&state.db);
    async move {
        tokio::task::spawn_blocking(move || {
            let mut conn = db.acquire().map_err(ApiError::internal)?;
            f(&mut conn)
        })
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!("database task failed: {e}")))?
    }
}

fn object_or_empty(obj: &Map<String, Value>, key: &str) -> Result<Value, ApiError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(json!({})),
        Some(v @ Value::Object(_)) => Ok(v.clone()),
        Some(_) => Err(ApiError::bad_request(format!("{key} must be an object"))),
    }
}

fn parse_step_input(raw: &Value, idx: usize) -> Result<StepInput, ApiError> {
    let obj = raw.as_object().ok_or_else(|| ApiError::bad_request(format!("Step {} must be an object", idx + 1)))?;
    let checklist_item_id = obj
        .get("checklist_item_id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ApiError::bad_request(format!("Step {} needs checklist_item_id", idx + 1)))?;
    let on_failure = match obj.get("on_failure") {
        None | Some(Value::Null) => OnFailure::Stop,
        Some(v) => v
            .as_str()
            .ok_or_else(|| ApiError::bad_request(format!("Step {} on_failure must be text", idx + 1)))?
            .parse::<OnFailure>()
            .map_err(|e| ApiError::bad_request(format!("Step {}: {e}", idx + 1)))?,
    };
    let target_mode = match obj.get("target_mode") {
        None | Some(Value::Null) => TargetMode::Inherit,
        Some(v) => v
            .as_str()
            .ok_or_else(|| ApiError::bad_request(format!("Step {} target_mode must be text", idx + 1)))?
            .parse::<TargetMode>()
            .map_err(|e| ApiError::bad_request(format!("Step {}: {e}", idx + 1)))?,
    };
    let timeout_override = match obj.get("timeout_override") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 1 => Some(n),
            _ => return Err(ApiError::bad_request(format!("Step {} timeout_override must be at least 1", idx + 1))),
        },
    };
    let condition = match obj.get("condition") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| ApiError::bad_request(format!("Step {} condition must be text", idx + 1)))?;
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    };
    Ok(StepInput {
        checklist_item_id,
        input_mapping: object_or_empty(obj, "input_mapping")?,
        condition,
        on_failure,
        timeout_override,
        target_mode,
        target_filter: object_or_empty(obj, "target_filter")?,
        ui_position: object_or_empty(obj, "ui_position")?,
    })
}

fn parse_edges(val: Option<&Value>) -> Result<Vec<(usize, usize)>, ApiError> {
    let Some(v) = val else { return Ok(Vec::new()) };
    if v.is_null() {
        return Ok(Vec::new());
    }
    let arr = v.as_array().ok_or_else(|| ApiError::bad_request("edges must be a list of [source, target] pairs"))?;
    let mut edges = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let pair = item.as_array().filter(|p| p.len() == 2).ok_or_else(|| ApiError::bad_request(format!("Edge {} must be [source, target]", i + 1)))?;
        let from = pair[0]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| ApiError::bad_request(format!("Edge {} source must be a non-negative integer", i + 1)))?;
        let to = pair[1]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| ApiError::bad_request(format!("Edge {} target must be a non-negative integer", i + 1)))?;
        edges.push((from, to));
    }
    Ok(edges)
}

fn flow_exists(c: &Connection, id: i64) -> Result<bool, ApiError> {
    c.query_row("SELECT EXISTS (SELECT 1 FROM flows WHERE id = ?1)", [id], |r| r.get(0)).map_err(|e| ApiError::internal(e.into()))
}

async fn list_flows(State(state): State<Arc<AppState>>, Query(q): Query<ListFlowsQuery>) -> Result<Json<Vec<FlowListEntry>>, ApiError> {
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let rows = state
        .with_db(move |c| {
            let list = flows::list(c, project_id)?;
            let mut out = Vec::with_capacity(list.len());
            for flow in list {
                let ad_domain_name = flows::ad_domain_name(c, &flow)?;
                let step_count: i64 = c.query_row("SELECT COUNT(*) FROM flow_steps WHERE flow_id = ?1", [flow.id], |r| r.get(0))?;
                let latest_run = c
                    .query_row(
                        "SELECT * FROM flow_executions WHERE flow_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                        [flow.id],
                        FlowExecution::from_row,
                    )
                    .optional()?;
                out.push(FlowListEntry { flow, ad_domain_name, step_count, latest_run });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(rows))
}

async fn create_flow(State(state): State<Arc<AppState>>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let obj = parse_json_object(&body)?;
    let project_id = match obj.get("project_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| ApiError::bad_request("project_id must be an integer"))?),
    };
    let fields = Value::Object(obj);
    let id = run_flow_db(&state, move |c| flows::create(c, project_id, &fields).map_err(map_flow_err)).await?;
    Ok(Json(json!({ "id": id })))
}

async fn get_flow(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<FlowDetail>, ApiError> {
    let detail = run_flow_db(&state, move |c| {
        let full = flows::get(c, id).map_err(map_flow_err)?;
        let ad_domain_name = flows::ad_domain_name(c, &full.flow).map_err(ApiError::internal)?;
        let steps = full.steps.into_iter().map(|(step, item)| FlowStepPair { step, item }).collect();
        Ok(FlowDetail { flow: full.flow, ad_domain_name, steps })
    })
    .await?;
    Ok(Json(detail))
}

async fn update_flow(State(state): State<Arc<AppState>>, Path(id): Path<i64>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let fields = Value::Object(parse_json_object(&body)?);
    let flow = run_flow_db(&state, move |c| {
        flows::update(c, id, &fields).map_err(map_flow_err)?;
        let full = flows::get(c, id).map_err(map_flow_err)?;
        Ok(full.flow)
    })
    .await?;
    Ok(Json(json!({ "flow": flow })))
}

async fn save_graph(State(state): State<Arc<AppState>>, Path(id): Path<i64>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let obj = parse_json_object(&body)?;
    let raw_steps = obj
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("steps must be a list"))?;
    let mut steps = Vec::with_capacity(raw_steps.len());
    for (i, raw) in raw_steps.iter().enumerate() {
        steps.push(parse_step_input(raw, i)?);
    }
    let edges = parse_edges(obj.get("edges"))?;
    let depth = flows::depths(steps.len(), &edges).map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    if depth.iter().any(Option::is_none) {
        return Err(ApiError::bad_request("Connections form a cycle. Remove one before saving."));
    }
    run_flow_db(&state, move |c| {
        if !flow_exists(c, id)? {
            return Err(ApiError::not_found("Flow not found"));
        }
        flows::save(c, id, &steps, &edges).map_err(map_flow_err)
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_flow(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    run_flow_db(&state, move |c| flows::delete(c, id).map_err(map_flow_err)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn bulk_delete_flows(State(state): State<Arc<AppState>>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let req: BulkDeleteBody = parse_json(&body)?;
    let (deleted, failed) = state
        .with_db(move |c| {
            let mut deleted = 0usize;
            let mut failed = 0usize;
            for id in req.ids {
                match flows::delete(c, id) {
                    Ok(()) => deleted += 1,
                    Err(_) => failed += 1,
                }
            }
            Ok((deleted, failed))
        })
        .await?;
    Ok(Json(json!({ "deleted": deleted, "failed": failed })))
}

async fn import_templates(State(state): State<Arc<AppState>>, Path(project_id): Path<i64>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let req: ImportTemplatesBody = parse_json(&body)?;
    let created_ids = run_flow_db(&state, move |c| {
        let mut created = Vec::with_capacity(req.flow_ids.len());
        for flow_id in req.flow_ids {
            created.push(flows::clone_into_project(c, flow_id, project_id, req.ad_domain_id).map_err(map_flow_err)?);
        }
        Ok(created)
    })
    .await?;
    Ok(Json(json!({ "created_ids": created_ids })))
}

async fn export_flows(State(state): State<Arc<AppState>>, Query(q): Query<ExportFlowsQuery>) -> Result<axum::response::Response, ApiError> {
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let flow_id = parse_opt_i64("flow_id", q.flow_id.as_deref())?;
    let bytes = state
        .with_db(move |c| {
            let val = flows::export_flows(c, project_id, flow_id)?;
            Ok(serde_json::to_vec_pretty(&val)?)
        })
        .await?;
    let filename = match (flow_id, project_id) {
        (Some(fid), _) => format!("flow_{fid}.json"),
        (None, Some(pid)) => format!("project_{pid}_flows.json"),
        (None, None) => "flows_library.json".to_string(),
    };
    Ok(attachment(&filename, "application/json", bytes))
}

async fn import_flows(State(state): State<Arc<AppState>>, Query(q): Query<ImportFlowsQuery>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let ad_domain_id = parse_opt_i64("ad_domain_id", q.ad_domain_id.as_deref())?;
    let data: Value = parse_json(&body)?;
    let report = run_flow_db(&state, move |c| flows::import_file(c, project_id, ad_domain_id, &data).map_err(map_flow_err)).await?;
    Ok(Json(json!({ "count": report.count, "warnings": report.warnings })))
}

async fn start_flow(State(state): State<Arc<AppState>>, Path(id): Path<i64>, body: Bytes) -> Result<Json<Value>, ApiError> {
    let obj = if body.is_empty() { Map::new() } else { parse_json_object(&body)? };
    let variables = match obj.get("variables") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(ApiError::bad_request("variables must be an object")),
    };
    let target = match obj.get("target") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| ApiError::bad_request("target must be text"))?.to_string()),
    };
    let targets = match obj.get("targets") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| v.as_str().map(String::from).ok_or_else(|| ApiError::bad_request("targets must be a list of strings")))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(ApiError::bad_request("targets must be a list of strings")),
    };
    let host_id = match obj.get("host_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| ApiError::bad_request("host_id must be an integer"))?),
    };
    let start = FlowStart { variables, target, targets, host_id };
    let run_id = engine::start(&state.engine, id, start).await.map_err(map_flow_err)?;
    Ok(Json(json!({ "flow_execution_id": run_id })))
}

async fn list_runs(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Vec<FlowExecution>>, ApiError> {
    let runs = run_flow_db(&state, move |c| {
        if !flow_exists(c, id)? {
            return Err(ApiError::not_found("Flow not found"));
        }
        engine::list_runs(c, id).map_err(ApiError::internal)
    })
    .await?;
    Ok(Json(runs))
}

async fn get_run(State(state): State<Arc<AppState>>, Path(run_id): Path<String>) -> Result<Json<FlowRunView>, ApiError> {
    let view = run_flow_db(&state, move |c| {
        let rs = engine::run_status(c, &run_id).map_err(map_flow_err)?;
        let full = flows::get(c, rs.run.flow_id).map_err(map_flow_err)?;
        let host_id = rs.run.host_id;
        let mut steps = Vec::with_capacity(full.steps.len());
        for ((step, item), status) in full.steps.into_iter().zip(rs.steps) {
            let fallback_execution_id = if status.execution_id.is_none() {
                c.query_row(
                    "SELECT id FROM executions WHERE item_id = ?1 AND deleted_at IS NULL AND (?2 IS NULL OR host_id = ?2)
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                    params![item.id, host_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| ApiError::internal(e.into()))?
            } else {
                None
            };
            steps.push(FlowRunStepView {
                step,
                item,
                status: StepStatusJson::from(status),
                fallback_execution_id,
            });
        }
        Ok(FlowRunView { run: rs.run, flow: full.flow, steps })
    })
    .await?;
    Ok(Json(view))
}

async fn pause_run(State(state): State<Arc<AppState>>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let engine = Arc::clone(&state.engine);
    tokio::task::spawn_blocking(move || engine::pause(&engine, &run_id))
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!("pause task failed: {e}")))?
        .map_err(map_flow_err)?;
    Ok(Json(json!({ "ok": true })))
}

async fn resume_run(State(state): State<Arc<AppState>>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    engine::resume(&state.engine, &run_id).await.map_err(map_flow_err)?;
    Ok(Json(json!({ "ok": true })))
}

async fn cancel_run(State(state): State<Arc<AppState>>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let engine = Arc::clone(&state.engine);
    tokio::task::spawn_blocking(move || engine::cancel(&engine, &run_id))
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!("cancel task failed: {e}")))?
        .map_err(map_flow_err)?;
    Ok(Json(json!({ "ok": true })))
}
