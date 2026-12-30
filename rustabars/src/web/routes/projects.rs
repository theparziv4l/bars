//! Projects, project export/import, script scans, SMB credentials, AD domains, and DNS routes.

use crate::ad_domains;
use crate::dns_resolve;
use crate::events::Event;
use crate::model::ProjectStatus;
use crate::project_io;
use crate::project_setup;
use crate::projects::{self, NewProject, ProjectFilter, ProjectSummary};
use crate::script_scanner;
use crate::variables;
use crate::web::state::{ApiError, AppState, attachment};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post, put};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const IMPORT_BODY_LIMIT: usize = 100 * 1024 * 1024;

pub fn router() -> Router<Arc<AppState>> {
    let import_route = Router::new()
        .route("/api/projects/import", post(import_project))
        .layer(DefaultBodyLimit::max(IMPORT_BODY_LIMIT));

    Router::new()
        .route("/api/projects", get(list_projects).post(create_project))
        .merge(import_route)
        .route("/api/projects/{id}", get(get_project).put(update_project).delete(delete_project))
        .route("/api/projects/{id}/export", get(export_project))
        .route("/api/projects/{id}/export-services", post(export_services))
        .route("/api/projects/{id}/export-ips", post(export_ips))
        .route("/api/projects/{id}/script-scan", post(script_scan))
        .route("/api/projects/{id}/smb-credentials", get(get_smb_credentials).put(put_smb_credentials))
        .route("/api/projects/{id}/ad-domains", get(list_ad_domains).post(create_ad_domain))
        .route("/api/projects/{id}/dns-servers", put(put_dns_servers))
        .route("/api/ad-domains/{id}", put(update_ad_domain).delete(delete_ad_domain))
        .route("/api/ad-domains/{id}/resolve", post(resolve_ad_domain))
}

async fn db_call<F, T>(state: &AppState, f: F) -> Result<T, ApiError>
where
    F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
    T: Send + 'static,
{
    state.with_db(move |conn| Ok(f(conn))).await?
}

fn summary_json(s: &ProjectSummary) -> Value {
    json!({
        "project": s.project,
        "host_count": s.host_count,
        "progress": s.progress,
        "item_count": s.item_count,
        "done_count": s.done_count,
    })
}

fn is_not_found(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("not found")
}

fn map_domain_err(err: anyhow::Error) -> ApiError {
    if err.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some()) {
        return ApiError::internal(err);
    }
    if is_not_found(&err) {
        return ApiError::not_found(format!("{err:#}"));
    }
    ApiError::bad_request(format!("{err:#}"))
}

fn map_import_err(err: anyhow::Error) -> ApiError {
    let msg = format!("{err:#}");
    if msg.starts_with("Finish or stop the ") {
        return ApiError::conflict(msg);
    }
    if err.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some()) {
        return ApiError::internal(err);
    }
    ApiError::bad_request(msg)
}

fn parse_optional_json<T: for<'de> Deserialize<'de> + Default>(bytes: &[u8]) -> Result<T, ApiError> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(bytes).map_err(|e| ApiError::bad_request(format!("invalid JSON body: {e}")))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    search: Option<String>,
}

async fn list_projects(State(state): State<Arc<AppState>>, Query(q): Query<ListQuery>) -> Result<Json<Value>, ApiError> {
    let status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.parse::<ProjectStatus>().map_err(|e| ApiError::bad_request(e.to_string()))?),
        None => None,
    };
    let search = q.search.filter(|s| !s.is_empty());
    let filter = ProjectFilter { status, search };
    let items = db_call(&state, move |conn| {
        let rows = projects::list_filtered(conn, &filter).map_err(ApiError::internal)?;
        Ok(rows.iter().map(summary_json).collect::<Vec<_>>())
    })
    .await?;
    Ok(Json(Value::Array(items)))
}

#[derive(Deserialize)]
struct CreateProjectBody {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    domains: Option<Vec<String>>,
    #[serde(default)]
    dns_servers: Option<String>,
}

async fn create_project(State(state): State<Arc<AppState>>, Json(body): Json<CreateProjectBody>) -> Result<Json<Value>, ApiError> {
    let name = body.name.trim().to_string();
    let len = name.chars().count();
    if len == 0 || len > 255 {
        return Err(ApiError::bad_request(format!("project name must be 1 to 255 characters, got {len}")));
    }
    let servers = match body.dns_servers.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => dns_resolve::parse_servers(text).map_err(|e| ApiError::bad_request(e.to_string()))?,
        None => Vec::new(),
    };
    let mut domains: Vec<String> = Vec::new();
    for raw in body.domains.unwrap_or_default() {
        let d = raw.trim().to_string();
        if !d.is_empty() && !domains.contains(&d) {
            domains.push(d);
        }
    }
    let domain_vals: Vec<Value> = domains.into_iter().map(|d| json!({ "name": d })).collect();
    let new_project = NewProject {
        name,
        description: Some(body.description.unwrap_or_default()),
        scope: json!({ "ips": [], "cidrs": [], "fqdns": [] }),
        status: ProjectStatus::Planning,
    };
    let paths = state.paths.clone();

    let (id, summary, dns_results) = db_call(&state, move |conn| {
        let id = project_setup::create_project(conn, &paths, &new_project, &domain_vals).map_err(map_domain_err)?;
        let mut dns_results = Vec::new();
        if !servers.is_empty() {
            dns_resolve::set_project_servers(conn, id, &servers).map_err(ApiError::internal)?;
            let lines = dns_resolve::resolve_project(conn, id, &dns_resolve::SYSTEM).map_err(ApiError::internal)?;
            dns_results = lines
                .into_iter()
                .map(|r| match r {
                    Ok(message) => json!({ "ok": true, "message": message }),
                    Err(message) => json!({ "ok": false, "message": message }),
                })
                .collect();
        }
        let summary = projects::summary(conn, id).map_err(ApiError::internal)?;
        Ok((id, summary_json(&summary), dns_results))
    })
    .await?;

    Ok(Json(json!({
        "id": id,
        "summary": summary,
        "dns_results": dns_results,
    })))
}

