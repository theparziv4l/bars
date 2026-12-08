//! Hosts and discovery assets/shares queries. Owned by Task 6.
//!
//! Port of `api/hosts.py` (plus host tags and filter options from `api/projects.py`
//! and the share list from `api/files.py`). Every lookup sees live hosts only (F24),
//! every list has an explicit ORDER BY with an id tiebreak (F25) and IPs sort
//! numerically (F22). Nothing here sends events; callers do that after the commit.

use crate::model::{DiscoveredFile, Host, Service, ip_sort_key};
use anyhow::{Result, bail};
use rusqlite::{Connection, params, params_from_iter, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

/// A live host already owns this ip in the project (Python: 409 "A host with IP address X ...").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateIp(pub String);

impl std::fmt::Display for DuplicateIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "A host with IP address {} already exists in this project", self.0)
    }
}

impl std::error::Error for DuplicateIp {}

/// List filters. Empty strings count as "no filter", like Python's truthiness checks.
#[derive(Debug, Clone, Default)]
pub struct HostFilter {
    /// Case-insensitive substring over ip, hostname, fqdn, os_info; `%`, `_`, `\` are literal.
    pub search: Option<String>,
    pub status: Option<String>,
    /// Host has this tag. Combined with `tags` (host has ANY of them).
    pub tag: Option<String>,
    pub tags: Vec<String>,
    /// Any service on this port, any protocol and state.
    pub port: Option<i64>,
    /// Any service with this name (case-insensitive).
    pub service: Option<String>,
    /// true = out of scope only, false = in scope only, None = all.
    pub excluded: Option<bool>,
    /// "true" | "false" | "unknown"; anything else is ignored.
    pub smb_signing: Option<String>,
    /// Exact os_info.
    pub os_info: Option<String>,
    /// Exact `extra_data.domain`, case-sensitive.
    pub domain: Option<String>,
    /// host | ip_address | os_info | discovered_at | smb_signing | service_count | execution_count | file_count.
    /// Unknown value sorts by discovered_at. None = discovered_at, newest first (`desc` ignored).
    pub sort: Option<String>,
    pub desc: bool,
    pub offset: i64,
    /// 0 or negative = no cap.
    pub limit: i64,
}

/// One host with its services and counts. `file_count` counts every discovered_files
/// row (share rows included, as Python); `share_count` only the file_type='share' rows.
#[derive(Debug, Clone)]
pub struct HostRow {
    pub host: Host,
    pub services: Vec<Service>,
    pub share_count: i64,
    pub execution_count: i64,
    pub file_count: i64,
}

impl HostRow {
    /// Python `HostResponse` shape: the host columns (without `deleted_at`), `display_name`,
    /// `services` (each with `display_name`), `service_count`, `execution_count`, `file_count`;
    /// plus `share_count`. Timestamps are the stored UTC text.
    pub fn to_json(&self) -> Value {
        let mut m = match serde_json::to_value(&self.host) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        m.remove("deleted_at");
        m.insert("display_name".into(), json!(host_display_name(&self.host)));
        let services: Vec<Value> = self.services.iter().map(service_json).collect();
        m.insert("service_count".into(), json!(services.len()));
        m.insert("services".into(), Value::Array(services));
        m.insert("execution_count".into(), json!(self.execution_count));
        m.insert("file_count".into(), json!(self.file_count));
        m.insert("share_count".into(), json!(self.share_count));
        Value::Object(m)
    }
}

/// hostname, else fqdn, else ip, else "Host #id".
fn host_display_name(h: &Host) -> String {
    [&h.hostname, &h.fqdn, &h.ip_address]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("Host #{}", h.id))
}

/// `Service` columns plus `display_name` = "port/proto (name version)".
fn service_json(s: &Service) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
    let name = s.name.as_deref().filter(|n| !n.is_empty()).unwrap_or("unknown");
    let version = s.version.as_deref().filter(|n| !n.is_empty()).map(|v| format!(" {v}")).unwrap_or_default();
    v["display_name"] = json!(format!("{}/{} ({name}{version})", s.port, s.protocol));
    v
}

// ---------------------------------------------------------------- list

