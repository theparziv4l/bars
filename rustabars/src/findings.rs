//! Findings CRUD and alert-to-finding ingest. Owned by Task 7.
//!
//! Callers send `Event::FindingCreated` after the commit that contains the
//! ingest; nothing here touches the event bus.

use anyhow::{Result, bail};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;
use serde_json::Value;
use std::str::FromStr;

use crate::model::{Alert, Finding, FindingStatus, Severity};

const NOW: &str = "strftime('%Y-%m-%d %H:%M:%f','now')";
const MAX_TITLE_CHARS: usize = 500;
const RANK: &str = "CASE severity WHEN 'critical' THEN 4 WHEN 'high' THEN 3 WHEN 'medium' THEN 2 WHEN 'low' THEN 1 ELSE 0 END";

/// Per-severity counts of a project's findings, false positives excluded.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub critical: i64,
    pub high: i64,
    pub medium: i64,
    pub low: i64,
    pub info: i64,
    pub total: i64,
}

/// All live findings of a project, worst first.
pub fn list(c: &Connection, project_id: i64) -> Result<Vec<Finding>> {
    list_filtered(c, project_id, None, None, None)
}

/// Like `list` with optional exact-match filters. Order: severity rank, newest update, highest id.
pub fn list_filtered(
    c: &Connection,
    project_id: i64,
    severity: Option<Severity>,
    status: Option<FindingStatus>,
    host_id: Option<i64>,
) -> Result<Vec<Finding>> {
    let mut stmt = c.prepare(&format!(
        "SELECT * FROM findings WHERE project_id = ?1 AND deleted_at IS NULL
           AND (?2 IS NULL OR severity = ?2) AND (?3 IS NULL OR status = ?3) AND (?4 IS NULL OR host_id = ?4)
         ORDER BY {RANK} DESC, updated_at DESC, id DESC"
    ))?;
    let rows = stmt.query_map(params![project_id, severity, status, host_id], Finding::from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn summary(c: &Connection, project_id: i64) -> Result<Summary> {
    let mut stmt = c.prepare(
        "SELECT severity, COUNT(*) FROM findings
         WHERE project_id = ?1 AND deleted_at IS NULL AND status != 'false_positive' GROUP BY severity",
    )?;
    let mut s = Summary::default();
    for row in stmt.query_map([project_id], |r| Ok((r.get::<_, Severity>(0)?, r.get::<_, i64>(1)?)))? {
        let (sev, n) = row?;
        match sev {
            Severity::Critical => s.critical = n,
            Severity::High => s.high = n,
            Severity::Medium => s.medium = n,
            Severity::Low => s.low = n,
            Severity::Info => s.info = n,
        }
        s.total += n;
    }
    Ok(s)
}

/// A live finding; soft-deleted rows are not found.
pub fn get(c: &Connection, id: i64) -> Result<Finding> {
    c.query_row("SELECT * FROM findings WHERE id = ?1 AND deleted_at IS NULL", [id], Finding::from_row)
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("Finding not found"))
}

/// Manual finding (source is always `manual`). Only `title` is required.
pub fn create(c: &Connection, project_id: i64, fields: &Value) -> Result<i64> {
    let live: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND deleted_at IS NULL)", [project_id], |r| r.get(0))?;
    if !live {
        bail!("Project not found");
    }
    let mut cols = collect(c, fields)?;
    if !cols.iter().any(|(k, _)| *k == "title") {
        bail!("title is required");
    }
    cols.push(("project_id", Sql::Integer(project_id)));
    let names = cols.iter().map(|(k, _)| format!("\"{k}\"")).collect::<Vec<_>>().join(", ");
    let marks = vec!["?"; cols.len()].join(", ");
    c.execute(&format!("INSERT INTO findings ({names}) VALUES ({marks})"), params_from_iter(cols.into_iter().map(|(_, v)| v)))?;
    Ok(c.last_insert_rowid())
}