async fn get_project(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let (summary, dns_servers) = db_call(&state, move |conn| {
        let s = projects::summary(conn, id).map_err(map_domain_err)?;
        let servers = dns_resolve::project_servers(conn, id).map_err(ApiError::internal)?;
        Ok((summary_json(&s), servers))
    })
    .await?;
    Ok(Json(json!({
        "summary": summary,
        "dns_servers": dns_servers,
    })))
}

async fn update_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !patch.is_object() {
        return Err(ApiError::bad_request("request body must be a JSON object"));
    }
    let summary = db_call(&state, move |conn| {
        projects::update(conn, id, &patch).map_err(map_domain_err)?;
        let s = projects::summary(conn, id).map_err(map_domain_err)?;
        Ok(summary_json(&s))
    })
    .await?;
    Ok(Json(json!({ "summary": summary })))
}

async fn delete_project(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    db_call(&state, move |conn| projects::delete(conn, id).map_err(map_domain_err)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn export_project(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (filename, bytes) = db_call(&state, move |conn| {
        let proj = projects::get(conn, id).map_err(map_domain_err)?;
        let date: String = conn
            .query_row("SELECT strftime('%Y-%m-%d', 'now')", [], |r| r.get(0))
            .map_err(|e| ApiError::internal(e.into()))?;
        let doc = project_io::export(conn, id).map_err(map_domain_err)?;
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| ApiError::internal(e.into()))?;
        let filename = project_io::default_file_name(&proj.name, &date);
        Ok((filename, bytes))
    })
    .await?;
    Ok(attachment(&filename, "application/json", bytes))
}

async fn import_project(State(state): State<Arc<AppState>>, Json(doc): Json<Value>) -> Result<Json<Value>, ApiError> {
    let running = state.engine.running_ids();
    if !running.is_empty() {
        let n = running.len();
        let s = if n == 1 { "" } else { "s" };
        return Err(ApiError::conflict(format!("Finish or stop the {n} running command{s} before importing a project")));
    }
    let paths = state.paths.clone();
    let report = db_call(&state, move |conn| project_io::import(conn, &paths, &doc).map_err(map_import_err)).await?;
    Ok(Json(json!({
        "project_id": report.project_id,
        "project_name": report.project_name,
        "warnings": report.warnings,
    })))
}

async fn export_services(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let message = db_call(&state, move |conn| projects::export_services(conn, id).map_err(map_domain_err)).await?;
    Ok(Json(json!({ "message": message })))
}

#[derive(Default, Deserialize)]
struct ExportIpsBody {
    host_ids: Option<Vec<i64>>,
}

async fn export_ips(State(state): State<Arc<AppState>>, Path(id): Path<i64>, bytes: Bytes) -> Result<Json<Value>, ApiError> {
    let body: ExportIpsBody = parse_optional_json(&bytes)?;
    let message = db_call(&state, move |conn| {
        projects::export_ips(conn, id, body.host_ids.as_deref()).map_err(map_domain_err)
    })
    .await?;
    Ok(Json(json!({ "message": message })))
}

#[derive(Default, Deserialize)]
struct ScriptScanBody {
    #[serde(default)]
    host_ids: Vec<i64>,
    #[serde(default)]
    extra_args: String,
}

async fn script_scan(State(state): State<Arc<AppState>>, Path(id): Path<i64>, bytes: Bytes) -> Result<Json<Value>, ApiError> {
    let body: ScriptScanBody = parse_optional_json(&bytes)?;
    let res = db_call(&state, move |conn| {
        projects::get(conn, id).map_err(map_domain_err)?;
        script_scanner::generate_service_scans(conn, id, &body.host_ids, &body.extra_args).map_err(map_domain_err)
    })
    .await?;
    Ok(Json(json!({
        "group_id": res.group_id,
        "item_ids": res.item_ids,
        "skipped": res.skipped_services,
    })))
}

async fn get_smb_credentials(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let creds = db_call(&state, move |conn| projects::smb_credentials(conn, id).map_err(map_domain_err)).await?;
    Ok(Json(creds))
}

async fn put_smb_credentials(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !body.is_object() {
        return Err(ApiError::bad_request("request body must be a JSON object"));
    }
    db_call(&state, move |conn| projects::set_smb_credentials(conn, id, &body).map_err(map_domain_err)).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_ad_domains(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let (dns_servers, domains) = db_call(&state, move |conn| {
        projects::get(conn, id).map_err(map_domain_err)?;
        let servers = dns_resolve::project_servers(conn, id).map_err(ApiError::internal)?;
        let list = ad_domains::list(conn, id).map_err(ApiError::internal)?;
        let mut out = Vec::with_capacity(list.len());
        for d in list {
            let vars = variables::list_in_domain(conn, id, d.id).map_err(ApiError::internal)?;
            out.push(json!({ "domain": d, "variables": vars }));
        }
        Ok((servers, out))
    })
    .await?;
    Ok(Json(json!({
        "dns_servers": dns_servers,
        "domains": domains,
    })))
}

#[derive(Deserialize)]
struct CreateAdDomainBody {
    name: String,
    #[serde(default)]
    netbios_name: Option<String>,
    #[serde(default)]
    dc_ip: Option<String>,
    #[serde(default)]
    dc_fqdn: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    trust_type: Option<String>,
    #[serde(default)]
    parent_domain_id: Option<i64>,
    #[serde(default)]
    auto_import: bool,
}

async fn create_ad_domain(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
    Json(body): Json<CreateAdDomainBody>,
) -> Result<Json<Value>, ApiError> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let opt = |v: Option<String>| match v {
        Some(s) if !s.trim().is_empty() => Value::String(s),
        _ => Value::Null,
    };
    let fields = json!({
        "name": name,
        "netbios_name": opt(body.netbios_name),
        "dc_ip": opt(body.dc_ip),
        "dc_fqdn": opt(body.dc_fqdn),
        "description": opt(body.description),
        "trust_type": opt(body.trust_type),
        "parent_domain_id": body.parent_domain_id,
    });
    let auto_import = body.auto_import;

    let (id, domain) = db_call(&state, move |conn| {
        let id = ad_domains::create(conn, project_id, &fields).map_err(map_domain_err)?;
        if auto_import
            && let Err(e) = project_setup::auto_import_for_domain(conn, project_id, id)
        {
            eprintln!("Domain defaults import failed for domain {id}: {e:#}");
        }
        let domain = ad_domains::get(conn, id).map_err(ApiError::internal)?;
        Ok((id, domain))
    })
    .await?;

    Ok(Json(json!({ "id": id, "domain": domain })))
}

async fn update_ad_domain(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !patch.is_object() {
        return Err(ApiError::bad_request("request body must be a JSON object"));
    }
    let domain = db_call(&state, move |conn| {
        ad_domains::update(conn, id, &patch).map_err(map_domain_err)?;
        ad_domains::get(conn, id).map_err(map_domain_err)
    })
    .await?;
    Ok(Json(json!({ "domain": domain })))
}

async fn delete_ad_domain(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    db_call(&state, move |conn| ad_domains::delete(conn, id).map_err(map_domain_err)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DnsServersBody {
    text: String,
}

async fn put_dns_servers(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<DnsServersBody>,
) -> Result<Json<Value>, ApiError> {
    let servers = dns_resolve::parse_servers(&body.text).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let saved = db_call(&state, move |conn| {
        projects::get(conn, id).map_err(map_domain_err)?;
        dns_resolve::set_project_servers(conn, id, &servers).map_err(ApiError::internal)?;
        Ok(servers)
    })
    .await?;
    Ok(Json(json!({ "servers": saved })))
}

async fn resolve_ad_domain(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let (domain, servers) = db_call(&state, move |conn| {
        let domain = ad_domains::get(conn, id).map_err(map_domain_err)?;
        let servers = dns_resolve::project_servers(conn, domain.project_id).map_err(ApiError::internal)?;
        Ok((domain, servers))
    })
    .await?;

    let lookup_name = domain.name.clone();
    let r = tokio::task::spawn_blocking(move || dns_resolve::lookup(&lookup_name, &servers, &dns_resolve::SYSTEM))
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!("dns lookup task failed: {e}")))?;

    let mut updated_keys: Vec<String> = Vec::new();
    if let Ok(info) = r.as_ref().cloned() {
        let apply_name = domain.name.clone();
        updated_keys = db_call(&state, move |conn| {
            dns_resolve::apply(conn, id, &info).map_err(ApiError::internal)?;
            Ok(dns_resolve::variable_values(&apply_name, &info)
                .into_iter()
                .map(|(k, _)| k.to_string())
                .collect())
        })
        .await?;
    }

    let (ok, summary) = match dns_resolve::summary(&domain.name, &r) {
        Ok(s) => (true, s),
        Err(e) => (false, e),
    };
    let updated = !updated_keys.is_empty();
    for key in updated_keys {
        let _ = state.bus.send(Event::VariableUpdated { project_id: domain.project_id, key });
    }
    Ok(Json(json!({
        "ok": ok,
        "summary": summary,
        "updated": updated,
    })))
}