fn nz(o: &Option<String>) -> Option<&str> {
    o.as_deref().filter(|s| !s.is_empty())
}

/// Python `_like_escape`.
fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

const SMB_TRUE: &str = "(json_extract(hosts.extra_data, '$.smb_signing') = 1 \
    OR json_extract(hosts.extra_data, '$.smb_signing') = 'true')";
const SMB_FALSE: &str = "(json_extract(hosts.extra_data, '$.smb_signing') = 0 \
    OR lower(json_extract(hosts.extra_data, '$.smb_signing')) = 'false')";

/// SQL for one project's live hosts: `WHERE` body and its positional arguments.
struct Query {
    sql: String,
    args: Vec<Sql>,
}

impl Query {
    fn bind(&mut self, v: Sql) -> String {
        self.args.push(v);
        format!("?{}", self.args.len())
    }

    fn and(&mut self, clause: &str) {
        self.sql.push_str(" AND ");
        self.sql.push_str(clause);
    }

    fn new(project_id: i64, f: &HostFilter) -> Query {
        let mut q = Query { sql: "hosts.project_id = ?1 AND hosts.deleted_at IS NULL".into(), args: vec![Sql::Integer(project_id)] };
        if let Some(s) = nz(&f.status) {
            let p = q.bind(Sql::Text(s.into()));
            q.and(&format!("hosts.status = {p}"));
        }
        if let Some(s) = nz(&f.search) {
            let p = q.bind(Sql::Text(format!("%{}%", like_escape(s))));
            q.and(&format!(
                "(hosts.ip_address LIKE {p} ESCAPE '\\' OR hosts.hostname LIKE {p} ESCAPE '\\' \
                 OR hosts.fqdn LIKE {p} ESCAPE '\\' OR hosts.os_info LIKE {p} ESCAPE '\\')"
            ));
        }
        match nz(&f.smb_signing) {
            Some("true") => q.and(SMB_TRUE),
            Some("false") => q.and(SMB_FALSE),
            Some("unknown") => q.and("(json_extract(hosts.extra_data, '$.smb_signing') IS NULL)"),
            _ => {}
        }
        if let Some(x) = f.excluded {
            q.and(if x { "hosts.excluded = 1" } else { "hosts.excluded = 0" });
        }
        if let Some(s) = nz(&f.os_info) {
            let p = q.bind(Sql::Text(s.into()));
            q.and(&format!("hosts.os_info = {p}"));
        }
        if let Some(n) = f.port {
            let p = q.bind(Sql::Integer(n));
            q.and(&format!("EXISTS (SELECT 1 FROM services WHERE services.host_id = hosts.id AND services.port = {p})"));
        }
        if let Some(s) = nz(&f.service) {
            let p = q.bind(Sql::Text(s.into()));
            q.and(&format!(
                "EXISTS (SELECT 1 FROM services WHERE services.host_id = hosts.id AND lower(services.name) = lower({p}))"
            ));
        }
        if let Some(s) = nz(&f.domain) {
            let p = q.bind(Sql::Text(s.into()));
            q.and(&format!("json_extract(hosts.extra_data, '$.domain') = {p}"));
        }
        let tags: Vec<&str> = f.tag.iter().chain(&f.tags).map(String::as_str).filter(|t| !t.is_empty()).collect();
        if !tags.is_empty() {
            let ps: Vec<String> = tags.iter().map(|t| q.bind(Sql::Text((*t).into()))).collect();
            q.and(&format!("EXISTS (SELECT 1 FROM json_each(hosts.tags) WHERE json_each.value IN ({}))", ps.join(", ")));
        }
        q
    }
}

fn order_expr(sort: &str) -> String {
    match sort {
        "os_info" => "hosts.os_info".into(),
        "smb_signing" => format!("CASE WHEN {SMB_TRUE} THEN 2 WHEN {SMB_FALSE} THEN 1 ELSE 0 END"),
        "service_count" => "(SELECT COUNT(*) FROM services WHERE services.host_id = hosts.id)".into(),
        "execution_count" => "(SELECT COUNT(*) FROM executions WHERE executions.host_id = hosts.id)".into(),
        "file_count" => "(SELECT COUNT(*) FROM discovered_files WHERE discovered_files.host_id = hosts.id)".into(),
        _ => "hosts.discovered_at".into(),
    }
}

