//! Project CRUD, counts, exports. Owned by Task 3.

use crate::db::Paths;
use crate::model::{Project, ProjectStatus};
use anyhow::{Context, Result, bail};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const SCOPE_KEYS: [&str; 5] = ["ips", "hostnames", "fqdns", "cidrs", "exclusions"];

pub struct NewProject {
    pub name: String,
    pub description: Option<String>,
    /// Object with any of the five scope keys; missing keys are stored as empty lists.
    pub scope: Value,
    pub status: ProjectStatus,
}

pub struct ProjectSummary {
    pub project: Project,
    /// Live hosts, excluded ones included.
    pub host_count: i64,
    /// Percent of non-trashed items with a completed, exit 0 run; 1 decimal, 0 when no items.
    pub progress: f64,
    pub item_count: i64,
    pub done_count: i64,
}

/// Folder name for a project name: non `[A-Za-z0-9_-]` becomes `_`, runs collapse, ends trimmed.
pub fn folder_name(name: &str) -> String {
    let mut s = String::new();
    for ch in name.chars() {
        let ch = if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' };
        if ch != '_' || !s.ends_with('_') {
            s.push(ch);
        }
    }
    match s.trim_matches('_') {
        "" => "unnamed_project".into(),
        t => t.into(),
    }
}

/// The stored project folder, unless missing, empty or holding an unexpanded `$`; else derived from the name.
pub fn resolve_path(p: &Project, base: &Path) -> PathBuf {
    match p.extra_data.get("project_path").and_then(Value::as_str) {
        Some(s) if !s.is_empty() && !s.contains('$') => PathBuf::from(s),
        _ => base.join(folder_name(&p.name)),
    }
}

fn check_name(name: &str) -> Result<&str> {
    match name.chars().count() {
        1..=255 => Ok(name),
        n => bail!("project name must be 1 to 255 characters, got {n}"),
    }
}

/// Always the five scope keys, each a list of strings.
fn normalize_scope(scope: &Value) -> Value {
    let mut out = Map::new();
    for key in SCOPE_KEYS {
        let items: Vec<Value> = scope
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|v| v.is_string()).cloned().collect())
            .unwrap_or_default();
        out.insert(key.into(), Value::Array(items));
    }
    Value::Object(out)
}

/// `with_deleted`: Python's path and export endpoints still resolve a soft-deleted project.
fn load(c: &Connection, id: i64, with_deleted: bool) -> Result<Project> {
    let sql = if with_deleted {
        "SELECT * FROM projects WHERE id = ?1"
    } else {
        "SELECT * FROM projects WHERE id = ?1 AND deleted_at IS NULL"
    };
    c.query_row(sql, [id], Project::from_row).optional()?.context("Project not found")
}

/// Inserts the row, then creates the folder. A folder that cannot be created is logged, not fatal.
/// Two projects whose names sanitize alike get distinct folders: the later one gets `-<id>` (F21).
pub fn create(c: &Connection, paths: &Paths, p: &NewProject) -> Result<i64> {
    check_name(&p.name)?;
    c.execute(
        "INSERT INTO projects (name, description, scope, status) VALUES (?1, ?2, ?3, ?4)",
        params![p.name, p.description, normalize_scope(&p.scope).to_string(), p.status],
    )?;
    let id = c.last_insert_rowid();
    let mut folder = paths.projects.join(folder_name(&p.name));
    if folder.exists() {
        folder = paths.projects.join(format!("{}-{id}", folder_name(&p.name)));
    }
    c.execute(
        "UPDATE projects SET extra_data = ?1 WHERE id = ?2",
        params![json!({"project_path": folder.to_string_lossy()}).to_string(), id],
    )?;
    if let Err(e) = std::fs::create_dir_all(&folder) {
        eprintln!("Failed to create project directory {}: {e}", folder.display());
    }
    Ok(id)
}

const SUMMARY_SQL: &str = "
    SELECT p.*,
      (SELECT COUNT(*) FROM hosts h WHERE h.project_id = p.id AND h.deleted_at IS NULL) AS host_count,
      (SELECT COUNT(*) FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
        WHERE g.project_id = p.id AND i.is_trashed = 0) AS item_count,
      (SELECT COUNT(*) FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
        WHERE g.project_id = p.id AND i.is_trashed = 0 AND EXISTS (
          SELECT 1 FROM executions e WHERE e.item_id = i.id AND e.deleted_at IS NULL
            AND e.status = 'completed' AND e.exit_code = 0)) AS done_count
    FROM projects p WHERE p.deleted_at IS NULL";

fn summary_from_row(r: &rusqlite::Row) -> rusqlite::Result<ProjectSummary> {
    let (item_count, done_count): (i64, i64) = (r.get("item_count")?, r.get("done_count")?);
    Ok(ProjectSummary {
        project: Project::from_row(r)?,
        host_count: r.get("host_count")?,
        progress: progress(done_count, item_count),
        item_count,
        done_count,
    })
}

