//! FTS5 trigram + LIKE + regex search. Owned by Task 15.
//!
//! Plain mode is a case-insensitive substring match. Queries of 3+ chars use the trigram
//! FTS5 indexes; 1-2 chars fall back to `LIKE ... ESCAPE` (trigram needs 3 chars). Regex mode
//! cannot use an index: rows are streamed newest/lowest id first and scanned in Rust.
//! Callers should run this off the UI thread (it can scan big tables).

use crate::model::{DiscoveredFile, Host};
use anyhow::{Result, bail};
use regex::{Regex, RegexBuilder};
use rusqlite::{Connection, Row, ToSql};

const MAX_QUERY_CHARS: usize = 200;
const MAX_LIMIT: i64 = 2000;
const MAX_SNIPPETS_PER_EXECUTION: usize = 10;
const SNIPPET_CONTEXT_CHARS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Logs,
    Files,
    Hosts,
}

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub logs: Vec<LogHit>,
    pub files: Vec<DiscoveredFile>,
    pub hosts: Vec<Host>,
}

impl SearchResults {
    /// Number of result rows: matching executions, files and hosts.
    pub fn total(&self) -> usize {
        self.logs.len() + self.files.len() + self.hosts.len()
    }
}

/// One matching line or snippet. Plain mode: 40-char window around the first occurrence in the
/// field. Regex mode: the whole line of each match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogMatch {
    pub field: String,
    pub text: String,
}

/// One execution with its matches (field order command, stdout, stderr; at most 10 in total).
#[derive(Debug, Clone)]
pub struct LogHit {
    pub execution_id: i64,
    pub item_id: i64,
    pub item_name: String,
    pub host_id: Option<i64>,
    pub command: String,
    pub matches: Vec<LogMatch>,
}

/// Parses a CSV scope list ("logs,files"): entries trimmed, empties dropped, unknown name is an
/// error. An empty string gives an empty list (search then returns nothing).
pub fn parse_scopes(csv: &str) -> Result<Vec<Scope>> {
    let mut scopes = Vec::new();
    let mut unknown = Vec::new();
    for name in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match name {
            "logs" => scopes.push(Scope::Logs),
            "files" => scopes.push(Scope::Files),
            "hosts" => scopes.push(Scope::Hosts),
            other => unknown.push(other),
        }
    }
    if !unknown.is_empty() {
        unknown.sort_unstable();
        bail!("Unknown search scope: {unknown:?}");
    }
    Ok(scopes)
}

enum Matcher {
    /// `param` is the FTS phrase (3+ chars) or the escaped LIKE pattern (1-2 chars).
    Plain { query: String, param: String, fts: bool },
    Regex(Regex),
}

impl Matcher {
    fn new(q: &str, regex: bool) -> Result<Matcher> {
        if regex {
            let re = RegexBuilder::new(q)
                .case_insensitive(true)
                .multi_line(true)
                .build()
                .map_err(|e| anyhow::anyhow!("Invalid regex: {e}"))?;
            return Ok(Matcher::Regex(re));
        }
        let fts = q.chars().count() >= 3;
        let param = if fts {
            format!("\"{}\"", q.replace('"', "\"\""))
        } else {
            format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
        };
        Ok(Matcher::Plain { query: q.to_string(), param, fts })
    }

    /// SQL condition on `id_col` / `cols` using `?2`; regex mode filters in Rust instead.
    fn sql_cond(&self, fts_table: &str, id_col: &str, cols: &[&str]) -> String {
        match self {
            Matcher::Regex(_) => "1=1".to_string(),
            Matcher::Plain { fts: true, .. } => {
                format!("{id_col} IN (SELECT rowid FROM {fts_table} WHERE {fts_table} MATCH ?2)")
            }
            Matcher::Plain { fts: false, .. } => {
                let ors: Vec<String> = cols.iter().map(|c| format!(r"{c} LIKE ?2 ESCAPE '\'")).collect();
                format!("({})", ors.join(" OR "))
            }
        }
    }

    fn param(&self) -> &str {
        match self {
            Matcher::Plain { param, .. } => param,
            Matcher::Regex(_) => "",
        }
    }

    /// SQL LIMIT: plain mode lets SQLite cut the rows, regex mode counts matches in Rust.
    fn sql_limit(&self, limit: i64) -> i64 {
        match self {
            Matcher::Plain { .. } => limit,
            Matcher::Regex(_) => -1,
        }
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Matcher::Regex(re) => re.is_match(text),
            Matcher::Plain { .. } => true,
        }
    }
}

/// Project search over the given scopes (empty = empty results). `q` is 1..=200 chars (not
/// trimmed), `limit` 1..=2000 (per bucket).
pub fn search(c: &Connection, project_id: i64, q: &str, scopes: &[Scope], regex: bool, limit: i64) -> Result<SearchResults> {
    let n = q.chars().count();
    if n == 0 || n > MAX_QUERY_CHARS {
        bail!("Query must be 1 to {MAX_QUERY_CHARS} characters");
    }
    if !(1..=MAX_LIMIT).contains(&limit) {
        bail!("Limit must be 1 to {MAX_LIMIT}");
    }
    let m = Matcher::new(q, regex)?;
    let mut out = SearchResults::default();
    if scopes.contains(&Scope::Logs) {
        out.logs = search_logs(c, project_id, &m, limit)?;
    }
    if scopes.contains(&Scope::Files) {
        out.files = search_files(c, project_id, &m, limit)?;
    }
    if scopes.contains(&Scope::Hosts) {
        out.hosts = search_hosts(c, project_id, &m, limit)?;
    }
    Ok(out)
}