type IpKey = (u8, u128, String);

/// Ids of the requested page in display order, plus the filtered total.
fn page_ids(c: &Connection, project_id: i64, f: &HostFilter) -> Result<(Vec<i64>, i64)> {
    let mut q = Query::new(project_id, f);
    let total: i64 = c.query_row(
        &format!("SELECT COUNT(*) FROM hosts WHERE {}", q.sql),
        params_from_iter(q.args.iter()),
        |r| r.get(0),
    )?;
    let offset = f.offset.max(0) as usize;
    let limit = if f.limit > 0 { f.limit as usize } else { usize::MAX };

    let sort = f.sort.as_deref().filter(|s| !s.is_empty());
    if let Some(s @ ("ip_address" | "host")) = sort {
        // F22: SQLite cannot order IPs numerically, so sort the filtered keys here.
        let col = if s == "host" { "COALESCE(hosts.hostname, hosts.ip_address, '')" } else { "hosts.ip_address" };
        let mut stmt = c.prepare(&format!("SELECT hosts.id, {col} FROM hosts WHERE {}", q.sql))?;
        let mut rows: Vec<(Option<IpKey>, i64)> = stmt
            .query_map(params_from_iter(q.args.iter()), |r| {
                let key: Option<String> = r.get(1)?;
                Ok((key.filter(|k| !k.is_empty()).map(|k| ip_sort_key(&k)), r.get(0)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.sort();
        if f.desc {
            rows.reverse();
        }
        let ids = rows.into_iter().map(|(_, id)| id).skip(offset).take(limit).collect();
        return Ok((ids, total));
    }

    let dir = if sort.is_none() || f.desc { "DESC" } else { "ASC" };
    let (off, lim) = (q.bind(Sql::Integer(offset as i64)), q.bind(Sql::Integer(limit.min(i64::MAX as usize) as i64)));
    let sql = format!(
        "SELECT hosts.id FROM hosts WHERE {} ORDER BY {} {dir}, hosts.id {dir} LIMIT {lim} OFFSET {off}",
        q.sql,
        order_expr(sort.unwrap_or("discovered_at"))
    );
    let ids = c.prepare(&sql)?.query_map(params_from_iter(q.args.iter()), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok((ids, total))
}

fn load_row(c: &Connection, id: i64) -> Result<Option<HostRow>> {
    let host = c
        .prepare_cached(
            "SELECT hosts.*, \
               (SELECT COUNT(*) FROM executions WHERE executions.host_id = hosts.id) AS execution_count, \
               (SELECT COUNT(*) FROM discovered_files WHERE discovered_files.host_id = hosts.id) AS file_count, \
               (SELECT COUNT(*) FROM discovered_files WHERE discovered_files.host_id = hosts.id \
                  AND discovered_files.file_type = 'share') AS share_count \
             FROM hosts WHERE hosts.id = ?1 AND hosts.deleted_at IS NULL",
        )?
        .query_row(params![id], |r| Ok((Host::from_row(r)?, r.get("execution_count")?, r.get("file_count")?, r.get("share_count")?)));
    let (host, execution_count, file_count, share_count) = match host {
        Ok(t) => t,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let services = c
        .prepare_cached("SELECT * FROM services WHERE host_id = ?1 ORDER BY port, id")?
        .query_map(params![id], Service::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(HostRow { host, services, share_count, execution_count, file_count }))
}

/// One page of the project's live hosts, plus the total matching the filter (before paging).
pub fn list(c: &Connection, project_id: i64, f: &HostFilter) -> Result<(Vec<HostRow>, i64)> {
    let (ids, total) = page_ids(c, project_id, f)?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.extend(load_row(c, id)?);
    }
    Ok((rows, total))
}

/// A live host by id, with services and counts. Soft-deleted hosts are not found (F24).
pub fn get(c: &Connection, id: i64) -> Result<HostRow> {
    match load_row(c, id)? {
        Some(r) => Ok(r),
        None => bail!("Host not found"),
    }
}

// ---------------------------------------------------------------- create / update / delete

fn project_exists(c: &Connection, id: i64) -> Result<bool> {
    Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)", params![id], |r| r.get(0))?)
}

fn as_object(v: &Value) -> Result<&Map<String, Value>> {
    match v.as_object() {
        Some(m) => Ok(m),
        None => bail!("expected a JSON object"),
    }
}

/// String field with an optional character limit. Missing and null give None.
fn text(m: &Map<String, Value>, key: &str, max: Option<usize>) -> Result<Option<String>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if max.is_none_or(|n| s.chars().count() <= n) => Ok(Some(s.clone())),
        Some(Value::String(_)) => bail!("{key} is too long"),
        Some(_) => bail!("{key} must be a string"),
    }
}

fn object_text(m: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v @ Value::Object(_)) => Ok(Some(v.to_string())),
        Some(_) => bail!("{key} must be an object"),
    }
}

