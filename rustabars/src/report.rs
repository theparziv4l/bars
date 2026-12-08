//! Markdown report. Port of `_generate_markdown_report` / `generate_report` in api/reports.py,
//! with the F26 fixes: title-block lines separated, no "..." after short commands, findings
//! A-Z by title within a severity, soft-deleted executions left out.

use crate::db::Paths;
use crate::model::{Evidence, Execution, ExecStatus, Finding, Host, Project, Service, Severity};
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

/// Report with the execution history included.
pub fn markdown(c: &Connection, project_id: i64) -> Result<String> {
    markdown_with(c, project_id, true)
}

/// `include_logs` controls the "Execution History" sub-section under each host.
pub fn markdown_with(c: &Connection, project_id: i64, include_logs: bool) -> Result<String> {
    let now: String = c.query_row("SELECT strftime('%Y-%m-%d %H:%M:%S','now')", [], |r| r.get(0))?;
    render(c, project_id, include_logs, &now)
}

/// Writes `<data>/reports/report_p<id>_<safe name>_<UTC YYYYmmdd_HHMMSS>.md` and returns its path.
pub fn generate(c: &Connection, paths: &Paths, project_id: i64) -> Result<PathBuf> {
    generate_with(c, paths, project_id, true)
}

pub fn generate_with(c: &Connection, paths: &Paths, project_id: i64, include_logs: bool) -> Result<PathBuf> {
    let content = markdown_with(c, project_id, include_logs)?;
    let name: String = c.query_row("SELECT name FROM projects WHERE id = ?1", [project_id], |r| r.get(0))?;
    let stamp: String = c.query_row("SELECT strftime('%Y%m%d_%H%M%S','now')", [], |r| r.get(0))?;
    let safe: String = name
        .chars()
        .map(|ch| if ch.is_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
        .take(60)
        .collect();
    let safe = if safe.is_empty() { "project".to_string() } else { safe };

    let dir = paths.reports_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(format!("report_p{project_id}_{safe}_{stamp}.md"));
    std::fs::write(&path, content).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Past reports of one project (`report_p<id>_*.md`), newest first.
pub fn list(paths: &Paths, project_id: i64) -> Result<Vec<PathBuf>> {
    let dir = paths.reports_dir();
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let prefix = format!("report_p{project_id}_");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".md") {
            let mtime = entry.metadata()?.modified()?;
            found.push((mtime, name, entry.path()));
        }
    }
    // The file name ends in a UTC timestamp, so it breaks mtime ties newest-first too.
    found.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
    Ok(found.into_iter().map(|f| f.2).collect())
}

