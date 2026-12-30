//! Execution lifecycle routes: start, bulk start, detail (with live buffer), history, cancel, delete.

use crate::events::Event;
use crate::exec::run::ExecRequest;
use crate::model::{ExecStatus, Execution};
use crate::web::state::{ApiError, AppState};
use anyhow::anyhow;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct StartReq {
    item_id: i64,
    #[serde(default)]
    host_id: Option<i64>,
    #[serde(default)]
    variables: Option<Map<String, Value>>,
    #[serde(default)]
    command_override: Option<String>,
    #[serde(default)]
    stdin: Option<String>,
    #[serde(default)]
    timeout_override: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct BulkReq {
    item_ids: Vec<i64>,
}

#[derive(Debug, Serialize)]
struct BulkStarted {
    item_id: i64,
    execution_id: i64,
}

#[derive(Debug, Serialize)]
struct BulkError {
    item_id: i64,
    error: String,
}

#[derive(Debug, Serialize)]
struct BulkResp {
    started: Vec<BulkStarted>,
    errors: Vec<BulkError>,
}

#[derive(Debug, Serialize)]
struct ExecutionDetail {
    execution: Execution,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_name: Option<String>,
}

#[derive(Debug, Serialize)]
struct HistoryRow {
    id: i64,
    version: i64,
    status: ExecStatus,
    started_at: Option<String>,
    completed_at: Option<String>,
    exit_code: Option<i64>,
    host_id: Option<i64>,
}

enum DeleteOutcome {
    Deleted(Option<i64>),
    Active,
    Missing,
}

async fn start_execution(
    State(state): State<Arc<AppState>>,
    Json(body): Json<StartReq>,
) -> Result<Json<Value>, ApiError> {
    let req = ExecRequest {
        item_id: body.item_id,
        host_id: body.host_id,
        variables: body.variables.unwrap_or_default(),
        stdin: body.stdin,
        flow_execution_id: None,
        flow_step_index: None,
        timeout_override: body.timeout_override,
        command_override: body.command_override,
    };
    let engine = Arc::clone(&state.engine);
    let execution_id = tokio::task::spawn_blocking(move || engine.start(req))
        .await
        .map_err(|e| ApiError::internal(anyhow!("execution start task failed: {e}")))?
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "execution_id": execution_id })))
}

async fn bulk_start(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkReq>,
) -> Result<Json<BulkResp>, ApiError> {
    let engine = Arc::clone(&state.engine);
    let resp = tokio::task::spawn_blocking(move || {
        let mut started = Vec::new();
        let mut errors = Vec::new();
        for item_id in body.item_ids {
            let req = ExecRequest {
                item_id,
                host_id: None,
                variables: Map::new(),
                stdin: None,
                flow_execution_id: None,
                flow_step_index: None,
                timeout_override: None,
                command_override: None,
            };
            match engine.start(req) {
                Ok(execution_id) => started.push(BulkStarted { item_id, execution_id }),
                Err(e) => errors.push(BulkError { item_id, error: format!("{e:#}") }),
            }
        }
        BulkResp { started, errors }
    })
    .await
    .map_err(|e| ApiError::internal(anyhow!("bulk start task failed: {e}")))?;
    Ok(Json(resp))
}

async fn get_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<ExecutionDetail>, ApiError> {
    let row = state
        .with_db(move |c| {
            Ok(c.query_row(
                "SELECT e.*, i.name AS item_name
                 FROM executions e
                 LEFT JOIN checklist_items i ON i.id = e.item_id
                 WHERE e.id = ?1 AND e.deleted_at IS NULL",
                [id],
                |r| Ok((Execution::from_row(r)?, r.get::<_, Option<String>>("item_name")?)),
            )
            .optional()?)
        })
        .await?;
    let Some((execution, item_name)) = row else {
        return Err(ApiError::not_found(format!("Execution {id} not found")));
    };
    let live_output = if execution.status.is_terminal() { None } else { state.live.get(id) };
    Ok(Json(ExecutionDetail { execution, live_output, item_name }))
}

async fn item_history(
    State(state): State<Arc<AppState>>,
    Path(item_id): Path<i64>,
) -> Result<Json<Vec<HistoryRow>>, ApiError> {
    let rows = state
        .with_db(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, version, status, started_at, completed_at, exit_code, host_id
                 FROM executions
                 WHERE item_id = ?1 AND deleted_at IS NULL
                 ORDER BY created_at DESC, id DESC",
            )?;
            let list = stmt
                .query_map([item_id], |r| {
                    Ok(HistoryRow {
                        id: r.get(0)?,
                        version: r.get(1)?,
                        status: r.get(2)?,
                        started_at: r.get(3)?,
                        completed_at: r.get(4)?,
                        exit_code: r.get(5)?,
                        host_id: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(list)
        })
        .await?;
    Ok(Json(rows))
}

async fn cancel_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let engine = Arc::clone(&state.engine);
    let res = tokio::task::spawn_blocking(move || engine.cancel(id))
        .await
        .map_err(|e| ApiError::internal(anyhow!("cancel task failed: {e}")))?;
    if let Err(err) = res {
        let msg = format!("{err:#}");
        if msg.contains("not running") {
            let exists = state
                .with_db(move |c| {
                    Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM executions WHERE id = ?1)", [id], |r| r.get::<_, bool>(0))?)
                })
                .await?;
            return Err(if exists {
                ApiError::conflict(msg)
            } else {
                ApiError::not_found(format!("Execution {id} not found"))
            });
        }
        return Err(ApiError::internal(err));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn cancel_batch_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let engine = Arc::clone(&state.engine);
    let res = tokio::task::spawn_blocking(move || engine.cancel_batch(id))
        .await
        .map_err(|e| ApiError::internal(anyhow!("cancel-batch task failed: {e}")))?;
    if let Err(err) = res {
        let msg = format!("{err:#}");
        if msg.contains("not found") {
            return Err(ApiError::not_found(format!("Execution {id} not found")));
        }
        return Err(ApiError::internal(err));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let outcome = state
        .with_db(move |c| {
            let item_id: Option<i64> = c
                .query_row("SELECT item_id FROM executions WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            let n = c.execute(
                "DELETE FROM executions WHERE id = ?1 AND status NOT IN ('pending', 'running')",
                [id],
            )?;
            if n == 0 {
                let exists: bool = c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM executions WHERE id = ?1)",
                    [id],
                    |r| r.get(0),
                )?;
                return Ok(if exists { DeleteOutcome::Active } else { DeleteOutcome::Missing });
            }
            Ok(DeleteOutcome::Deleted(item_id))
        })
        .await?;
    match outcome {
        DeleteOutcome::Deleted(item_id) => {
            state.live.remove(id);
            if let Some(item_id) = item_id {
                let _ = state.bus.send(Event::ItemUpdated { item_id });
            }
            Ok(Json(json!({ "ok": true })))
        }
        DeleteOutcome::Active => Err(ApiError::conflict("Cannot delete a running or pending execution")),
        DeleteOutcome::Missing => Err(ApiError::not_found(format!("Execution {id} not found"))),
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/executions", post(start_execution))
        .route("/api/executions/bulk", post(bulk_start))
        .route("/api/executions/{id}", get(get_execution).delete(delete_execution))
        .route("/api/executions/{id}/cancel", post(cancel_execution))
        .route("/api/executions/{id}/cancel-batch", post(cancel_batch_execution))
        .route("/api/items/{item_id}/executions", get(item_history))
}