fn tags_text(m: &Map<String, Value>) -> Result<Option<String>> {
    match m.get("tags") {
        None | Some(Value::Null) => Ok(None),
        Some(v) if v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) => Ok(Some(v.to_string())),
        Some(_) => bail!("tags must be a list of strings"),
    }
}

fn flag(m: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => bail!("{key} must be a boolean"),
    }
}

fn ensure_ip_free(c: &Connection, project_id: i64, ip: Option<&str>, except: Option<i64>) -> Result<()> {
    let Some(ip) = ip.filter(|s| !s.is_empty()) else { return Ok(()) };
    let taken: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM hosts WHERE project_id = ?1 AND ip_address = ?2 \
         AND deleted_at IS NULL AND id IS NOT ?3)",
        params![project_id, ip, except],
        |r| r.get(0),
    )?;
    if taken {
        return Err(DuplicateIp(ip.into()).into());
    }
    Ok(())
}

/// Maps a unique-index violation (a race on the live ip index) to the same typed error.
fn map_unique(e: rusqlite::Error, ip: Option<&str>) -> anyhow::Error {
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    {
        return DuplicateIp(ip.unwrap_or_default().into()).into();
    }
    e.into()
}

/// Creates a host and returns its id. `fields` is a JSON object with any of ip_address (<=45),
/// hostname, fqdn, os_info (<=255), status (default "unknown"), notes, extra_data (object),
/// tags (list of strings), excluded. The ip is not validated (hostnames are allowed). A second
/// live host with the same ip in the project gives [`DuplicateIp`].
pub fn create(c: &Connection, project_id: i64, fields: &Value) -> Result<i64> {
    let m = as_object(fields)?;
    let ip = text(m, "ip_address", Some(45))?;
    let hostname = text(m, "hostname", Some(255))?;
    let fqdn = text(m, "fqdn", Some(255))?;
    let os_info = text(m, "os_info", Some(255))?;
    let status = text(m, "status", None)?.unwrap_or_else(|| "unknown".into());
    let notes = text(m, "notes", None)?;
    let extra = object_text(m, "extra_data")?.unwrap_or_else(|| "{}".into());
    let tags = tags_text(m)?.unwrap_or_else(|| "[]".into());
    let excluded = flag(m, "excluded")?.unwrap_or(false);
    if !project_exists(c, project_id)? {
        bail!("Project not found");
    }
    ensure_ip_free(c, project_id, ip.as_deref(), None)?;
    c.execute(
        "INSERT INTO hosts (project_id, ip_address, hostname, fqdn, os_info, status, notes, extra_data, tags, excluded) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![project_id, ip, hostname, fqdn, os_info, status, notes, extra, tags, excluded],
    )
    .map_err(|e| map_unique(e, ip.as_deref()))?;
    Ok(c.last_insert_rowid())
}

