//! Checklist groups, items, template import, JSON export/import, and regex tester routes.

use crate::checklists::{self, CompletionStats, ItemView};
use crate::db;
use crate::events::Event;
use crate::model::ExecStatus;
use crate::web::state::{ApiError, AppState, attachment};
use anyhow::Result;
use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use regex::RegexBuilder;
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;

fn map_err(err: anyhow::Error) -> ApiError {
    let msg = format!("{err:#}");
    if msg == "Group not found" || msg == "Item not found" {
        ApiError::not_found(msg)
    } else if msg.starts_with("Invalid ") || msg.starts_with("Expected ") || msg.starts_with("Group ") {
        ApiError::bad_request(msg)
    } else {
        ApiError::internal(err)
    }
}

async fn db_call<F, T>(state: &AppState, f: F) -> Result<T, ApiError>
where
    F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    state.with_db(move |c| Ok(f(c))).await?.map_err(map_err)
}

fn parse_opt_i64(name: &str, raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(v) => v.parse::<i64>().map(Some).map_err(|_| ApiError::bad_request(format!("invalid {name}"))),
    }
}

fn stats_json(s: CompletionStats) -> Value {
    json!({
        "total": s.total,
        "completed": s.completed,
        "percentage": s.percentage,
    })
}

pub fn item_view_json(v: &ItemView) -> Value {
    json!({
        "item": v.item,
        "last_status": v.last_status,
        "last_execution_id": v.last_execution_id,
        "last_at": v.last_at,
        "execution_count": v.execution_count,
        "has_successful": v.has_successful,
    })
}

