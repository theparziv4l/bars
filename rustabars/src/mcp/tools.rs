//! The MCP tools: read-only views of projects, hosts, runs and project files, plus terminal
//! screenshots saved as evidence. No tool runs a command or writes to the database.

use super::Ctx;
use super::shot::{self, Kind, Row};
use crate::model::{AdDomain, DiscoveredFile, Project, ProjectVariable, ip_sort_key};
use crate::{hosts, projects, search};
use anyhow::{Result, anyhow, bail};
use regex::{Regex, RegexBuilder};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const INSTRUCTIONS: &str = "Read-only access to Rustabars pentest data for writing reports. \
Start with list_projects, then get_project / list_hosts / list_services / list_executions. \
Read a run's output with get_execution (grep, context and line ranges keep it short) and turn \
the lines that prove a finding into an evidence image with screenshot_output (saved under the \
project's evidence/ folder). search finds text across all run outputs, files and hosts. \
To get a file onto your own machine (screenshots, tool outputs), use the download_url that \
screenshot_output and get_file_link return: `curl -fsSL -o <name> <download_url>` (no token \
needed, valid for one hour). Nothing here runs commands or changes data.";

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_VALUE_CHARS: usize = 4000;

// ---------------------------------------------------------------- tool list

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
        "annotations": {"readOnlyHint": name != "screenshot_output", "destructiveHint": false, "openWorldHint": false},
    })
}

fn filter_props(mut extra: Value) -> Value {
    let base = json!({
        "stream": {"type": "string", "enum": ["stdout", "stderr", "both"], "description": "Which output to read (default both)."},
        "grep": {"type": "string", "description": "Keep only lines containing this text (case-insensitive), or matching it when regex=true."},
        "regex": {"type": "boolean", "description": "Treat grep (and highlight) as a regular expression."},
        "invert": {"type": "boolean", "description": "Keep lines that do NOT match grep."},
        "context": {"type": "integer", "description": "Lines of context around each grep match (0-50, default 0)."},
        "from_line": {"type": "integer", "description": "First line number to consider (1-based)."},
        "to_line": {"type": "integer", "description": "Last line number to consider (inclusive)."},
        "max_lines": {"type": "integer", "description": "Most lines to return (default 400, max 5000)."},
    });
    if let (Value::Object(e), Value::Object(b)) = (&mut extra, base) {
        e.extend(b);
    }
    extra
}

pub fn list() -> Vec<Value> {
    let pid = json!({"type": "integer", "description": "Project id (from list_projects)."});
    let lim = |d: i64, m: i64| json!({"type": "integer", "description": format!("Page size (default {d}, max {m}).")});
    let off = json!({"type": "integer", "description": "Rows to skip (paging)."});
    vec![
        tool("list_projects", "All projects with status, dates, host count and checklist progress.", json!({}), &[]),
        tool(
            "get_project",
            "One project: description, status, dates, scope (ips, cidrs, hostnames, exclusions), folder path, AD domains and counts (hosts, services, runs by status, files, variables, tags).",
            json!({"project_id": pid}),
            &["project_id"],
        ),
        tool(
            "list_variables",
            "Project parameters/variables (global, per host and per AD domain): domain names, users, credentials, target lists. Values longer than 4000 chars are cut.",
            json!({"project_id": pid, "host_id": {"type": "integer"}, "ad_domain_id": {"type": "integer"},
                   "key_contains": {"type": "string", "description": "Case-insensitive substring of the key."}}),
            &["project_id"],
        ),
        tool(
            "list_hosts",
            "Hosts of a project with their services and counts. Filters: free text (ip, hostname, fqdn, os), open port, service name, tag, status, scope.",
            json!({"project_id": pid, "search": {"type": "string"}, "port": {"type": "integer"},
                   "service": {"type": "string"}, "tag": {"type": "string"}, "status": {"type": "string", "enum": ["up", "down", "unknown"]},
                   "scope": {"type": "string", "enum": ["all", "in", "out"], "description": "in = in scope only, out = excluded only (default all)."},
                   "limit": lim(200, 2000), "offset": off.clone()}),
            &["project_id"],
        ),
        tool(
            "get_host",
            "One host: details, services, SMB shares, host variables and its runs (newest first).",
            json!({"host_id": {"type": "integer"}}),
            &["host_id"],
        ),
        tool(
            "list_services",
            "Flat table of every service in a project (ip, hostname, port, protocol, state, name, product, version, ssl, banner), sorted by IP then port. Good for report tables.",
            json!({"project_id": pid, "port": {"type": "integer"},
                   "service": {"type": "string", "description": "Substring of service name or product."},
                   "include_out_of_scope": {"type": "boolean"}}),
            &["project_id"],
        ),
        tool(
            "list_checklists",
            "Checklist groups and items of a project (the test methodology) with the command template and run counts by status for each item, plus the last run.",
            json!({"project_id": pid, "include_templates": {"type": "boolean", "description": "Include the command template of each item (default true)."}}),
            &["project_id"],
        ),
        tool(
            "list_executions",
            "Runs (terminal sessions) of a project, newest first, without their output: item, group, host, status, exit code, command, times and output sizes. Use get_execution to read one.",
            json!({"project_id": pid, "host_id": {"type": "integer"},
                   "status": {"type": "string", "enum": ["pending", "running", "completed", "failed", "timeout", "cancelled"]},
                   "item": {"type": "string", "description": "Substring of checklist item or group name."},
                   "command": {"type": "string", "description": "Substring of the command."},
                   "since": {"type": "string", "description": "Only runs created at or after this UTC time, 'YYYY-MM-DD[ HH:MM:SS]'."},
                   "latest_only": {"type": "boolean", "description": "Only the newest run of each item on each host."},
                   "limit": lim(100, 1000), "offset": off.clone()}),
            &["project_id"],
        ),
        tool(
            "get_execution",
            "One run: command, status, exit code, times, host, item, variables used, parsed outputs and its terminal output (stdout/stderr) with line numbers. Filter with grep/regex/invert/context and line ranges.",
            filter_props(json!({"execution_id": {"type": "integer"}})),
            &["execution_id"],
        ),
        tool(
            "search",
            "Search a project: run commands and outputs (logs), discovered share files (files) and hosts. Plain text is a case-insensitive substring; regex=true for a regular expression.",
            json!({"project_id": pid, "query": {"type": "string"},
                   "scopes": {"type": "array", "items": {"type": "string", "enum": ["logs", "files", "hosts"]}, "description": "Default all three."},
                   "regex": {"type": "boolean"}, "limit": lim(100, 2000)}),
            &["project_id", "query"],
        ),
        tool(
            "list_files",
            "Files found on SMB shares in a project (path, size, permissions, why interesting, preview, local download path).",
            json!({"project_id": pid, "host_id": {"type": "integer"}, "share": {"type": "string"},
                   "search": {"type": "string", "description": "Substring of name or path."},
                   "interesting_only": {"type": "boolean"}, "limit": lim(200, 2000), "offset": off}),
            &["project_id"],
        ),
        tool(
            "list_project_files",
            "List a folder inside the project folder (tool outputs, scope files, downloads, evidence/). Paths are relative to the project folder.",
            json!({"project_id": pid, "path": {"type": "string", "description": "Relative folder, default the project folder itself."}}),
            &["project_id"],
        ),
        tool(
            "read_project_file",
            "Read a file inside the project folder. Text comes back with line numbers and the same filters as get_execution; PNG/JPEG/GIF/WebP images come back as images.",
            filter_props(json!({"project_id": pid, "path": {"type": "string", "description": "Path relative to the project folder."}})),
            &["project_id", "path"],
        ),
        tool(
            "screenshot_output",
            "Render a terminal screenshot (PNG) of a run's command and output, or of a project file, for use as report evidence. Uses the same filters as get_execution; highlight marks the proving lines. The image is returned and saved to <project>/evidence/ unless save=false.",
            filter_props(json!({
                "execution_id": {"type": "integer", "description": "Run to capture."},
                "project_id": {"type": "integer", "description": "With file: project whose file to capture."},
                "file": {"type": "string", "description": "With project_id: file path relative to the project folder."},
                "highlight": {"type": "string", "description": "Lines matching this (substring, or regex when regex=true) get a marker background. Defaults to the grep matches."},
                "title": {"type": "string", "description": "Window title (default: host and checklist item)."},
                "hide_command": {"type": "boolean", "description": "Do not show the '$ command' line."},
                "line_numbers": {"type": "boolean"},
                "width": {"type": "integer", "description": "Columns before wrapping (40-240, default 120)."},
                "save": {"type": "boolean", "description": "Save under <project>/evidence/ (default true) and return a download_url."},
                "name": {"type": "string", "description": "File name for the saved PNG, e.g. smb-signing-dc01 (default exec-<id>). A timestamp is added."},
            })),
            &[],
        ),
        tool(
            "get_file_link",
            "A download URL for a file inside the project folder (evidence screenshots, tool outputs, downloaded loot), so an agent on another machine can save it locally: curl -fsSL -o <name> <download_url>. Valid for one hour, no token needed.",
            json!({"project_id": pid, "path": {"type": "string", "description": "Path relative to the project folder, e.g. evidence/exec-12-20261221-101500.png."}}),
            &["project_id", "path"],
        ),
    ]
}