/// Partial update. Keys absent from `patch` are untouched. ip_address, hostname, fqdn, os_info
/// and notes may be set to null (cleared); null for status, extra_data, tags and excluded is
/// ignored. extra_data and tags replace the old value whole. A new ip that another live host in
/// the project owns gives [`DuplicateIp`]; re-sending the host's own ip is fine.
pub fn update(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    let m = as_object(patch)?;
    let Some((project_id, current_ip)) = c
        .query_row("SELECT project_id, ip_address FROM hosts WHERE id = ?1 AND deleted_at IS NULL", params![id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .ok()
    else {
        bail!("Host not found");
    };

    let mut sets: Vec<(&str, Sql)> = Vec::new();
    for (key, max) in [("ip_address", Some(45)), ("hostname", Some(255)), ("fqdn", Some(255)), ("os_info", Some(255)), ("notes", None)] {
        if m.contains_key(key) {
            let v = text(m, key, max)?;
            sets.push((key, v.map_or(Sql::Null, Sql::Text)));
        }
    }
    if let Some(s) = text(m, "status", None)? {
        sets.push(("status", Sql::Text(s)));
    }
    if let Some(s) = object_text(m, "extra_data")? {
        sets.push(("extra_data", Sql::Text(s)));
    }
    if let Some(s) = tags_text(m)? {
        sets.push(("tags", Sql::Text(s)));
    }
    if let Some(b) = flag(m, "excluded")? {
        sets.push(("excluded", Sql::Integer(b as i64)));
    }

    let new_ip = text(m, "ip_address", Some(45))?;
    if new_ip != current_ip {
        ensure_ip_free(c, project_id, new_ip.as_deref(), Some(id))?;
    }
    if sets.is_empty() {
        return Ok(());
    }
    let assigns: Vec<String> = sets.iter().enumerate().map(|(i, (k, _))| format!("{k} = ?{}", i + 1)).collect();
    let sql = format!("UPDATE hosts SET {} WHERE id = ?{}", assigns.join(", "), sets.len() + 1);
    let args = sets.into_iter().map(|(_, v)| v).chain([Sql::Integer(id)]);
    c.execute(&sql, params_from_iter(args)).map_err(|e| map_unique(e, new_ip.as_deref()))?;
    Ok(())
}

/// Hard delete. Services, discovered files and host-scoped variables cascade; executions,
/// findings and evidence keep their rows with the host unlinked.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    if c.execute("DELETE FROM hosts WHERE id = ?1 AND deleted_at IS NULL", params![id])? == 0 {
        bail!("Host not found");
    }
    Ok(())
}

/// Marks the live hosts among `ids` in or out of scope (any project). Returns how many were
/// updated; "No matching hosts" when none of them is live.
pub fn set_excluded(c: &Connection, ids: &[i64], excluded: bool) -> Result<usize> {
    if ids.is_empty() {
        bail!("host_ids must not be empty");
    }
    let n = c.execute(
        "UPDATE hosts SET excluded = ?1 WHERE deleted_at IS NULL AND id IN (SELECT value FROM json_each(?2))",
        params![excluded, serde_json::to_string(ids)?],
    )?;
    if n == 0 {
        bail!("No matching hosts");
    }
    Ok(n)
}

/// Adds a service by hand and returns its id. `fields`: port 0..=65535 (required), protocol
/// tcp|udp (default tcp), name (<=100), version, product (<=255), state (default "open"), banner,
/// ssl, extra_data. No duplicate check on (host, port, protocol), as Python.
pub fn add_service(c: &Connection, host_id: i64, fields: &Value) -> Result<i64> {
    let m = as_object(fields)?;
    let port = match m.get("port").and_then(Value::as_i64) {
        Some(p) if (0..=65535).contains(&p) => p,
        _ => bail!("port must be an integer from 0 to 65535"),
    };
    let protocol = text(m, "protocol", None)?.unwrap_or_else(|| "tcp".into());
    if protocol != "tcp" && protocol != "udp" {
        bail!("protocol must be tcp or udp");
    }
    let name = text(m, "name", Some(100))?;
    let version = text(m, "version", Some(255))?;
    let product = text(m, "product", Some(255))?;
    let state = text(m, "state", None)?.unwrap_or_else(|| "open".into());
    let banner = text(m, "banner", None)?;
    let ssl = flag(m, "ssl")?.unwrap_or(false);
    let extra = object_text(m, "extra_data")?.unwrap_or_else(|| "{}".into());
    if !c.query_row("SELECT EXISTS (SELECT 1 FROM hosts WHERE id = ?1 AND deleted_at IS NULL)", params![host_id], |r| r.get::<_, bool>(0))? {
        bail!("Host not found");
    }
    c.execute(
        "INSERT INTO services (host_id, port, protocol, name, version, product, state, banner, ssl, extra_data) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![host_id, port, protocol, name, version, product, state, banner, ssl, extra],
    )?;
    Ok(c.last_insert_rowid())
}

