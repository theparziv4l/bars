//! WebSocket live event stream with 16 ms / 256-line Output batching and 25 s keepalive pings.

use crate::events::Event;
use crate::web::auth;
use crate::web::state::{ApiError, AppState};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

const BATCH_WINDOW: Duration = Duration::from_millis(16);
const BATCH_MAX_LINES: usize = 256;
const PING_INTERVAL: Duration = Duration::from_secs(25);

#[derive(Serialize)]
struct OutputItem {
    execution_id: i64,
    stderr: bool,
    text: String,
}

fn push_output(pending: &mut Vec<OutputItem>, pending_lines: &mut usize, execution_id: i64, stderr: bool, line: &str) {
    if let Some(last) = pending.last_mut()
        && last.execution_id == execution_id
        && last.stderr == stderr
    {
        last.text.push_str(line);
        if !line.ends_with('\n') {
            last.text.push('\n');
        }
    } else {
        let mut text = String::with_capacity(line.len() + 1);
        text.push_str(line);
        if !line.ends_with('\n') {
            text.push('\n');
        }
        pending.push(OutputItem { execution_id, stderr, text });
    }
    *pending_lines += 1;
}

async fn flush_batch(
    socket: &mut WebSocket,
    pending: &mut Vec<OutputItem>,
    pending_lines: &mut usize,
    flush_at: &mut Option<Instant>,
) -> bool {
    *flush_at = None;
    *pending_lines = 0;
    if pending.is_empty() {
        return true;
    }
    let payload = json!({ "type": "output_batch", "items": &*pending }).to_string();
    pending.clear();
    socket.send(Message::Text(payload.into())).await.is_ok()
}

/// `GET /ws`: verifies Origin and authentication before upgrading.
pub async fn handler(State(state): State<Arc<AppState>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !auth::origin_matches_host(&headers) {
        return ApiError::forbidden("origin does not match host").into_response();
    }
    if !auth::is_authenticated(&state, &headers) {
        return ApiError::unauthorized("authentication required").into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let hello = json!({ "type": "hello", "running_ids": state.engine.running_ids() }).to_string();
    if socket.send(Message::Text(hello.into())).await.is_err() {
        return;
    }
    let mut sub = state.bus.subscribe();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.tick().await; // skip immediate tick
    let mut pending: Vec<OutputItem> = Vec::new();
    let mut pending_lines = 0usize;
    let mut flush_at: Option<Instant> = None;

    loop {
        tokio::select! {
            msg = sub.recv() => {
                match msg {
                    Ok(Event::Output { execution_id, stderr, line }) => {
                        push_output(&mut pending, &mut pending_lines, execution_id, stderr, &line);
                        if flush_at.is_none() {
                            flush_at = Some(Instant::now() + BATCH_WINDOW);
                        }
                        if pending_lines >= BATCH_MAX_LINES
                            && !flush_batch(&mut socket, &mut pending, &mut pending_lines, &mut flush_at).await
                        {
                            break;
                        }
                    }
                    Ok(ev) => {
                        if !flush_batch(&mut socket, &mut pending, &mut pending_lines, &mut flush_at).await {
                            break;
                        }
                        if let Ok(json_str) = serde_json::to_string(&ev)
                            && socket.send(Message::Text(json_str.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if !flush_batch(&mut socket, &mut pending, &mut pending_lines, &mut flush_at).await {
                            break;
                        }
                        if socket.send(Message::Text(r#"{"type":"resync"}"#.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            () = async {
                match flush_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                if !flush_batch(&mut socket, &mut pending, &mut pending_lines, &mut flush_at).await {
                    break;
                }
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}