// ---------------------------------------------------------------- dispatch

/// Runs a tool; failures come back as `isError` results so the agent can read them.
pub fn call(cx: &Ctx, name: &str, a: &Value) -> Value {
    let r = match name {
        "list_projects" => list_projects(&cx.conn).map(text_json),
        "get_project" => get_project(cx, a).map(text_json),
        "list_variables" => list_variables(&cx.conn, a).map(text_json),
        "list_hosts" => list_hosts(&cx.conn, a).map(text_json),
        "get_host" => get_host(&cx.conn, a).map(text_json),
        "list_services" => list_services(&cx.conn, a).map(text_json),
        "list_checklists" => list_checklists(&cx.conn, a).map(text_json),
        "list_executions" => list_executions(&cx.conn, a).map(text_json),
        "get_execution" => get_execution(&cx.conn, a),
        "search" => do_search(&cx.conn, a).map(text_json),
        "list_files" => list_files(&cx.conn, a).map(text_json),
        "list_project_files" => list_project_files(cx, a).map(text_json),
        "read_project_file" => read_project_file(cx, a),
        "screenshot_output" => screenshot(cx, a),
        "get_file_link" => get_file_link(cx, a).map(text_json),
        _ => Err(anyhow!("unknown tool: {name}")),
    };
    r.unwrap_or_else(|e| json!({"content": [{"type": "text", "text": format!("Error: {e:#}")}], "isError": true}))
}

fn text_json(v: Value) -> Value {
    json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}]})
}

// ---------------------------------------------------------------- argument helpers

fn opt_i(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
}
fn req_i(a: &Value, k: &str) -> Result<i64> {
    opt_i(a, k).ok_or_else(|| anyhow!("{k} (integer) is required"))
}
fn opt_s(a: &Value, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
}
fn opt_b(a: &Value, k: &str, default: bool) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(default)
}
fn limit(a: &Value, default: i64, max: i64) -> i64 {
    opt_i(a, "limit").unwrap_or(default).clamp(1, max)
}
fn offset(a: &Value) -> i64 {
    opt_i(a, "offset").unwrap_or(0).max(0)
}

fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\u{2026} [{} more chars]", &s[..i], s[i..].chars().count()),
        None => s.to_string(),
    }
}

fn live_project(c: &Connection, id: i64) -> Result<Project> {
    c.query_row("SELECT * FROM projects WHERE id = ?1 AND deleted_at IS NULL", [id], Project::from_row)
        .optional()?
        .ok_or_else(|| anyhow!("Project {id} not found"))
}

// ---------------------------------------------------------------- projects

