//! Token/session authentication and Origin == Host CSRF/CSWSH checks.

use crate::web::state::{ApiError, AppState};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

pub const SESSION_COOKIE: &str = "rustabars_session";
const FAILED_LOGIN_DELAY: Duration = Duration::from_millis(200);

/// Constant-time string equality check.
pub fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for raw in headers.get_all(header::COOKIE) {
        let Ok(s) = raw.to_str() else { continue };
        for part in s.split(';') {
            if let Some((k, v)) = part.trim().split_once('=')
                && k.trim() == name
            {
                return Some(v.trim());
            }
        }
    }
    None
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, tok) = raw.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| tok.trim())
}

/// True when the request carries a valid session cookie OR valid Bearer startup token.
pub fn is_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    let cookie_ok = cookie_value(headers, SESSION_COOKIE).is_some_and(|v| eq_ct(v, &state.session_id));
    let bearer_ok = bearer_token(headers).is_some_and(|v| eq_ct(v, &state.token));
    cookie_ok || bearer_ok
}

/// When `Origin` is present, confirms its `host[:port]` authority matches the `Host` header.
/// Absent `Origin` is allowed (non-browser API clients such as curl).
pub fn origin_matches_host(headers: &HeaderMap) -> bool {
    let Some(origin_val) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin_val.to_str() else {
        return false;
    };
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()).map(str::trim).filter(|h| !h.is_empty()) else {
        return false;
    };
    let rest = match origin.split_once("://") {
        Some((scheme, r)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => r,
        _ => return false,
    };
    let authority = rest.trim_end_matches('/');
    // Reject unexpected paths, queries, fragments, or userinfo in Origin.
    if authority.contains('/') || authority.contains('?') || authority.contains('#') || authority.contains('@') {
        return false;
    }
    authority.eq_ignore_ascii_case(host)
}

/// Auth & Origin guard for `/api/*` requests.
pub async fn middleware(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path != "/api" && !path.starts_with("/api/") {
        return next.run(req).await;
    }
    if matches!(path, "/api/auth/status" | "/api/auth/login") {
        return next.run(req).await;
    }
    if matches!(*req.method(), Method::POST | Method::PUT | Method::DELETE) && !origin_matches_host(req.headers()) {
        return ApiError::forbidden("origin does not match host").into_response();
    }
    if !is_authenticated(&state, req.headers()) {
        return ApiError::unauthorized("authentication required").into_response();
    }
    next.run(req).await
}

/// `GET /api/auth/status` -> `{"authenticated": bool}`
pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<serde_json::Value> {
    Json(json!({ "authenticated": is_authenticated(&state, &headers) }))
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub token: String,
}

/// `POST /api/auth/login` -> `{"token": string}` sets `rustabars_session` cookie.
pub async fn login(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(body): Json<LoginBody>) -> Response {
    if !origin_matches_host(&headers) {
        return ApiError::forbidden("origin does not match host").into_response();
    }
    if !eq_ct(&body.token, &state.token) {
        tokio::time::sleep(FAILED_LOGIN_DELAY).await;
        return ApiError::unauthorized("invalid token").into_response();
    }
    let cookie = format!("{SESSION_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/", state.session_id);
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}

/// `POST /api/auth/logout` -> clears the session cookie.
pub async fn logout() -> Response {
    let cookie = format!("{SESSION_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    resp
}