/// Newest batch parent of each item in the project, matching `src/ui/project.rs::batch_progress`.
fn batch_progress(c: &Connection, pid: i64) -> Result<HashMap<i64, Value>> {
    let mut st = c.prepare(
        "SELECT p.id, p.item_id, p.status,
                COALESCE(CAST(json_extract(p.variables_used, '$.target_count') AS INTEGER), 0),
                (SELECT COUNT(*) FROM executions k WHERE k.deleted_at IS NULL
                   AND json_extract(k.variables_used, '$.parent_execution_id') = p.id AND k.status NOT IN ('pending', 'running')),
                (SELECT COUNT(*) FROM executions k WHERE k.deleted_at IS NULL
                   AND json_extract(k.variables_used, '$.parent_execution_id') = p.id AND k.status = 'completed')
         FROM executions p
         JOIN checklist_items i ON i.id = p.item_id
         JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id = ?1 AND p.deleted_at IS NULL
           AND json_extract(p.variables_used, '$.is_batch_parent') = 1
           AND p.id = (SELECT MAX(q.id) FROM executions q WHERE q.item_id = p.item_id AND q.deleted_at IS NULL
                         AND json_extract(q.variables_used, '$.is_batch_parent') = 1)
           AND NOT EXISTS (SELECT 1 FROM executions n WHERE n.item_id = p.item_id AND n.deleted_at IS NULL AND n.id > p.id
                             AND COALESCE(json_extract(n.variables_used, '$.parent_execution_id'), 0) <> p.id)",
    )?;
    let rows = st.query_map([pid], |r| {
        let status: ExecStatus = r.get(2)?;
        Ok((
            r.get::<_, i64>(1)?,
            json!({
                "execution_id": r.get::<_, i64>(0)?,
                "status": status,
                "total": r.get::<_, i64>(3)?,
                "completed": r.get::<_, i64>(4)?,
                "successful": r.get::<_, i64>(5)?,
            }),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Deserialize)]
struct ListGroupsQuery {
    project_id: Option<String>,
}

async fn list_groups(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListGroupsQuery>,
) -> Result<Json<Value>, ApiError> {
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let out = db_call(&state, move |c| {
        let all_batch = match project_id {
            Some(pid) => batch_progress(c, pid)?,
            None => HashMap::new(),
        };
        let mut out = Vec::new();
        for (group, items) in checklists::list_groups(c, project_id)? {
            let ad_domain_name = checklists::ad_domain_name(c, group.ad_domain_id)?;
            let stats = checklists::completion_stats(&items);
            let mut bp = Map::new();
            if project_id.is_some() {
                for v in &items {
                    if let Some(info) = all_batch.get(&v.item.id) {
                        bp.insert(v.item.id.to_string(), info.clone());
                    }
                }
            }
            let items_json: Vec<Value> = items.iter().map(item_view_json).collect();
            out.push(json!({
                "group": group,
                "ad_domain_name": ad_domain_name,
                "stats": stats_json(stats),
                "items": items_json,
                "batch_progress": bp,
            }));
        }
        Ok(Value::Array(out))
    })
    .await?;
    Ok(Json(out))
}

async fn get_group(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let out = db_call(&state, move |c| {
        let group = checklists::get_group(c, id)?;
        let ad_domain_name = checklists::ad_domain_name(c, group.ad_domain_id)?;
        let items = checklists::list_items(c, id)?;
        let stats = checklists::completion_stats(&items);
        let items_json: Vec<Value> = items.iter().map(item_view_json).collect();
        Ok(json!({
            "group": group,
            "ad_domain_name": ad_domain_name,
            "stats": stats_json(stats),
            "items": items_json,
        }))
    })
    .await?;
    Ok(Json(out))
}

async fn create_group(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let obj = body.as_object().ok_or_else(|| ApiError::bad_request("Expected a JSON object"))?;
    let project_id = match obj.get("project_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| ApiError::bad_request("Invalid project_id: expected an integer"))?),
    };
    let ad_domain_id = match obj.get("ad_domain_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| ApiError::bad_request("Invalid ad_domain_id: expected an integer"))?),
    };
    let id = db_call(&state, move |c| {
        db::atomic(c, "web_create_group", || {
            let gid = checklists::create_group(c, project_id, &body)?;
            if project_id.is_some()
                && let Some(did) = ad_domain_id
            {
                c.execute("UPDATE checklist_groups SET ad_domain_id = ?1 WHERE id = ?2", params![did, gid])?;
            }
            Ok(gid)
        })
    })
    .await?;
    Ok(Json(json!({ "id": id })))
}

async fn update_group(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let group = db_call(&state, move |c| {
        checklists::update_group(c, id, &patch)?;
        checklists::get_group(c, id)
    })
    .await?;
    Ok(Json(json!({ "group": group })))
}

#[derive(Deserialize, Default)]
struct DeleteQuery {
    #[serde(default)]
    hard: bool,
}

async fn delete_group(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<DeleteQuery>,
) -> Result<Json<Value>, ApiError> {
    db_call(&state, move |c| checklists::delete_group(c, id, q.hard)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct BulkDeleteBody {
    ids: Vec<i64>,
    #[serde(default)]
    hard: bool,
}

async fn bulk_delete_groups(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkDeleteBody>,
) -> Result<Json<Value>, ApiError> {
    let deleted = db_call(&state, move |c| checklists::bulk_delete(c, &body.ids, body.hard)).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct ImportTemplatesBody {
    template_group_ids: Vec<i64>,
    ad_domain_id: Option<i64>,
}

async fn import_templates(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    Json(body): Json<ImportTemplatesBody>,
) -> Result<Json<Value>, ApiError> {
    let created_ids = db_call(&state, move |c| {
        checklists::import_templates(c, project_id, &body.template_group_ids, body.ad_domain_id)
    })
    .await?;
    Ok(Json(json!({ "created_ids": created_ids })))
}

#[derive(Deserialize)]
struct ExportQuery {
    group_id: Option<String>,
    project_id: Option<String>,
}

async fn export_checklists(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let group_id = parse_opt_i64("group_id", q.group_id.as_deref())?;
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let (filename, bytes) = db_call(&state, move |c| {
        let ids = match group_id {
            Some(gid) => vec![gid],
            None => checklists::export_group_ids(c, project_id)?,
        };
        let doc = checklists::export_checklists(c, &ids)?;
        let filename = checklists::export_filename(c)?;
        let bytes = serde_json::to_vec_pretty(&doc)?;
        Ok((filename, bytes))
    })
    .await?;
    Ok(attachment(&filename, "application/json", bytes))
}

#[derive(Deserialize)]
struct ImportQuery {
    project_id: Option<String>,
    ad_domain_id: Option<String>,
}

async fn import_checklists(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ImportQuery>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let project_id = parse_opt_i64("project_id", q.project_id.as_deref())?;
    let ad_domain_id = parse_opt_i64("ad_domain_id", q.ad_domain_id.as_deref())?;
    let created_ids = db_call(&state, move |c| {
        checklists::import_checklists_into_domain(c, project_id, ad_domain_id, &body)
    })
    .await?;
    Ok(Json(json!({ "created_ids": created_ids })))
}

async fn create_item(
    State(state): State<Arc<AppState>>,
    Path(group_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let id = db_call(&state, move |c| checklists::create_item(c, group_id, &body)).await?;
    Ok(Json(json!({ "id": id })))
}

async fn get_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let out = db_call(&state, move |c| Ok(item_view_json(&checklists::get_item(c, id)?))).await?;
    Ok(Json(out))
}

async fn update_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let item = db_call(&state, move |c| {
        checklists::update_item(c, id, &patch)?;
        Ok(checklists::get_item(c, id)?.item)
    })
    .await?;
    let _ = state.bus.send(Event::ItemUpdated { item_id: id });
    Ok(Json(json!({ "item": item })))
}

async fn delete_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<DeleteQuery>,
) -> Result<Json<Value>, ApiError> {
    db_call(&state, move |c| checklists::delete_item(c, id, q.hard)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn bulk_delete_items(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkDeleteBody>,
) -> Result<Json<Value>, ApiError> {
    let deleted = db_call(&state, move |c| checklists::bulk_delete_items(c, &body.ids, body.hard)).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct RegexTestBody {
    patterns: HashMap<String, String>,
    sample: String,
}

async fn regex_test(Json(body): Json<RegexTestBody>) -> Json<Value> {
    let mut matches = Map::new();
    let mut notices = Map::new();
    let mut errors = Map::new();

    for (key, raw) in &body.patterns {
        if raw.starts_with("cmd:") {
            notices.insert(key.clone(), json!("[Command testing requires running the command]"));
            continue;
        }
        let re = match RegexBuilder::new(raw).case_insensitive(true).multi_line(true).build() {
            Ok(re) => re,
            Err(e) => {
                errors.insert(key.clone(), json!(e.to_string()));
                continue;
            }
        };
        if body.sample.is_empty() {
            continue;
        }
        let hits: Vec<Value> = re
            .captures_iter(&body.sample)
            .map(|c| {
                let m = if c.len() > 1 { c.get(1) } else { c.get(0) };
                json!(m.map_or("", |m| m.as_str()))
            })
            .collect();
        if !hits.is_empty() {
            matches.insert(key.clone(), Value::Array(hits));
        }
    }

    Json(json!({
        "matches": matches,
        "notices": notices,
        "errors": errors,
    }))
}

const IMPORT_BODY_LIMIT: usize = 100 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/checklists/groups", get(list_groups).post(create_group))
        .route("/api/checklists/groups/bulk-delete", post(bulk_delete_groups))
        .route("/api/checklists/groups/{id}", get(get_group).put(update_group).delete(delete_group))
        .route("/api/checklists/groups/{id}/items", post(create_item))
        .route("/api/projects/{id}/checklists/import-templates", post(import_templates))
        .route("/api/checklists/export", get(export_checklists))
        .route(
            "/api/checklists/import",
            post(import_checklists).layer(DefaultBodyLimit::max(IMPORT_BODY_LIMIT)),
        )
        .route("/api/checklists/items/bulk-delete", post(bulk_delete_items))
        .route("/api/checklists/items/{id}", get(get_item).put(update_item).delete(delete_item))
        .route("/api/checklists/regex-test", post(regex_test))
}