fn list_projects(c: &Connection) -> Result<Value> {
    let rows: Vec<Value> = projects::list(c)?
        .into_iter()
        .map(|s| {
            json!({
                "id": s.project.id, "name": s.project.name, "status": s.project.status,
                "description": s.project.description, "start_date": s.project.start_date,
                "end_date": s.project.end_date, "created_at": s.project.created_at,
                "host_count": s.host_count, "checklist_items": s.item_count,
                "items_done": s.done_count, "progress_percent": s.progress,
            })
        })
        .collect();
    Ok(Value::Array(rows))
}

fn count(c: &Connection, sql: &str, id: i64) -> Result<i64> {
    Ok(c.query_row(sql, [id], |r| r.get(0))?)
}

fn get_project(cx: &Ctx, a: &Value) -> Result<Value> {
    let c = &cx.conn;
    let id = req_i(a, "project_id")?;
    let p = live_project(c, id)?;
    let summary = projects::summary(c, id)?;
    let domains: Vec<AdDomain> = crate::ad_domains::list(c, id)?;
    let mut runs = serde_json::Map::new();
    let mut stmt = c.prepare(
        "SELECT e.status, COUNT(*) FROM executions e JOIN checklist_items i ON i.id = e.item_id \
         JOIN checklist_groups g ON g.id = i.group_id WHERE g.project_id = ?1 AND e.deleted_at IS NULL GROUP BY e.status",
    )?;
    for row in stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (k, v) = row?;
        runs.insert(k, json!(v));
    }
    let live = "FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL";
    Ok(json!({
        "id": p.id, "name": p.name, "description": p.description, "status": p.status,
        "start_date": p.start_date, "end_date": p.end_date, "created_at": p.created_at, "updated_at": p.updated_at,
        "scope": p.scope,
        "folder": projects::resolve_path(&p, &cx.paths.projects),
        "ad_domains": domains,
        "progress_percent": summary.progress, "checklist_items": summary.item_count, "items_done": summary.done_count,
        "counts": {
            "hosts": count(c, &format!("SELECT COUNT(*) {live}"), id)?,
            "hosts_in_scope": count(c, &format!("SELECT COUNT(*) {live} AND excluded = 0"), id)?,
            "hosts_up": count(c, &format!("SELECT COUNT(*) {live} AND status = 'up'"), id)?,
            "services": count(c, "SELECT COUNT(*) FROM services s JOIN hosts h ON h.id = s.host_id WHERE h.project_id = ?1 AND h.deleted_at IS NULL", id)?,
            "files": count(c, "SELECT COUNT(*) FROM discovered_files f JOIN hosts h ON h.id = f.host_id WHERE h.project_id = ?1 AND h.deleted_at IS NULL", id)?,
            "interesting_files": count(c, "SELECT COUNT(*) FROM discovered_files f JOIN hosts h ON h.id = f.host_id WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND f.is_interesting = 1", id)?,
            "variables": count(c, "SELECT COUNT(*) FROM project_variables WHERE project_id = ?1", id)?,
            "runs_by_status": runs,
        },
        "host_tags": hosts::project_tags(c, id)?,
    }))
}

fn var_json(v: &ProjectVariable) -> Value {
    let value = match &v.value {
        Value::String(s) => json!(cut(s, MAX_VALUE_CHARS)),
        other => {
            let s = other.to_string();
            if s.chars().count() > MAX_VALUE_CHARS { json!(cut(&s, MAX_VALUE_CHARS)) } else { other.clone() }
        }
    };
    json!({"id": v.id, "key": v.key, "value": value, "type": v.var_type, "host_id": v.host_id,
           "ad_domain_id": v.ad_domain_id, "updated_at": v.updated_at})
}

fn list_variables(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let (host, dom) = (opt_i(a, "host_id"), opt_i(a, "ad_domain_id"));
    let key = opt_s(a, "key_contains").map(|k| k.to_lowercase());
    let rows: Vec<Value> = crate::variables::list(c, id)?
        .iter()
        .filter(|v| host.is_none_or(|h| v.host_id == Some(h)))
        .filter(|v| dom.is_none_or(|d| v.ad_domain_id == Some(d)))
        .filter(|v| key.as_ref().is_none_or(|k| v.key.to_lowercase().contains(k)))
        .map(var_json)
        .collect();
    Ok(Value::Array(rows))
}

// ---------------------------------------------------------------- hosts and services

fn list_hosts(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let f = hosts::HostFilter {
        search: opt_s(a, "search"),
        status: opt_s(a, "status"),
        tag: opt_s(a, "tag"),
        port: opt_i(a, "port"),
        service: opt_s(a, "service"),
        excluded: match opt_s(a, "scope").as_deref() {
            Some("in") => Some(false),
            Some("out") => Some(true),
            _ => None,
        },
        sort: Some("ip_address".into()),
        offset: offset(a),
        limit: limit(a, 200, 2000),
        ..Default::default()
    };
    let (rows, total) = hosts::list(c, id, &f)?;
    Ok(json!({"total": total, "hosts": rows.iter().map(hosts::HostRow::to_json).collect::<Vec<_>>()}))
}