/// done / total * 100 rounded to 1 decimal like Python's `round` (formatting rounds the exact value half to even).
fn progress(done: i64, total: i64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    format!("{:.1}", done as f64 / total as f64 * 100.0).parse().unwrap_or(0.0)
}

/// Filters of [`list_filtered`]; an empty `search` counts as no filter, like Python's truthiness check.
#[derive(Debug, Clone, Default)]
pub struct ProjectFilter {
    pub status: Option<ProjectStatus>,
    /// Case-insensitive substring of the name; `%`, `_` and `\` match literally.
    pub search: Option<String>,
}

/// Live projects only, newest first, no cap (F27); id breaks created_at ties (F25).
pub fn list(c: &Connection) -> Result<Vec<ProjectSummary>> {
    list_filtered(c, &ProjectFilter::default())
}

/// [`list`] narrowed by status and by a name search (Python `list_projects`).
pub fn list_filtered(c: &Connection, f: &ProjectFilter) -> Result<Vec<ProjectSummary>> {
    let mut sql = SUMMARY_SQL.to_string();
    let mut args: Vec<Sql> = vec![];
    if let Some(status) = f.status {
        args.push(Sql::Text(status.as_str().into()));
        sql.push_str(&format!(" AND p.status = ?{}", args.len()));
    }
    if let Some(search) = f.search.as_deref().filter(|s| !s.is_empty()) {
        let escaped = search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        args.push(Sql::Text(format!("%{escaped}%")));
        sql.push_str(&format!(" AND p.name LIKE ?{} ESCAPE '\\'", args.len()));
    }
    sql.push_str(" ORDER BY p.created_at DESC, p.id DESC");
    let mut stmt = c.prepare(&sql)?;
    Ok(stmt.query_map(rusqlite::params_from_iter(args), summary_from_row)?.collect::<rusqlite::Result<_>>()?)
}

/// Stored SMB credentials as `{username, password, domain}`; missing keys read as "" (Python
/// `get_smb_credentials`, which also resolves a soft-deleted project).
pub fn smb_credentials(c: &Connection, id: i64) -> Result<Value> {
    let project = load(c, id, true)?;
    let stored = project.extra_data.get("smb_credentials");
    let field = |k: &str| stored.and_then(|s| s.get(k)).cloned().unwrap_or_else(|| json!(""));
    Ok(json!({"username": field("username"), "password": field("password"), "domain": field("domain")}))
}

/// Replaces `extra_data.smb_credentials` with the three fields of `creds` (missing ones become ""),
/// keeping the other extra_data keys (Python `save_smb_credentials`).
pub fn set_smb_credentials(c: &Connection, id: i64, creds: &Value) -> Result<()> {
    let mut extra = load(c, id, true)?.extra_data.as_object().cloned().unwrap_or_default();
    let field = |k: &str| creds.get(k).cloned().unwrap_or_else(|| json!(""));
    extra.insert("smb_credentials".into(), json!({"username": field("username"), "password": field("password"), "domain": field("domain")}));
    c.execute("UPDATE projects SET extra_data = ?1 WHERE id = ?2", params![Value::Object(extra).to_string(), id])?;
    Ok(())
}

/// One live project with its counts.
pub fn summary(c: &Connection, id: i64) -> Result<ProjectSummary> {
    c.query_row(&format!("{SUMMARY_SQL} AND p.id = ?1"), [id], summary_from_row)
        .optional()?
        .context("Project not found")
}

pub fn get(c: &Connection, id: i64) -> Result<Project> {
    load(c, id, false)
}

/// Applies the keys present in `patch`. Null `name`/`scope`/`status`/`extra_data` is ignored;
/// null `description`/`start_date`/`end_date` clears; `scope` is replaced whole;
/// `extra_data` is merged into the existing object. Unknown keys are ignored.
pub fn update(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    let current = get(c, id)?;
    let patch = patch.as_object().context("patch must be an object")?;
    let (mut cols, mut vals): (Vec<&str>, Vec<Sql>) = (vec![], vec![]);
    for (key, v) in patch {
        let (col, val) = match (key.as_str(), v) {
            ("name" | "scope" | "status" | "extra_data", Value::Null) => continue,
            (k @ ("description" | "start_date" | "end_date"), Value::Null) => (k, Sql::Null),
            ("name", v) => ("name", Sql::Text(check_name(string(v, "name")?)?.into())),
            (k @ ("description" | "start_date" | "end_date"), v) => (k, Sql::Text(string(v, k)?.into())),
            ("scope", v) => ("scope", Sql::Text(normalize_scope(v).to_string())),
            ("status", v) => ("status", Sql::Text(string(v, "status")?.parse::<ProjectStatus>()?.as_str().into())),
            ("extra_data", v) => {
                let Value::Object(new) = v else { bail!("extra_data must be an object") };
                let mut merged = current.extra_data.as_object().cloned().unwrap_or_default();
                merged.extend(new.clone());
                ("extra_data", Sql::Text(Value::Object(merged).to_string()))
            }
            _ => continue,
        };
        cols.push(col);
        vals.push(val);
    }
    if cols.is_empty() {
        return Ok(());
    }
    let sets: Vec<String> = cols.iter().enumerate().map(|(i, col)| format!("{col} = ?{}", i + 1)).collect();
    vals.push(Sql::Integer(id));
    let sql = format!("UPDATE projects SET {} WHERE id = ?{}", sets.join(", "), vals.len());
    c.execute(&sql, rusqlite::params_from_iter(vals))?;
    Ok(())
}

