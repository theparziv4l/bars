//! API router aggregator plus shared UI appearance and running-ids endpoints.

pub mod checklists;
pub mod executions;
pub mod flows;
pub mod hosts;
pub mod misc;
pub mod projects;

use crate::web::state::{ApiError, AppState};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub theme: String,
    pub zoom: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { theme: "system".to_string(), zoom: 1.0 }
    }
}

pub fn look_file(data: &Path) -> PathBuf {
    data.join("ui.txt")
}

/// Format matching `ui::shell::look_line`: `"<dark|light|system> <zoom:.2>"`.
pub fn look_line(theme: &str, zoom: f32) -> Option<String> {
    if !matches!(theme, "dark" | "light" | "system") || !zoom.is_finite() {
        return None;
    }
    Some(format!("{theme} {:.2}", zoom.clamp(0.5, 3.0)))
}

/// Parser matching `ui::shell::parse_look`.
pub fn parse_look(s: &str) -> Option<Look> {
    let mut it = s.split_whitespace();
    let theme = match it.next()? {
        t @ ("dark" | "light" | "system") => t.to_string(),
        _ => return None,
    };
    let zoom: f32 = it.next()?.parse().ok()?;
    zoom.is_finite().then_some(Look { theme, zoom: zoom.clamp(0.5, 3.0) })
}

async fn get_look(State(state): State<Arc<AppState>>) -> Json<Look> {
    let path = look_file(&state.paths.data);
    let look = std::fs::read_to_string(path).ok().as_deref().and_then(parse_look).unwrap_or_default();
    Json(look)
}

async fn put_look(State(state): State<Arc<AppState>>, Json(body): Json<Look>) -> Result<Json<Value>, ApiError> {
    let line = look_line(&body.theme, body.zoom)
        .ok_or_else(|| ApiError::bad_request("theme must be dark|light|system and zoom must be finite"))?;
    let path = look_file(&state.paths.data);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ApiError::internal(e.into()))?;
    }
    std::fs::write(path, line).map_err(|e| ApiError::internal(e.into()))?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_running(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({ "execution_ids": state.engine.running_ids() }))
}

pub fn api_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/ui/look", get(get_look).put(put_look))
        .route("/api/running", get(get_running))
        .merge(projects::router())
        .merge(hosts::router())
        .merge(checklists::router())
        .merge(executions::router())
        .merge(flows::router())
        .merge(misc::router())
}