/// Patch the provided fields only. A null for title, severity, status or references is an
/// error; null clears the other fields. Unknown keys (source, occurrences, ...) are ignored.
pub fn update(c: &Connection, id: i64, patch: &Value) -> Result<()> {
    get(c, id)?;
    let cols = collect(c, patch)?;
    let sets = cols.iter().map(|(k, _)| format!("\"{k}\" = ?")).chain([format!("updated_at = {NOW}")]).collect::<Vec<_>>().join(", ");
    let args = cols.into_iter().map(|(_, v)| v).chain([Sql::Integer(id)]);
    c.execute(&format!("UPDATE findings SET {sets} WHERE id = ? AND deleted_at IS NULL"), params_from_iter(args))?;
    Ok(())
}

/// Soft delete. Missing or already deleted ids are fine.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    c.execute(&format!("UPDATE findings SET deleted_at = {NOW} WHERE id = ?1 AND deleted_at IS NULL"), [id])?;
    Ok(())
}

/// Validated (column, value) pairs for the editable columns present in `fields`.
fn collect(c: &Connection, fields: &Value) -> Result<Vec<(&'static str, Sql)>> {
    let mut out = Vec::new();
    for key in ["title", "severity", "status", "references"] {
        if fields.get(key).is_some_and(Value::is_null) {
            bail!("{key} cannot be null");
        }
    }
    for (key, max) in [("title", Some(MAX_TITLE_CHARS)), ("description", None), ("cvss_vector", None), ("cwe", None), ("cve", None), ("remediation", None), ("notes", None)] {
        let Some(v) = fields.get(key) else { continue };
        let sql = match v {
            Value::Null => Sql::Null,
            Value::String(s) => {
                if key == "title" && (s.is_empty() || s.chars().count() > max.unwrap_or(0)) {
                    bail!("title must be 1..{MAX_TITLE_CHARS} characters");
                }
                Sql::Text(s.clone())
            }
            _ => bail!("{key} must be a string"),
        };
        out.push((key, sql));
    }
    for key in ["severity", "status"] {
        let Some(v) = fields.get(key) else { continue };
        let Some(s) = v.as_str() else { bail!("{key} must be a string") };
        if key == "severity" { Severity::from_str(s)?; } else { FindingStatus::from_str(s)?; }
        out.push((key, Sql::Text(s.to_string())));
    }
    if let Some(v) = fields.get("cvss_score") {
        out.push(("cvss_score", match v {
            Value::Null => Sql::Null,
            _ => Sql::Real(v.as_f64().ok_or_else(|| anyhow::anyhow!("cvss_score must be a number"))?),
        }));
    }
    if let Some(v) = fields.get("references") {
        let ok = v.as_array().is_some_and(|a| a.iter().all(Value::is_string));
        if !ok {
            bail!("references must be a list of strings");
        }
        out.push(("references", Sql::Text(v.to_string())));
    }
    for (key, table) in [("host_id", "hosts"), ("service_id", "services")] {
        let Some(v) = fields.get(key) else { continue };
        out.push((key, match v {
            Value::Null => Sql::Null,
            _ => {
                let id = v.as_i64().ok_or_else(|| anyhow::anyhow!("{key} must be an integer"))?;
                let found: bool = c.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)"), [id], |r| r.get(0))?;
                if !found {
                    bail!("{key} {id} does not exist");
                }
                Sql::Integer(id)
            }
        }));
    }
    Ok(out)
}