fn get_host(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "host_id")?;
    let row = hosts::get(c, id)?;
    let mut out = row.to_json();
    let runs: Vec<Value> = c
        .prepare(
            "SELECT e.id, i.name, g.name, e.status, e.exit_code, e.command, e.started_at, e.completed_at \
             FROM executions e JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id \
             WHERE e.host_id = ?1 AND e.deleted_at IS NULL ORDER BY e.id DESC LIMIT 500",
        )?
        .query_map([id], |r| {
            Ok(json!({"execution_id": r.get::<_, i64>(0)?, "item": r.get::<_, String>(1)?, "group": r.get::<_, String>(2)?,
                      "status": r.get::<_, String>(3)?, "exit_code": r.get::<_, Option<i64>>(4)?,
                      "command": r.get::<_, String>(5)?, "started_at": r.get::<_, Option<String>>(6)?,
                      "completed_at": r.get::<_, Option<String>>(7)?}))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let vars: Vec<Value> = crate::variables::list(c, row.host.project_id)?
        .iter()
        .filter(|v| v.host_id == Some(id))
        .map(var_json)
        .collect();
    if let Value::Object(m) = &mut out {
        m.insert("shares".into(), hosts::shares(c, id)?["shares"].take());
        m.insert("variables".into(), Value::Array(vars));
        m.insert("runs".into(), Value::Array(runs));
    }
    Ok(out)
}

fn list_services(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let mut rows: Vec<(String, Value)> = c
        .prepare(
            "SELECT h.id, h.ip_address, h.hostname, h.fqdn, h.excluded, s.port, s.protocol, s.state, s.name, s.product, \
                    s.version, s.ssl, s.banner \
             FROM services s JOIN hosts h ON h.id = s.host_id \
             WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND (?2 OR h.excluded = 0) \
               AND (?3 IS NULL OR s.port = ?3) \
               AND (?4 IS NULL OR instr(lower(coalesce(s.name, '') || ' ' || coalesce(s.product, '')), lower(?4)) > 0) \
             ORDER BY s.protocol, s.port",
        )?
        .query_map(params![id, opt_b(a, "include_out_of_scope", false), opt_i(a, "port"), opt_s(a, "service")], |r| {
            let ip: Option<String> = r.get(1)?;
            Ok((
                ip.clone().unwrap_or_default(),
                json!({"host_id": r.get::<_, i64>(0)?, "ip": ip, "hostname": r.get::<_, Option<String>>(2)?,
                       "fqdn": r.get::<_, Option<String>>(3)?, "out_of_scope": r.get::<_, bool>(4)?,
                       "port": r.get::<_, i64>(5)?, "protocol": r.get::<_, String>(6)?, "state": r.get::<_, String>(7)?,
                       "service": r.get::<_, Option<String>>(8)?, "product": r.get::<_, Option<String>>(9)?,
                       "version": r.get::<_, Option<String>>(10)?, "ssl": r.get::<_, bool>(11)?,
                       "banner": r.get::<_, Option<String>>(12)?}),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Stable: protocol/port order from SQL is kept within one IP.
    rows.sort_by_cached_key(|(ip, _)| ip_sort_key(ip));
    Ok(json!({"total": rows.len(), "services": rows.into_iter().map(|r| r.1).collect::<Vec<_>>()}))
}

// ---------------------------------------------------------------- checklists and runs

fn list_checklists(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let with_cmd = opt_b(a, "include_templates", true);
    let groups: Vec<(i64, String, Option<String>)> = c
        .prepare("SELECT id, name, description FROM checklist_groups WHERE project_id = ?1 AND is_trashed = 0 ORDER BY order_index, id")?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut items_q = c.prepare(
        "SELECT id, name, description, enabled, command_template FROM checklist_items WHERE group_id = ?1 AND is_trashed = 0 ORDER BY order_index, id",
    )?;
    let mut counts_q = c.prepare("SELECT status, COUNT(*) FROM executions WHERE item_id = ?1 AND deleted_at IS NULL GROUP BY status")?;
    let mut last_q = c.prepare(
        "SELECT id, status, exit_code, completed_at FROM executions WHERE item_id = ?1 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1",
    )?;
    let mut out = Vec::new();
    for (gid, gname, gdesc) in groups {
        let mut items = Vec::new();
        let rows: Vec<(i64, String, Option<String>, bool, String)> =
            items_q.query_map([gid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<_>>()?;
        for (iid, name, desc, enabled, cmd) in rows {
            let mut runs = serde_json::Map::new();
            for row in counts_q.query_map([iid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (k, v) = row?;
                runs.insert(k, json!(v));
            }
            let last = last_q
                .query_row([iid], |r| {
                    Ok(json!({"execution_id": r.get::<_, i64>(0)?, "status": r.get::<_, String>(1)?,
                              "exit_code": r.get::<_, Option<i64>>(2)?, "completed_at": r.get::<_, Option<String>>(3)?}))
                })
                .optional()?;
            let mut item = json!({"id": iid, "name": name, "description": desc, "enabled": enabled, "runs": runs, "last_run": last});
            if with_cmd {
                item["command_template"] = json!(cmd);
            }
            items.push(item);
        }
        out.push(json!({"id": gid, "name": gname, "description": gdesc, "items": items}));
    }
    Ok(Value::Array(out))
}

fn list_executions(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let latest = if opt_b(a, "latest_only", false) {
        "AND NOT EXISTS (SELECT 1 FROM executions e2 WHERE e2.item_id = e.item_id AND e2.host_id IS e.host_id \
         AND e2.deleted_at IS NULL AND e2.id > e.id)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT e.id, i.name, g.name, e.host_id, h.ip_address, h.hostname, e.status, e.exit_code, e.command, \
                e.created_at, e.started_at, e.completed_at, e.flow_execution_id, length(e.stdout), length(e.stderr), e.version \
         FROM executions e JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id \
         LEFT JOIN hosts h ON h.id = e.host_id \
         WHERE g.project_id = ?1 AND e.deleted_at IS NULL AND g.is_trashed = 0 AND i.is_trashed = 0 \
           AND (?2 IS NULL OR e.host_id = ?2) AND (?3 IS NULL OR e.status = ?3) \
           AND (?4 IS NULL OR instr(lower(i.name), lower(?4)) > 0 OR instr(lower(g.name), lower(?4)) > 0) \
           AND (?5 IS NULL OR instr(lower(e.command), lower(?5)) > 0) \
           AND (?6 IS NULL OR e.created_at >= ?6) {latest} \
         ORDER BY e.id DESC LIMIT ?7 OFFSET ?8"
    );
    let rows: Vec<Value> = c
        .prepare(&sql)?
        .query_map(
            params![id, opt_i(a, "host_id"), opt_s(a, "status"), opt_s(a, "item"), opt_s(a, "command"), opt_s(a, "since"), limit(a, 100, 1000), offset(a)],
            |r| {
                Ok(json!({
                    "execution_id": r.get::<_, i64>(0)?, "item": r.get::<_, String>(1)?, "group": r.get::<_, String>(2)?,
                    "host_id": r.get::<_, Option<i64>>(3)?, "ip": r.get::<_, Option<String>>(4)?, "hostname": r.get::<_, Option<String>>(5)?,
                    "status": r.get::<_, String>(6)?, "exit_code": r.get::<_, Option<i64>>(7)?, "command": r.get::<_, String>(8)?,
                    "created_at": r.get::<_, String>(9)?, "started_at": r.get::<_, Option<String>>(10)?,
                    "completed_at": r.get::<_, Option<String>>(11)?, "flow_run_or_batch": r.get::<_, Option<String>>(12)?,
                    "stdout_bytes": r.get::<_, Option<i64>>(13)?.unwrap_or(0), "stderr_bytes": r.get::<_, Option<i64>>(14)?.unwrap_or(0),
                    "version": r.get::<_, i64>(15)?,
                }))
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Value::Array(rows))
}

/// A run with what a report needs around it.
struct Run {
    meta: Value,
    project_id: i64,
    command: String,
    stdout: String,
    stderr: String,
    title: String,
}

fn load_run(c: &Connection, id: i64) -> Result<Run> {
    let row = c
        .query_row(
            "SELECT e.id, e.status, e.exit_code, e.command, e.stdout, e.stderr, e.variables_used, e.parsed_output, \
                    e.created_at, e.started_at, e.completed_at, e.version, e.flow_execution_id, \
                    i.id, i.name, g.name, g.project_id, e.host_id, h.ip_address, h.hostname \
             FROM executions e JOIN checklist_items i ON i.id = e.item_id JOIN checklist_groups g ON g.id = i.group_id \
             LEFT JOIN hosts h ON h.id = e.host_id WHERE e.id = ?1 AND e.deleted_at IS NULL",
            [id],
            |r| {
                let js = |i: usize| -> rusqlite::Result<Value> {
                    Ok(r.get::<_, Option<String>>(i)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
                };
                let ip: Option<String> = r.get(18)?;
                let hostname: Option<String> = r.get(19)?;
                let item: String = r.get(14)?;
                let title = match (&ip, &hostname) {
                    (Some(ip), Some(h)) if !h.is_empty() => format!("{h} ({ip}) \u{2014} {item}"),
                    (Some(ip), _) => format!("{ip} \u{2014} {item}"),
                    _ => item.clone(),
                };
                Ok(Run {
                    meta: json!({
                        "execution_id": r.get::<_, i64>(0)?, "status": r.get::<_, String>(1)?, "exit_code": r.get::<_, Option<i64>>(2)?,
                        "command": r.get::<_, String>(3)?, "variables_used": js(6)?, "parsed_output": js(7)?,
                        "created_at": r.get::<_, String>(8)?, "started_at": r.get::<_, Option<String>>(9)?,
                        "completed_at": r.get::<_, Option<String>>(10)?, "version": r.get::<_, i64>(11)?,
                        "flow_run_or_batch": r.get::<_, Option<String>>(12)?,
                        "item_id": r.get::<_, i64>(13)?, "item": item, "group": r.get::<_, String>(15)?,
                        "project_id": r.get::<_, Option<i64>>(16)?, "host_id": r.get::<_, Option<i64>>(17)?,
                        "ip": ip, "hostname": hostname,
                    }),
                    project_id: r.get::<_, Option<i64>>(16)?.unwrap_or(0),
                    command: r.get(3)?,
                    stdout: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    stderr: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    title,
                })
            },
        )
        .optional()?
        .ok_or_else(|| anyhow!("Execution {id} not found"))?;
    Ok(row)
}

fn get_execution(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "execution_id")?;
    let mut run = load_run(c, id)?;
    let outputs: Vec<Value> = c
        .prepare("SELECT \"key\", value, data_type FROM execution_outputs WHERE execution_id = ?1 ORDER BY id")?
        .query_map([id], |r| Ok(json!({"key": r.get::<_, String>(0)?, "value": r.get::<_, String>(1)?, "type": r.get::<_, String>(2)?})))?
        .collect::<rusqlite::Result<_>>()?;
    let f = Filter::from_args(a)?;
    let sel = f.apply_run(&run.stdout, &run.stderr);
    run.meta["outputs"] = Value::Array(outputs);
    run.meta["output_summary"] = sel.summary();
    let content = vec![
        json!({"type": "text", "text": serde_json::to_string_pretty(&run.meta)?}),
        json!({"type": "text", "text": sel.as_text()}),
    ];
    Ok(json!({"content": content}))
}

// ---------------------------------------------------------------- search and files

fn do_search(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let q = opt_s(a, "query").ok_or_else(|| anyhow!("query is required"))?;
    let scopes = match a.get("scopes").and_then(Value::as_array) {
        Some(list) => search::parse_scopes(&list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","))?,
        None => vec![search::Scope::Logs, search::Scope::Files, search::Scope::Hosts],
    };
    let r = search::search(c, id, &q, &scopes, opt_b(a, "regex", false), limit(a, 100, 2000))?;
    let logs: Vec<Value> = r
        .logs
        .iter()
        .map(|h| {
            json!({"execution_id": h.execution_id, "item": h.item_name, "host_id": h.host_id, "command": h.command,
                   "matches": h.matches.iter().map(|m| json!({"field": m.field, "text": m.text})).collect::<Vec<_>>()})
        })
        .collect();
    let files: Vec<Value> = r.files.iter().map(file_json).collect();
    let hosts: Vec<Value> = r
        .hosts
        .iter()
        .map(|h| json!({"host_id": h.id, "ip": h.ip_address, "hostname": h.hostname, "fqdn": h.fqdn, "os": h.os_info, "notes": h.notes}))
        .collect();
    Ok(json!({"logs": logs, "files": files, "hosts": hosts}))
}

fn file_json(f: &DiscoveredFile) -> Value {
    json!({
        "id": f.id, "host_id": f.host_id, "execution_id": f.execution_id, "share": f.share_name, "path": f.path,
        "name": f.name, "type": f.file_type, "size": f.size, "permissions": f.permissions,
        "readable": f.is_readable, "writable": f.is_writable, "interesting": f.is_interesting,
        "interest_reason": f.interest_reason, "preview": f.content_preview.as_deref().map(|p| cut(p, 1000)),
        "local_path": f.local_path, "downloaded_at": f.downloaded_at,
    })
}

fn list_files(c: &Connection, a: &Value) -> Result<Value> {
    let id = req_i(a, "project_id")?;
    live_project(c, id)?;
    let rows: Vec<Value> = c
        .prepare(
            "SELECT f.*, h.ip_address AS host_ip FROM discovered_files f JOIN hosts h ON h.id = f.host_id \
             WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND (?2 IS NULL OR f.host_id = ?2) \
               AND (?3 = 0 OR f.is_interesting = 1) AND (?4 IS NULL OR f.share_name = ?4) \
               AND (?5 IS NULL OR instr(lower(f.name), lower(?5)) > 0 OR instr(lower(f.path), lower(?5)) > 0) \
             ORDER BY h.ip_address, f.share_name, f.path, f.name LIMIT ?6 OFFSET ?7",
        )?
        .query_map(
            params![id, opt_i(a, "host_id"), opt_b(a, "interesting_only", false), opt_s(a, "share"), opt_s(a, "search"), limit(a, 200, 2000), offset(a)],
            |r| {
                let mut v = file_json(&DiscoveredFile::from_row(r)?);
                v["ip"] = json!(r.get::<_, Option<String>>("host_ip")?);
                Ok(v)
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Value::Array(rows))
}

// ---------------------------------------------------------------- project folder

fn project_dir(cx: &Ctx, id: i64) -> Result<PathBuf> {
    let p = live_project(&cx.conn, id)?;
    Ok(projects::resolve_path(&p, &cx.paths.projects))
}

/// `rel` resolved inside the project folder; anything that leaves it (`..`, absolute paths,
/// symlinks out) is refused.
fn inside(base: &Path, rel: &str) -> Result<PathBuf> {
    let base = base.canonicalize().map_err(|_| anyhow!("Project folder {} does not exist", base.display()))?;
    let target = base.join(rel.trim_start_matches('/')).canonicalize().map_err(|_| anyhow!("Path not found: {rel}"))?;
    if !target.starts_with(&base) {
        bail!("Path is outside the project folder");
    }
    Ok(target)
}

fn list_project_files(cx: &Ctx, a: &Value) -> Result<Value> {
    let base = project_dir(cx, req_i(a, "project_id")?)?;
    let dir = inside(&base, &opt_s(a, "path").unwrap_or_default())?;
    let root = base.canonicalize()?;
    let entries: Vec<Value> = crate::files::browse(&dir)?
        .into_iter()
        .map(|e| {
            let rel = e.path.strip_prefix(&root).unwrap_or(&e.path).to_string_lossy().into_owned();
            json!({"path": rel, "dir": e.is_dir, "size": e.size})
        })
        .collect();
    Ok(json!({"folder": dir, "entries": entries}))
}

fn image_mime(p: &Path) -> Option<&'static str> {
    match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Reads a text file inside the project folder (lossy UTF-8).
fn read_text(cx: &Ctx, a: &Value, rel_key: &str) -> Result<(PathBuf, String)> {
    let base = project_dir(cx, req_i(a, "project_id")?)?;
    let rel = opt_s(a, rel_key).ok_or_else(|| anyhow!("{rel_key} is required"))?;
    let p = inside(&base, &rel)?;
    let meta = std::fs::metadata(&p)?;
    if !meta.is_file() {
        bail!("Not a file: {rel}");
    }
    if meta.len() > MAX_FILE_BYTES {
        bail!("File is {} bytes, over the {MAX_FILE_BYTES} byte limit", meta.len());
    }
    let bytes = std::fs::read(&p)?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        bail!("{rel} looks binary ({} bytes); only text and images can be read", bytes.len());
    }
    Ok((p, String::from_utf8_lossy(&bytes).into_owned()))
}

fn read_project_file(cx: &Ctx, a: &Value) -> Result<Value> {
    let base = project_dir(cx, req_i(a, "project_id")?)?;
    let rel = opt_s(a, "path").ok_or_else(|| anyhow!("path is required"))?;
    let p = inside(&base, &rel)?;
    if let Some(mime) = image_mime(&p) {
        let bytes = std::fs::read(&p)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            bail!("Image is over {MAX_FILE_BYTES} bytes");
        }
        return Ok(json!({"content": [
            {"type": "text", "text": format!("{} ({} bytes)", p.display(), bytes.len())},
            {"type": "image", "data": shot::base64(&bytes), "mimeType": mime},
        ]}));
    }
    let (p, text) = read_text(cx, a, "path")?;
    let sel = Filter::from_args(a)?.apply(&[("file", &text)]);
    let head = json!({"file": p, "output_summary": sel.summary()});
    Ok(json!({"content": [
        {"type": "text", "text": serde_json::to_string_pretty(&head)?},
        {"type": "text", "text": sel.as_text()},
    ]}))
}

// ---------------------------------------------------------------- screenshot

fn screenshot(cx: &Ctx, a: &Value) -> Result<Value> {
    let f = Filter::from_args(a)?;
    let (project_id, title, command, sel, stem) = if let Some(eid) = opt_i(a, "execution_id") {
        let run = load_run(&cx.conn, eid)?;
        let sel = f.apply_run(&run.stdout, &run.stderr);
        (run.project_id, run.title, Some(run.command), sel, format!("exec-{eid}"))
    } else if opt_i(a, "project_id").is_some() && opt_s(a, "file").is_some() {
        let (p, text) = read_text(cx, a, "file")?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let sel = f.apply(&[("file", &text)]);
        (req_i(a, "project_id")?, name.clone(), Some(format!("cat {name}")), sel, format!("file-{}", safe_name(&name)))
    } else {
        bail!("Give execution_id, or project_id and file");
    };
    let highlight = match opt_s(a, "highlight") {
        Some(h) => Some(f.build_re(&h)?),
        None => None,
    };
    let numbers = opt_b(a, "line_numbers", false);
    let mut rows = Vec::new();
    if let Some(cmd) = command.filter(|_| !opt_b(a, "hide_command", false)) {
        rows.push(Row { kind: Kind::Prompt, text: cmd });
    }
    for l in &sel.lines {
        let Some(n) = l.n else {
            rows.push(Row { kind: Kind::Gap, text: "\u{22ee}".into() });
            continue;
        };
        let hit = match &highlight {
            Some(re) => re.is_match(&l.text),
            None => l.hit,
        };
        let kind = if hit { Kind::Hit } else if l.stream == "stderr" { Kind::Err } else { Kind::Out };
        let text = if numbers { format!("{n:>5}  {}", l.text) } else { l.text.clone() };
        rows.push(Row { kind, text });
    }
    if sel.truncated {
        rows.push(Row { kind: Kind::Gap, text: format!("\u{2026} {} more lines not shown", sel.dropped) });
    }
    let title = opt_s(a, "title").unwrap_or(title);
    let width = opt_i(a, "width").unwrap_or(120).clamp(40, 240) as usize;
    let png = shot::render(&title, &rows, width)?;
    let mut info = json!({"title": title, "width_px": png.1, "height_px": png.2, "rows": rows.len()});
    if opt_b(a, "save", true) {
        let stem = opt_s(a, "name").map(|n| safe_name(n.trim_end_matches(".png"))).unwrap_or(stem);
        match save_evidence(cx, project_id, &stem, &png.0) {
            Ok(p) => {
                let url = cx.file_link(&p);
                info["download"] = download_json(&p, &url);
                info["saved_to"] = json!(p);
            }
            Err(e) => info["saved_to"] = json!(format!("not saved: {e:#}")),
        }
    }
    Ok(json!({"content": [
        {"type": "image", "data": shot::base64(&png.0), "mimeType": "image/png"},
        {"type": "text", "text": serde_json::to_string_pretty(&info)?},
    ]}))
}

fn safe_name(s: &str) -> String {
    let n: String = s.chars().take(80).map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if n.is_empty() { "evidence".into() } else { n }
}

fn download_json(p: &Path, url: &str) -> Value {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    json!({"download_url": url, "file_name": name, "expires_in_seconds": super::LINK_TTL.as_secs(),
           "curl": format!("curl -fsSL -o '{}' '{url}'", name.replace('\'', "_"))})
}

fn get_file_link(cx: &Ctx, a: &Value) -> Result<Value> {
    let base = project_dir(cx, req_i(a, "project_id")?)?;
    let rel = opt_s(a, "path").ok_or_else(|| anyhow!("path is required"))?;
    let p = inside(&base, &rel)?;
    if !p.is_file() {
        bail!("Not a file: {rel}");
    }
    let url = cx.file_link(&p);
    let mut v = download_json(&p, &url);
    v["size"] = json!(std::fs::metadata(&p)?.len());
    v["path"] = json!(p);
    Ok(v)
}

fn save_evidence(cx: &Ctx, project_id: i64, stem: &str, png: &[u8]) -> Result<PathBuf> {
    let dir = project_dir(cx, project_id)?.join("evidence");
    std::fs::create_dir_all(&dir)?;
    let stamp: String = cx.conn.query_row("SELECT strftime('%Y%m%d-%H%M%S', 'now')", [], |r| r.get(0))?;
    let mut path = dir.join(format!("{stem}-{stamp}.png"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("{stem}-{stamp}-{n}.png"));
    }
    std::fs::write(&path, png)?;
    Ok(path)
}

// ---------------------------------------------------------------- output filtering

/// Cleans terminal output for reading: ANSI escapes removed, carriage-return progress lines
/// reduced to their last state, tabs expanded.
pub fn clean_lines(text: &str) -> Vec<String> {
    static ANSI: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| Regex::new(r"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[@-Z\\-_])").expect("ansi regex"));
    let text = ansi.replace_all(text, "");
    text.lines()
        .map(|l| {
            let l = l.trim_end_matches('\r');
            let l = l.rsplit('\r').next().unwrap_or(l);
            let mut out = String::with_capacity(l.len());
            for ch in l.chars() {
                match ch {
                    '\t' => out.push_str(&" ".repeat(8 - out.chars().count() % 8)),
                    c if c.is_control() => {}
                    c => out.push(c),
                }
            }
            out
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Line {
    /// Line number in its stream; None marks a gap between non-adjacent lines.
    pub n: Option<usize>,
    pub stream: &'static str,
    pub text: String,
    /// Matched the grep pattern.
    pub hit: bool,
}

#[derive(Debug, Default)]
pub struct Selection {
    pub lines: Vec<Line>,
    pub totals: Vec<(&'static str, usize)>,
    pub matched: usize,
    pub truncated: bool,
    pub dropped: usize,
}

impl Selection {
    fn summary(&self) -> Value {
        let totals: serde_json::Map<String, Value> = self.totals.iter().map(|(k, v)| (format!("{k}_lines"), json!(v))).collect();
        json!({"totals": totals, "grep_matches": self.matched, "returned": self.lines.iter().filter(|l| l.n.is_some()).count(),
               "truncated": self.truncated, "lines_not_shown": self.dropped})
    }

    fn as_text(&self) -> String {
        if self.lines.is_empty() {
            return "(no output lines selected)".into();
        }
        let mut out = String::new();
        let mut cur = "";
        for l in &self.lines {
            if l.stream != cur && self.totals.len() > 1 {
                out.push_str(&format!("==== {} ====\n", l.stream));
                cur = l.stream;
            }
            match l.n {
                Some(n) => out.push_str(&format!("{n:>6}{} {}\n", if l.hit { '>' } else { ':' }, l.text)),
                None => out.push_str("   ...\n"),
            }
        }
        if self.truncated {
            out.push_str(&format!("[truncated: {} more lines; raise max_lines or narrow with grep/from_line]\n", self.dropped));
        }
        out
    }
}

pub struct Filter {
    stream: String,
    grep: Option<Regex>,
    regex: bool,
    invert: bool,
    context: usize,
    from: usize,
    to: usize,
    max_lines: usize,
}

impl Filter {
    pub fn from_args(a: &Value) -> Result<Filter> {
        let regex = opt_b(a, "regex", false);
        let mut f = Filter {
            stream: opt_s(a, "stream").unwrap_or_else(|| "both".into()),
            grep: None,
            regex,
            invert: opt_b(a, "invert", false),
            context: opt_i(a, "context").unwrap_or(0).clamp(0, 50) as usize,
            from: opt_i(a, "from_line").unwrap_or(1).max(1) as usize,
            to: opt_i(a, "to_line").map_or(usize::MAX, |t| t.max(1) as usize),
            max_lines: opt_i(a, "max_lines").unwrap_or(400).clamp(1, 5000) as usize,
        };
        if !["stdout", "stderr", "both"].contains(&f.stream.as_str()) {
            bail!("stream must be stdout, stderr or both");
        }
        if let Some(g) = opt_s(a, "grep") {
            f.grep = Some(f.build_re(&g)?);
        }
        Ok(f)
    }

    fn build_re(&self, pat: &str) -> Result<Regex> {
        let p = if self.regex { pat.to_string() } else { regex::escape(pat) };
        RegexBuilder::new(&p).case_insensitive(true).size_limit(1 << 20).build().map_err(|e| anyhow!("Invalid regex: {e}"))
    }

    fn apply_run(&self, stdout: &str, stderr: &str) -> Selection {
        match self.stream.as_str() {
            "stdout" => self.apply(&[("stdout", stdout)]),
            "stderr" => self.apply(&[("stderr", stderr)]),
            _ if stderr.trim().is_empty() => self.apply(&[("stdout", stdout)]),
            _ => self.apply(&[("stdout", stdout), ("stderr", stderr)]),
        }
    }

    pub fn apply(&self, streams: &[(&'static str, &str)]) -> Selection {
        let mut sel = Selection::default();
        let mut shown = 0;
        for (name, text) in streams {
            let lines = clean_lines(text);
            sel.totals.push((name, lines.len()));
            let lo = self.from.saturating_sub(1).min(lines.len());
            let hi = self.to.min(lines.len());
            let hit = |l: &str| self.grep.as_ref().is_some_and(|re| re.is_match(l) != self.invert);
            let mut keep = vec![self.grep.is_none(); lines.len()];
            if self.grep.is_some() {
                for (i, l) in lines.iter().enumerate().take(hi).skip(lo) {
                    if hit(l) {
                        sel.matched += 1;
                        let (a, b) = (i.saturating_sub(self.context).max(lo), (i + self.context + 1).min(hi));
                        keep[a..b].iter_mut().for_each(|k| *k = true);
                    }
                }
            }
            let mut prev: Option<usize> = None;
            for i in lo..hi {
                if !keep[i] {
                    continue;
                }
                if shown >= self.max_lines {
                    sel.truncated = true;
                    sel.dropped += 1;
                    continue;
                }
                if prev.is_some_and(|p| p + 1 != i) || (prev.is_none() && i > lo && self.grep.is_some()) {
                    sel.lines.push(Line { n: None, stream: name, text: String::new(), hit: false });
                }
                sel.lines.push(Line { n: Some(i + 1), stream: name, text: lines[i].clone(), hit: self.grep.is_some() && hit(&lines[i]) });
                shown += 1;
                prev = Some(i);
            }
        }
        sel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(a: Value) -> Filter {
        Filter::from_args(&a).unwrap()
    }

    #[test]
    fn clean_strips_ansi_and_progress() {
        assert_eq!(clean_lines("\x1b[32mok\x1b[0m\r\n10%\r50%\r100%\tdone"), vec!["ok", "100%    done"]);
    }

    #[test]
    fn grep_with_context_and_gaps() {
        let text = "a\nb\nSMB signing: False\nc\nd\ne\nsigning off\n";
        let s = f(json!({"grep": "signing", "context": 1})).apply(&[("stdout", text)]);
        let ns: Vec<Option<usize>> = s.lines.iter().map(|l| l.n).collect();
        assert_eq!(ns, vec![None, Some(2), Some(3), Some(4), None, Some(6), Some(7)]);
        assert_eq!(s.matched, 2);
        assert!(s.lines[2].hit && !s.lines[1].hit);
    }

    #[test]
    fn regex_invert_range_and_cap() {
        let text = (1..=10).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let s = f(json!({"grep": r"line [2-4]$", "regex": true, "invert": true, "from_line": 2, "to_line": 6})).apply(&[("o", &text)]);
        let ns: Vec<_> = s.lines.iter().filter_map(|l| l.n).collect();
        assert_eq!(ns, vec![5, 6]);
        let s = f(json!({"max_lines": 3})).apply(&[("o", &text)]);
        assert!(s.truncated);
        assert_eq!((s.lines.len(), s.dropped), (3, 7));
    }

    #[test]
    fn bad_regex_is_error() {
        assert!(Filter::from_args(&json!({"grep": "(", "regex": true})).is_err());
        assert!(Filter::from_args(&json!({"grep": "(", "regex": false})).is_ok());
    }

    #[test]
    fn inside_refuses_escape() {
        let d = std::env::temp_dir().join(format!("rb-mcp-inside-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        assert!(inside(&d, "sub").is_ok());
        assert!(inside(&d, "../").is_err());
        assert!(inside(&d, "/etc/passwd").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