/// Runs `sql` (params: ?1 project, ?2 matcher param, ?3 SQL limit) and keeps rows that `accept`,
/// stopping after `limit` kept rows.
fn collect<T>(
    c: &Connection,
    sql: &str,
    project_id: i64,
    m: &Matcher,
    limit: i64,
    mut accept: impl FnMut(&Row) -> Result<Option<T>>,
) -> Result<Vec<T>> {
    let mut stmt = c.prepare(sql)?;
    let (param, sql_limit) = (m.param(), m.sql_limit(limit));
    let params: [&dyn ToSql; 3] = [&project_id, &param, &sql_limit];
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while out.len() < limit as usize {
        let Some(row) = rows.next()? else { break };
        if let Some(item) = accept(row)? {
            out.push(item);
        }
    }
    Ok(out)
}

fn search_logs(c: &Connection, project_id: i64, m: &Matcher, limit: i64) -> Result<Vec<LogHit>> {
    // Items/groups in the trash and soft-deleted executions are hidden (F24); executions of
    // deleted hosts or without a host stay searchable.
    let sql = format!(
        "SELECT e.id, e.item_id, i.name, e.host_id, e.command, e.stdout, e.stderr
         FROM executions e
         JOIN checklist_items i ON i.id = e.item_id
         JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id = ?1 AND g.is_trashed = 0 AND i.is_trashed = 0 AND e.deleted_at IS NULL
           AND {}
         ORDER BY e.id DESC LIMIT ?3",
        m.sql_cond("executions_fts", "e.id", &["e.command", "e.stdout", "e.stderr"])
    );
    collect(c, &sql, project_id, m, limit, |r| {
        let command: String = r.get(4)?;
        let fields = [("command", Some(command.clone())), ("stdout", r.get(5)?), ("stderr", r.get(6)?)];
        let matches = log_matches(m, &fields);
        if matches.is_empty() {
            return Ok(None);
        }
        Ok(Some(LogHit {
            execution_id: r.get(0)?,
            item_id: r.get(1)?,
            item_name: r.get(2)?,
            host_id: r.get(3)?,
            command,
            matches,
        }))
    })
}

/// Matches in field order, at most 10 in total.
fn log_matches(m: &Matcher, fields: &[(&str, Option<String>)]) -> Vec<LogMatch> {
    let mut found = Vec::new();
    for (field, content) in fields {
        let Some(content) = content.as_deref().filter(|s| !s.is_empty()) else { continue };
        let room = MAX_SNIPPETS_PER_EXECUTION - found.len();
        let texts: Vec<String> = match m {
            Matcher::Regex(re) => re
                .find_iter(content)
                .take(room)
                .map(|hit| whole_line(content, hit.start(), hit.end()))
                .collect(),
            Matcher::Plain { query, .. } => plain_snippet(content, query).into_iter().collect(),
        };
        found.extend(texts.into_iter().map(|text| LogMatch { field: field.to_string(), text }));
        if found.len() >= MAX_SNIPPETS_PER_EXECUTION {
            break;
        }
    }
    found
}

/// The full line(s) containing the match, trimmed.
fn whole_line(content: &str, start: usize, end: usize) -> String {
    let line_start = content[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = content[end..].find('\n').map_or(content.len(), |i| end + i);
    content[line_start..line_end].trim().to_string()
}

/// First case-insensitive occurrence with 40 chars of context on each side and `...` markers.
fn plain_snippet(content: &str, query: &str) -> Option<String> {
    let lower = content.to_lowercase();
    let byte_idx = lower.find(&query.to_lowercase())?;
    let idx = lower[..byte_idx].chars().count();
    let chars: Vec<char> = content.chars().collect();
    let end = (idx + query.chars().count() + SNIPPET_CONTEXT_CHARS).min(chars.len());
    let start = idx.saturating_sub(SNIPPET_CONTEXT_CHARS).min(end);
    let mut s = chars[start..end].iter().collect::<String>().trim().to_string();
    if start > 0 {
        s.insert_str(0, "...");
    }
    if end < chars.len() {
        s.push_str("...");
    }
    Some(s)
}

fn search_files(c: &Connection, project_id: i64, m: &Matcher, limit: i64) -> Result<Vec<DiscoveredFile>> {
    // Only live hosts of the project (F24), ordered by id (F25).
    let sql = format!(
        "SELECT f.* FROM discovered_files f JOIN hosts h ON h.id = f.host_id
         WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND {}
         ORDER BY f.id LIMIT ?3",
        m.sql_cond("files_fts", "f.id", &["f.name", "f.path"])
    );
    collect(c, &sql, project_id, m, limit, |r| {
        let (name, path): (String, String) = (r.get("name")?, r.get("path")?);
        if m.is_match(&name) || m.is_match(&path) {
            return Ok(Some(DiscoveredFile::from_row(r)?));
        }
        Ok(None)
    })
}

fn search_hosts(c: &Connection, project_id: i64, m: &Matcher, limit: i64) -> Result<Vec<Host>> {
    let sql = format!(
        "SELECT h.* FROM hosts h
         WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND {}
         ORDER BY h.id LIMIT ?3",
        m.sql_cond("hosts_fts", "h.id", &["h.ip_address", "h.hostname", "h.fqdn", "h.notes"])
    );
    collect(c, &sql, project_id, m, limit, |r| {
        // NULL fields are skipped, not searched as the text "None".
        for col in ["ip_address", "hostname", "fqdn", "notes"] {
            if r.get::<_, Option<String>>(col)?.is_some_and(|v| m.is_match(&v)) {
                return Ok(Some(Host::from_row(r)?));
            }
        }
        Ok(None)
    })
}
