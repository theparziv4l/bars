//! Embedded static frontend asset serving with pre-gzipped sibling support and SPA fallback.

use crate::web::state::ApiError;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use include_dir::{Dir, include_dir};

static DIST: Dir<'_> = include_dir!("$OUT_DIR/web_dist");

fn mime_for(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("map") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|part| {
            let mut it = part.split(';');
            let enc = it.next().map(str::trim).unwrap_or("");
            if !enc.eq_ignore_ascii_case("gzip") {
                return false;
            }
            for param in it {
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                    && v.trim().parse::<f32>().is_ok_and(|q| q <= 0.0)
                {
                    return false;
                }
            }
            true
        })
}

fn serve_file(path: &str, headers: &HeaderMap) -> Option<Response> {
    let raw_file = DIST.get_file(path)?;
    let mime = mime_for(path);
    let gz_path = format!("{path}.gz");
    let (bytes, gzipped) = if accepts_gzip(headers)
        && let Some(gz) = DIST.get_file(&gz_path)
    {
        (gz.contents(), true)
    } else {
        (raw_file.contents(), false)
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if gzipped {
        resp.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        resp.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if path.starts_with("assets/") {
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    } else if mime.starts_with("text/html") {
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    Some(resp)
}

/// Static file + SPA fallback handler. Unknown `/api/*` and `/ws` paths return JSON 404.
pub async fn fallback(uri: Uri, headers: HeaderMap) -> Response {
    let req_path = uri.path();
    if req_path == "/api" || req_path.starts_with("/api/") || req_path == "/ws" {
        return ApiError::not_found(format!("not found: {req_path}")).into_response();
    }
    let rel = req_path.trim_start_matches('/');
    if !rel.is_empty()
        && let Some(resp) = serve_file(rel, &headers)
    {
        return resp;
    }
    serve_file("index.html", &headers).unwrap_or_else(|| ApiError::not_found("frontend assets missing").into_response())
}