/// Legacy bucket names and finding severities; anything else is info.
fn severity_from(s: &str) -> Severity {
    match s.to_lowercase().as_str() {
        "low" => Severity::Low,
        "warning" | "medium" => Severity::Medium,
        "high" => Severity::High,
        "critical" => Severity::Critical,
        _ => Severity::Info,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn template_str(tmpl: &Value, key: &str) -> Option<String> {
    tmpl.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Creates or updates findings from one execution's alerts. Returns the ids created.
///
/// One finding per title per run, carrying the worst severity. Dedupe key is
/// (project, item, host, title) among live rows; a repeat bumps occurrences and
/// raises severity only while the finding is still open. All or nothing.
pub fn ingest_alerts(
    c: &Connection,
    project_id: i64,
    item_id: i64,
    host_id: Option<i64>,
    execution_id: i64,
    alerts: &[Alert],
    finding_template: &Value,
) -> Result<Vec<i64>> {
    if alerts.is_empty() {
        return Ok(Vec::new());
    }
    c.execute_batch("SAVEPOINT ingest_findings")?;
    let result = ingest_inner(c, project_id, item_id, host_id, execution_id, alerts, finding_template);
    c.execute_batch(if result.is_ok() { "RELEASE ingest_findings" } else { "ROLLBACK TO ingest_findings; RELEASE ingest_findings" })?;
    result
}

fn ingest_inner(
    c: &Connection,
    project_id: i64,
    item_id: i64,
    host_id: Option<i64>,
    execution_id: i64,
    alerts: &[Alert],
    tmpl: &Value,
) -> Result<Vec<i64>> {
    let mut title = template_str(tmpl, "title").unwrap_or_default().trim().to_string();
    if title.is_empty() {
        let name: String = c.query_row("SELECT name FROM checklist_items WHERE id = ?1", [item_id], |r| r.get(0))?;
        title = if name.is_empty() { "Finding".into() } else { name.trim().to_string() };
    }
    let severity_of = |a: &Alert| match tmpl.get("severity") {
        Some(Value::String(s)) if !s.is_empty() => severity_from(s),
        Some(v) if truthy(v) => Severity::Info,
        _ => a.severity,
    };
    // The single finding for this title must carry the worst alert; stable among equals.
    let mut ordered: Vec<&Alert> = alerts.iter().collect();
    ordered.sort_by_key(|a| std::cmp::Reverse(severity_of(a)));
    let alert = ordered[0];
    // findings.py: `matched_text or context_line or ""`.
    let matched = if alert.matched_text.is_empty() { alert.context_line.as_deref().unwrap_or("") } else { alert.matched_text.as_str() };
    let severity = severity_of(alert);

    let existing = c
        .query_row(
            "SELECT id, status, severity FROM findings
             WHERE project_id = ?1 AND item_id = ?2 AND host_id IS ?3 AND title = ?4 AND deleted_at IS NULL
             ORDER BY id LIMIT 1",
            params![project_id, item_id, host_id, title],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, FindingStatus>(1)?, r.get::<_, Severity>(2)?)),
        )
        .optional()?;

    if let Some((id, status, current)) = existing {
        let raised = if status == FindingStatus::Open && severity > current { severity } else { current };
        c.execute(
            &format!(
                "UPDATE findings SET occurrences = occurrences + 1, execution_id = ?1,
                   evidence_text = CASE WHEN ?2 != '' THEN ?2 ELSE evidence_text END,
                   severity = ?3, updated_at = {NOW} WHERE id = ?4"
            ),
            params![execution_id, matched, raised, id],
        )?;
        return Ok(Vec::new());
    }

    let references = match tmpl.get("references") {
        Some(v @ Value::Array(_)) => v.to_string(),
        _ => "[]".into(),
    };
    c.execute(
        "INSERT INTO findings (project_id, title, description, severity, status, cwe, cve, cvss_vector, cvss_score,
                               remediation, \"references\", host_id, item_id, execution_id, source, evidence_text)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'alert', ?14)",
        params![
            project_id,
            title,
            template_str(tmpl, "description"),
            severity,
            template_str(tmpl, "cwe"),
            template_str(tmpl, "cve"),
            template_str(tmpl, "cvss_vector"),
            tmpl.get("cvss_score").and_then(Value::as_f64),
            template_str(tmpl, "remediation"),
            references,
            host_id,
            item_id,
            execution_id,
            matched,
        ],
    )?;
    Ok(vec![c.last_insert_rowid()])
}