fn render(c: &Connection, project_id: i64, include_logs: bool, now: &str) -> Result<String> {
    let project = c
        .query_row("SELECT * FROM projects WHERE id = ?1", [project_id], Project::from_row)
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => anyhow!("project {project_id} not found"),
            e => e.into(),
        })?;
    let hosts = query(c, "SELECT * FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY id", project_id, Host::from_row)?;
    let mut findings = query(
        c,
        "SELECT * FROM findings WHERE project_id = ?1 AND deleted_at IS NULL AND status != 'false_positive'",
        project_id,
        Finding::from_row,
    )?;
    // Severity descending, title A-Z (F26; Python ran both descending), case-sensitive.
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then_with(|| a.title.cmp(&b.title)).then(a.id.cmp(&b.id)));

    let mut rollup: HashMap<Severity, usize> = HashMap::new();
    for f in &findings {
        *rollup.entry(f.severity).or_default() += 1;
    }
    let count = |s: Severity| rollup.get(&s).copied().unwrap_or(0);

    let mut evidence: HashMap<i64, Vec<Evidence>> = HashMap::new();
    for e in query(
        c,
        "SELECT * FROM evidence WHERE project_id = ?1 AND deleted_at IS NULL AND finding_id IS NOT NULL ORDER BY id",
        project_id,
        Evidence::from_row,
    )? {
        evidence.entry(e.finding_id.unwrap_or_default()).or_default().push(e);
    }

    let label: HashMap<i64, String> = hosts.iter().map(|h| (h.id, display_name(h))).collect();
    let mut out: Vec<String> = Vec::new();
    let mut add = |lines: &[&str]| out.extend(lines.iter().map(|l| l.to_string()));

    add(&[&format!("# Penetration Test Report: {}", project.name), ""]);
    add(&[&format!("**Generated:** {now} UTC"), ""]);
    add(&[&format!("**Project Created:** {}", project.created_at.chars().take(10).collect::<String>()), ""]);
    add(&[&format!("**Status:** {}", project.status), ""]);
    add(&["---", "", "## Executive Summary", ""]);
    add(&[&exec_summary(&project.name, &findings, &count), ""]);
    add(&["### Findings by Severity", "", "| Critical | High | Medium | Low | Info | Total |", "|----------|------|--------|-----|------|-------|"]);
    add(&[
        &format!(
            "| {} | {} | {} | {} | {} | {} |",
            count(Severity::Critical),
            count(Severity::High),
            count(Severity::Medium),
            count(Severity::Low),
            count(Severity::Info),
            findings.len()
        ),
        "",
        "---",
        "",
        "## Scope",
        "",
    ]);

    for (key, heading) in [
        ("ips", "IP Addresses"),
        ("cidrs", "Network Ranges"),
        ("fqdns", "Domains"),
        ("hostnames", "Hostnames"),
        ("exclusions", "Exclusions (Out of Scope)"),
    ] {
        let values = project.scope.get(key).and_then(Value::as_array).filter(|v| !v.is_empty());
        if let Some(values) = values {
            add(&[&format!("### {heading}")]);
            for v in values {
                add(&[&format!("- {}", py_str(v))]);
            }
            add(&[""]);
        }
    }

    add(&["---", "", "## Findings", ""]);
    if findings.is_empty() {
        add(&["_No findings recorded._", ""]);
    }
    for f in &findings {
        let sev = severity_label(f.severity);
        add(&[&format!("### [{sev}] {}", f.title), ""]);
        let mut meta = vec![format!("**Severity:** {sev}"), format!("**Status:** {}", f.status)];
        if let Some(host) = f.host_id.and_then(|id| label.get(&id)) {
            meta.push(format!("**Affected:** {host}"));
        }
        if let Some(score) = f.cvss_score.filter(|s| *s != 0.0) {
            meta.push(format!("**CVSS:** {score:?}"));
        }
        for tag in [&f.cwe, &f.cve].into_iter().flatten().filter(|t| !t.is_empty()) {
            meta.push(format!("**{tag}**"));
        }
        if f.occurrences > 1 {
            meta.push(format!("**Occurrences:** {}", f.occurrences));
        }
        add(&[&meta.join(" · "), ""]);
        if let Some(d) = non_empty(&f.description) {
            add(&[d, ""]);
        }
        if let Some(e) = non_empty(&f.evidence_text) {
            add(&["**Evidence:**", "", "```", e.trim(), "```", ""]);
        }
        if let Some(r) = non_empty(&f.remediation) {
            add(&["**Remediation:**", "", r, ""]);
        }
        if let Some(refs) = f.references.as_array().filter(|r| !r.is_empty()) {
            let refs: Vec<String> = refs.iter().map(py_str).collect();
            add(&[&format!("**References:** {}", refs.join(", ")), ""]);
        }
        if let Some(evs) = evidence.get(&f.id) {
            add(&["**Evidence Attachments:**", ""]);
            for ev in evs {
                let name = non_empty(&ev.caption).or(non_empty(&ev.filename));
                if ev.kind == "screenshot" && non_empty(&ev.local_path).is_some() {
                    let file = ev.filename.as_deref().unwrap_or("None");
                    add(&[&format!("- 🖼️ {} (`{file}`)", name.unwrap_or("screenshot"))]);
                } else if let Some(content) = non_empty(&ev.content) {
                    let excerpt: String = content.trim().chars().take(2000).collect();
                    add(&[&format!("- {}:", non_empty(&ev.caption).unwrap_or("excerpt")), "", "```", &excerpt, "```"]);
                } else {
                    add(&[&format!("- 📎 {}", name.unwrap_or("attachment"))]);
                }
            }
            add(&[""]);
        }
        add(&[""]);
    }

    add(&["---", "", "## Discovered Hosts", ""]);
    for host in &hosts {
        add(&[&format!("### {}", display_name(host)), ""]);
        if let Some(ip) = non_empty(&host.ip_address) {
            add(&[&format!("- **IP:** {ip}")]);
        }
        if let Some(name) = non_empty(&host.hostname) {
            add(&[&format!("- **Hostname:** {name}")]);
        }
        if let Some(os) = non_empty(&host.os_info) {
            add(&[&format!("- **OS:** {os}")]);
        }
        add(&[&format!("- **Status:** {}", host.status), ""]);

        let services = query(c, "SELECT * FROM services WHERE host_id = ?1 ORDER BY port, id", host.id, Service::from_row)?;
        if !services.is_empty() {
            add(&["#### Services", "", "| Port | Protocol | Service | Version |", "|------|----------|---------|---------|"]);
            for s in &services {
                add(&[&format!(
                    "| {} | {} | {} | {} |",
                    s.port,
                    s.protocol,
                    non_empty(&s.name).unwrap_or("-"),
                    non_empty(&s.version).unwrap_or("-")
                )]);
            }
            add(&[""]);
        }

        if include_logs {
            let execs = query(
                c,
                "SELECT * FROM executions WHERE host_id = ?1 AND deleted_at IS NULL ORDER BY created_at, id",
                host.id,
                Execution::from_row,
            )?;
            if !execs.is_empty() {
                add(&["#### Execution History", ""]);
                for x in &execs {
                    let mark = if x.status == ExecStatus::Completed && x.exit_code == Some(0) { "✅" } else { "❌" };
                    let shown: String = x.command.chars().take(50).collect();
                    let dots = if x.command.chars().count() > 50 { "..." } else { "" };
                    add(&[&format!("- {mark} **{shown}{dots}** (v{})", x.version)]);
                    for alert in x.alerts_triggered.as_array().into_iter().flatten() {
                        add(&[&format!("  - ⚠️ Alert: {}", alert_text(alert))]);
                    }
                }
                add(&[""]);
            }
        }
    }

    let recommendation = if findings.is_empty() {
        "No remediation actions required based on current findings."
    } else {
        "Per-finding remediation guidance is provided inline in the **Findings** section above, \
         prioritized by severity. Address Critical and High findings first."
    };
    add(&["---", "", "## Recommendations", "", recommendation, "", "---", ""]);
    add(&[&format!("*Report generated by Bars v{}*", env!("CARGO_PKG_VERSION"))]);
    Ok(out.join("\n"))
}