/// ip, hostname and fqdn of the project's live excluded hosts: every name a target could use.
/// Sorted and de-duplicated; empty for an unknown project.
pub fn excluded_targets(c: &Connection, project_id: i64) -> Result<Vec<String>> {
    let mut stmt = c.prepare(
        "SELECT ip_address, hostname, fqdn FROM hosts \
         WHERE project_id = ?1 AND excluded = 1 AND deleted_at IS NULL",
    )?;
    let mut out = BTreeSet::new();
    for row in stmt.query_map(params![project_id], |r| Ok([r.get::<_, Option<String>>(0)?, r.get(1)?, r.get(2)?]))? {
        out.extend(row?.into_iter().flatten().filter(|s| !s.is_empty()));
    }
    Ok(out.into_iter().collect())
}

// ---------------------------------------------------------------- timeline, tags, filter options

/// Newest-first runs of a host, `limit` 1..=500. Array of
/// `{id, item_id, status, version, started_at, completed_at}` (no output columns).
pub fn timeline(c: &Connection, host_id: i64, limit: i64) -> Result<Value> {
    if !(1..=500).contains(&limit) {
        bail!("limit must be between 1 and 500");
    }
    if !c.query_row("SELECT EXISTS (SELECT 1 FROM hosts WHERE id = ?1 AND deleted_at IS NULL)", params![host_id], |r| r.get::<_, bool>(0))? {
        bail!("Host not found");
    }
    let rows = c
        .prepare(
            "SELECT id, item_id, status, version, started_at, completed_at FROM executions \
             WHERE host_id = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?
        .query_map(params![host_id, limit], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "item_id": r.get::<_, i64>(1)?, "status": r.get::<_, String>(2)?,
                "version": r.get::<_, i64>(3)?, "started_at": r.get::<_, Option<String>>(4)?,
                "completed_at": r.get::<_, Option<String>>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<Value>>>()?;
    Ok(Value::Array(rows))
}

fn require_project(c: &Connection, project_id: i64) -> Result<()> {
    if project_exists(c, project_id)? { Ok(()) } else { bail!("Project not found") }
}

/// Sorted union of the tags of the project's live hosts.
pub fn project_tags(c: &Connection, project_id: i64) -> Result<Vec<String>> {
    require_project(c, project_id)?;
    let mut stmt = c.prepare("SELECT tags FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL")?;
    let mut out = BTreeSet::new();
    for row in stmt.query_map(params![project_id], |r| r.get::<_, String>(0))? {
        if let Ok(Value::Array(a)) = serde_json::from_str(&row?) {
            out.extend(a.into_iter().filter_map(|t| t.as_str().map(String::from)));
        }
    }
    Ok(out.into_iter().collect())
}

/// `{os_values, smb_signing_values, domain_values}`: sorted distinct values over live hosts.
/// smb values come from "false", "true", "unknown" (anything not true or false is unknown).
pub fn filter_options(c: &Connection, project_id: i64) -> Result<Value> {
    require_project(c, project_id)?;
    let distinct = |sql: &str| -> Result<Vec<String>> {
        let mut stmt = c.prepare(sql)?;
        let set: BTreeSet<String> = stmt
            .query_map(params![project_id], |r| r.get::<_, Option<Sql>>(0))?
            .filter_map(|v| match v {
                Ok(Some(Sql::Text(s))) if !s.is_empty() => Some(Ok(s)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<rusqlite::Result<_>>()?;
        Ok(set.into_iter().collect())
    };
    let os = distinct("SELECT DISTINCT os_info FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL")?;
    let smb = distinct(&format!(
        "SELECT DISTINCT CASE WHEN {t} THEN 'true' WHEN {f} THEN 'false' ELSE 'unknown' END FROM hosts \
         WHERE project_id = ?1 AND deleted_at IS NULL",
        t = SMB_TRUE,
        f = SMB_FALSE
    ))?;
    let domains = distinct(
        "SELECT DISTINCT json_extract(extra_data, '$.domain') FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL",
    )?;
    Ok(json!({ "os_values": os, "smb_signing_values": smb, "domain_values": domains }))
}

// ---------------------------------------------------------------- discovery assets and shares

/// Discovery assets view of a project: the filtered, sorted, paged host list as
/// `{"items": [HostRow::to_json()...], "total": n, "page": p, "per_page": limit}`.
///
/// Each item has the Python `HostResponse` fields: `id`, `project_id`, `ip_address`, `hostname`,
/// `fqdn`, `os_info`, `status`, `notes`, `extra_data` (object), `tags` (array), `excluded`,
/// `discovered_at`, `updated_at`, `display_name`, `services` (array of `id`, `host_id`, `port`,
/// `protocol`, `name`, `version`, `product`, `state`, `banner`, `ssl`, `extra_data`,
/// `discovered_at`, `display_name`), `service_count`, `execution_count`, `file_count`, and
/// additionally `share_count`. `page` is derived from `offset / limit` (1 when unpaged).
pub fn assets(c: &Connection, project_id: i64, f: &HostFilter) -> Result<Value> {
    let (rows, total) = list(c, project_id, f)?;
    let page = if f.limit > 0 { f.offset.max(0) / f.limit + 1 } else { 1 };
    Ok(json!({
        "items": rows.iter().map(HostRow::to_json).collect::<Vec<_>>(),
        "total": total,
        "page": page,
        "per_page": f.limit,
    }))
}

/// Discovered shares of a live host (Python `list_shares`): `{"shares": [...]}`.
///
/// With share rows (file_type 'share', ordered by id) each entry is `{id, name, access_level,
/// type, comment, is_readable, is_writable, file_count, discovered_at}`: `access_level` and
/// `type` come from the row's permissions (defaults "unknown" and "smb"), `comment` from
/// extra_data (default ""), `file_count` counts the host's non-share rows of that share.
/// With no share rows, falls back to the distinct share names of any rows (sorted) as
/// `{name, access_level: "unknown", type: "smb"}`. A missing or soft-deleted host gives an
/// empty list.
pub fn shares(c: &Connection, host_id: i64) -> Result<Value> {
    let live: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM hosts WHERE id = ?1 AND deleted_at IS NULL)", params![host_id], |r| r.get(0))?;
    if !live {
        return Ok(json!({ "shares": [] }));
    }
    let rows: Vec<DiscoveredFile> = c
        .prepare("SELECT * FROM discovered_files WHERE host_id = ?1 AND file_type = 'share' ORDER BY id")?
        .query_map(params![host_id], DiscoveredFile::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    if rows.is_empty() {
        let names = c
            .prepare("SELECT DISTINCT share_name FROM discovered_files WHERE host_id = ?1 ORDER BY share_name")?
            .query_map(params![host_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let shares: Vec<Value> = names.into_iter().map(|n| json!({ "name": n, "access_level": "unknown", "type": "smb" })).collect();
        return Ok(json!({ "shares": shares }));
    }
    let counts: HashMap<String, i64> = c
        .prepare("SELECT share_name, COUNT(*) FROM discovered_files WHERE host_id = ?1 AND file_type != 'share' GROUP BY share_name")?
        .query_map(params![host_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let str_of = |v: &Value, k: &str, default: &str| v.get(k).and_then(Value::as_str).unwrap_or(default).to_string();
    let shares: Vec<Value> = rows
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.share_name,
                "access_level": str_of(&s.permissions, "access_level", "unknown"),
                "type": str_of(&s.permissions, "share_type", "smb"),
                "comment": str_of(&s.extra_data, "comment", ""),
                "is_readable": s.is_readable,
                "is_writable": s.is_writable,
                "file_count": counts.get(&s.share_name).copied().unwrap_or(0),
                "discovered_at": s.discovered_at,
            })
        })
        .collect();
    Ok(json!({ "shares": shares }))
}