fn string<'a>(v: &'a Value, field: &str) -> Result<&'a str> {
    v.as_str().with_context(|| format!("{field} must be a string"))
}

pub fn rename(c: &Connection, id: i64, name: &str) -> Result<()> {
    update(c, id, &json!({ "name": name }))
}

/// Soft delete: sets `deleted_at`. Children and the folder stay.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    let n = c.execute(
        "UPDATE projects SET deleted_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = ?1 AND deleted_at IS NULL",
        [id],
    )?;
    if n == 0 {
        bail!("Project not found");
    }
    Ok(())
}

/// The project folder (see `resolve_path`). Falls back to `$PROJECTS_BASE_PATH` or `~/Pentests` when none is stored.
pub fn project_path(c: &Connection, id: i64) -> Result<PathBuf> {
    Ok(resolve_path(&load(c, id, true)?, &Paths::from_env().projects))
}

/// Writes `<project>/scope/targets.txt` (sorted unique IPs of live, non-excluded hosts, one per line).
/// `host_ids` restricts the selection; `Some(&[])` selects nothing, which is an error like no IPs at all.
/// Returns the success message with count and path.
pub fn export_ips(c: &Connection, id: i64, host_ids: Option<&[i64]>) -> Result<String> {
    let dir = project_path(c, id)?.join("scope");
    let mut stmt = c.prepare(
        "SELECT id, ip_address FROM hosts
         WHERE project_id = ?1 AND ip_address IS NOT NULL AND ip_address <> ''
           AND deleted_at IS NULL AND excluded = 0",
    )?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut ips = BTreeSet::new();
    for row in rows {
        let (host_id, ip) = row?;
        if host_ids.is_none_or(|ids| ids.contains(&host_id)) {
            ips.insert(ip);
        }
    }
    if ips.is_empty() {
        bail!("No in-scope hosts with an IP to export");
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let file = dir.join("targets.txt");
    let text: String = ips.iter().map(|ip| format!("{ip}\n")).collect();
    std::fs::write(&file, text).with_context(|| format!("write {}", file.display()))?;
    let n = ips.len();
    Ok(format!("Exported {n} IP{} to {}", if n == 1 { "" } else { "s" }, file.display()))
}

/// Writes `<project>/services/<name>_open_hosts.txt` and `_open_ports.txt` for every open, named
/// service on live, non-excluded hosts with an IP. Returns "Exported N services to <dir>".
pub fn export_services(c: &Connection, id: i64) -> Result<String> {
    let dir = project_path(c, id)?.join("services");
    let mut stmt = c.prepare(
        "SELECT s.name, s.port, h.ip_address FROM services s JOIN hosts h ON h.id = s.host_id
         WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND h.excluded = 0
           AND h.ip_address IS NOT NULL AND h.ip_address <> ''
           AND s.state = 'open' AND s.name IS NOT NULL AND s.name <> ''",
    )?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
    let mut services: BTreeMap<String, (BTreeSet<String>, BTreeSet<i64>)> = BTreeMap::new();
    for row in rows {
        let (name, port, ip) = row?;
        let entry = services.entry(name.trim().to_lowercase()).or_default();
        entry.0.insert(ip);
        entry.1.insert(port);
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    for (name, (ips, ports)) in &services {
        let safe: String = name.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_')).collect();
        let hosts: String = ips.iter().map(|ip| format!("{ip}\n")).collect();
        let ports: Vec<String> = ports.iter().map(i64::to_string).collect();
        for (file, text) in [(format!("{safe}_open_hosts.txt"), hosts), (format!("{safe}_open_ports.txt"), ports.join(","))] {
            std::fs::write(dir.join(&file), text).with_context(|| format!("write {file}"))?;
        }
    }
    Ok(format!("Exported {} services to {}", services.len(), dir.display()))
}