fn query<T>(c: &Connection, sql: &str, id: i64, from_row: fn(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
    Ok(c.prepare(sql)?.query_map(params![id], from_row)?.collect::<rusqlite::Result<_>>()?)
}

fn exec_summary(name: &str, findings: &[Finding], count: &dyn Fn(Severity) -> usize) -> String {
    if findings.is_empty() {
        return format!(
            "The assessment of {name} did not identify any confirmed findings at the time of reporting. \
             Continued monitoring and periodic re-assessment are recommended."
        );
    }
    let breakdown: Vec<String> = [Severity::Critical, Severity::High, Severity::Medium, Severity::Low, Severity::Info]
        .into_iter()
        .filter(|s| count(*s) > 0)
        .map(|s| format!("{} {}", count(s), severity_label(s).to_lowercase()))
        .collect();
    let urgent = count(Severity::Critical) + count(Severity::High);
    let tail = if urgent > 0 {
        format!(
            " **{urgent}** of these are rated Critical or High and warrant prompt remediation, \
             as they present a direct path to compromise of the environment."
        )
    } else {
        String::new()
    };
    format!("The penetration test of {name} identified **{}** findings ({}).{tail}", findings.len(), breakdown.join(", "))
}

fn severity_label(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "Critical",
        Severity::High => "High",
        Severity::Medium => "Medium",
        Severity::Low => "Low",
        Severity::Info => "Informational",
    }
}

/// hostname, else fqdn, else ip, else "Host #id" (Python `Host.display_name`).
fn display_name(h: &Host) -> String {
    non_empty(&h.hostname)
        .or(non_empty(&h.fqdn))
        .or(non_empty(&h.ip_address))
        .map_or_else(|| format!("Host #{}", h.id), str::to_string)
}

/// `Some` only for a non-empty string (Python truthiness of an optional text column).
fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// Python `str(x)` for JSON list items: strings raw, anything else as JSON text.
fn py_str(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// Python printed `matched_text`; alerts written by this app carry the matching `line` instead.
fn alert_text(alert: &Value) -> String {
    ["matched_text", "line"]
        .iter()
        .find_map(|k| alert.get(k).and_then(Value::as_str))
        .unwrap_or("Unknown")
        .to_string()
}
