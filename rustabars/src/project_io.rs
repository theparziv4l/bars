//! Project export and import as one JSON document (`*.rustabars.json`).
//!
//! The document holds the live rows of one project, every column of each table, so a file from
//! an older or newer schema still loads: import keeps only the columns the target table has and
//! lets the rest take their defaults. Ids are remapped on import (nothing keeps its old id), and
//! runs that were in flight when the file was written come back cancelled. The file carries
//! credentials from variables and command output: it is written with mode 0600.

use crate::db::{self, Paths};
use crate::projects::folder_name;
use anyhow::{Context, Result, bail};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection, params, params_from_iter};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FORMAT: &str = "rustabars-project";
pub const VERSION: i64 = 1;

/// Columns never exported (the column was dropped from newer schemas).
const SKIPPED_COLUMNS: [&str; 1] = ["alerts_triggered"];

/// Tables in dependency order, with the rows of the project (`?1` is the project id).
/// Anything that would dangle in a file (rows of trashed items, of soft-deleted hosts or domains)
/// is left out, so a file never holds a reference it cannot satisfy.
fn export_tables() -> Vec<(&'static str, String)> {
    let hosts = "(SELECT id FROM hosts WHERE project_id = ?1 AND deleted_at IS NULL)";
    let domains = "(SELECT id FROM ad_domains WHERE project_id = ?1 AND deleted_at IS NULL)";
    let items = "(SELECT i.id FROM checklist_items i JOIN checklist_groups g ON g.id = i.group_id
                  WHERE g.project_id = ?1 AND g.is_trashed = 0 AND i.is_trashed = 0)";
    let flows = "(SELECT id FROM flows WHERE project_id = ?1)";
    let execs = format!("(SELECT id FROM executions WHERE deleted_at IS NULL AND item_id IN {items})");
    vec![
        ("ad_domains", "project_id = ?1 AND deleted_at IS NULL".into()),
        (
            "project_variables",
            format!(
                "project_id = ?1 AND (host_id IS NULL OR host_id IN {hosts}) AND (ad_domain_id IS NULL OR ad_domain_id IN {domains})"
            ),
        ),
        ("hosts", "project_id = ?1 AND deleted_at IS NULL".into()),
        ("services", format!("host_id IN {hosts}")),
        ("discovered_files", format!("host_id IN {hosts}")),
        ("checklist_groups", "project_id = ?1 AND is_trashed = 0".into()),
        ("checklist_items", format!("is_trashed = 0 AND id IN {items}")),
        ("flows", "project_id = ?1".into()),
        ("flow_steps", format!("flow_id IN {flows} AND checklist_item_id IN {items}")),
        ("flow_executions", format!("flow_id IN {flows}")),
        ("executions", format!("deleted_at IS NULL AND item_id IN {items}")),
        ("execution_outputs", format!("execution_id IN {execs}")),
    ]
}

/// Insert order on import: parents before the rows that point at them.
const IMPORT_ORDER: [&str; 12] = [
    "ad_domains",
    "hosts",
    "services",
    "project_variables",
    "checklist_groups",
    "checklist_items",
    "flows",
    "flow_steps",
    "flow_executions",
    "executions",
    "execution_outputs",
    "discovered_files",
];

struct Col {
    name: String,
    notnull: bool,
}

fn columns(c: &Connection, table: &str) -> Result<Vec<Col>> {
    let mut st = c.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let cols = st
        .query_map([], |r| Ok(Col { name: r.get("name")?, notnull: r.get::<_, i64>("notnull")? != 0 }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if cols.is_empty() {
        bail!("table {table} does not exist");
    }
    Ok(cols)
}

fn json_of(v: ValueRef<'_>) -> Result<Value> {
    Ok(match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(_) => bail!("binary column values cannot be exported"),
    })
}

fn read_rows(c: &Connection, table: &str, filter: &str, project_id: i64) -> Result<Vec<Value>> {
    let cols: Vec<Col> = columns(c, table)?.into_iter().filter(|c| !SKIPPED_COLUMNS.contains(&c.name.as_str())).collect();
    let select = cols.iter().map(|c| format!("\"{}\"", c.name)).collect::<Vec<_>>().join(", ");
    let mut st = c.prepare(&format!("SELECT {select} FROM \"{table}\" WHERE {filter} ORDER BY rowid"))?;
    let mut rows = st.query([project_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let mut o = Map::new();
        for (i, col) in cols.iter().enumerate() {
            o.insert(col.name.clone(), json_of(r.get_ref(i)?)?);
        }
        out.push(Value::Object(o));
    }
    Ok(out)
}

/// The live rows of a project as a document (see the module comment). Fails when the project
/// does not exist or is deleted.
pub fn export(c: &Connection, project_id: i64) -> Result<Value> {
    // One read transaction, so a run finishing mid-export cannot leave rows without their parents.
    // A caller's own transaction is left as it is. This one only reads: always end it.
    let own = c.is_autocommit();
    if own {
        c.execute_batch("BEGIN")?;
    }
    let doc = export_rows(c, project_id);
    if own {
        let _ = c.execute_batch("ROLLBACK");
    }
    doc
}

/// The folder path is the exporter's own (it names their home directory); import builds its own.
fn strip_project_path(project: &mut Value) {
    let Some(text) = project["extra_data"].as_str() else { return };
    if let Ok(Value::Object(mut extra)) = serde_json::from_str::<Value>(text)
        && extra.remove("project_path").is_some()
    {
        project["extra_data"] = json!(Value::Object(extra).to_string());
    }
}

fn export_rows(c: &Connection, project_id: i64) -> Result<Value> {
    let mut project =
        read_rows(c, "projects", "id = ?1 AND deleted_at IS NULL", project_id)?.into_iter().next().context("Project not found")?;
    strip_project_path(&mut project);
    let exported_at: String = c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| r.get(0))?;
    let mut doc = Map::new();
    doc.insert("format".into(), json!(FORMAT));
    doc.insert("version".into(), json!(VERSION));
    doc.insert("exported_at".into(), json!(exported_at));
    doc.insert("project".into(), project);
    for (table, filter) in export_tables() {
        let mut rows = read_rows(c, table, &filter, project_id)?;
        if table == "discovered_files" {
            // Downloaded copies stay on this machine, and their paths name its folders.
            for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                row.insert("local_path".into(), Value::Null);
                row.insert("downloaded_at".into(), Value::Null);
            }
        }
        doc.insert(table.into(), Value::Array(rows));
    }
    Ok(Value::Object(doc))
}

/// Pretty JSON, private to the owner, written next to the target and renamed into place.
pub fn export_to_file(c: &Connection, project_id: i64, path: &Path) -> Result<()> {
    let text = serde_json::to_string_pretty(&export(c, project_id)?)?;
    let name = path.file_name().context("export path has no file name")?.to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
    .with_context(|| format!("write {}", path.display()))
}

/// `<name>_<date>.rustabars.json` with everything but `[A-Za-z0-9._-]` in both parts turned into `_`.
pub fn default_file_name(project_name: &str, date: &str) -> String {
    let clean = |s: &str| -> String { s.chars().map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') { ch } else { '_' }).collect() };
    format!("{}_{}.rustabars.json", clean(project_name), clean(date))
}

pub fn import_file(c: &mut Connection, paths: &Paths, path: &Path) -> Result<i64> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let doc: Value = serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))?;
    import(c, paths, &doc)
}

/// Creates a new project from a document and returns its id. All or nothing: the rows go in one
/// write transaction and the project folder is made only after it commits.
pub fn import(c: &mut Connection, paths: &Paths, doc: &Value) -> Result<i64> {
    check_header(doc)?;
    let c: &Connection = c;
    let (id, folder) = db::atomic(c, "project_import", || import_rows(c, paths, doc))?;
    if let Err(e) = std::fs::create_dir_all(&folder) {
        eprintln!("Failed to create project directory {}: {e}", folder.display());
    }
    Ok(id)
}

fn check_header(doc: &Value) -> Result<()> {
    let show = |k: &str| doc.get(k).map_or_else(|| "missing".to_string(), Value::to_string);
    if doc.get("format").and_then(Value::as_str) != Some(FORMAT) {
        bail!("not a {FORMAT} file (format: {})", show("format"));
    }
    if doc.get("version").and_then(Value::as_i64) != Some(VERSION) {
        bail!("unsupported project file version {} (this build reads version {VERSION})", show("version"));
    }
    Ok(())
}

/// Old key to new key (an integer id, or a uuid string for flow runs) for each imported table.
struct Ctx<'a> {
    c: &'a Connection,
    pid: i64,
    maps: HashMap<&'static str, HashMap<String, Value>>,
}

/// Id-like JSON value (integer or string) as a map key.
fn key_of(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => n.as_i64().map(|i| i.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// The table a foreign-key column points at.
fn fk_target(col: &str) -> Option<&'static str> {
    Some(match col {
        "ad_domain_id" | "parent_domain_id" => "ad_domains",
        "host_id" => "hosts",
        "service_id" => "services",
        "group_id" => "checklist_groups",
        "checklist_item_id" | "item_id" => "checklist_items",
        "flow_id" => "flows",
        "execution_id" => "executions",
        _ => return None,
    })
}

impl Ctx<'_> {
    fn mapped(&self, table: &str, v: &Value) -> Option<Value> {
        self.maps.get(table)?.get(&key_of(v)?).cloned()
    }

    /// New value of a foreign key. A reference the file cannot satisfy is an error for a NOT NULL
    /// column and becomes NULL otherwise.
    fn remap(&self, table: &str, col: &Col, v: &Value) -> Result<Value> {
        if v.is_null() {
            return Ok(Value::Null);
        }
        match self.mapped(table, v) {
            Some(new) => Ok(new),
            None if col.notnull => bail!("{table} row {v} referenced by {} is not in the file", col.name),
            None => Ok(Value::Null),
        }
    }

    /// Inserts one row (only the columns the table has, never `id` unless given) and returns its key.
    fn insert(&self, table: &str, cols: &[Col], row: &Map<String, Value>, id: Option<&str>) -> Result<Value> {
        let mut names = Vec::new();
        let mut values: Vec<Sql> = Vec::new();
        if let Some(id) = id {
            names.push("\"id\"".to_string());
            values.push(Sql::Text(id.into()));
        }
        for col in cols.iter().filter(|c| c.name != "id") {
            // Whatever the file says, a row belongs to the new project, and a reference is a row
            // this import created or NULL: a missing key must never fall back to a column default
            // (NULL project_id means library template).
            let raw = row.get(&col.name);
            let v = if col.name == "project_id" {
                json!(self.pid)
            } else if let Some(target) = fk_target(&col.name) {
                self.remap(target, col, raw.unwrap_or(&Value::Null))?
            } else if matches!((table, col.name.as_str()), ("checklist_groups" | "flows", "is_template" | "is_default_import")) {
                json!(0) // imported rows are never library templates
            } else if let Some(raw) = raw {
                raw.clone()
            } else {
                continue;
            };
            if v.is_null() && col.notnull {
                continue; // the column default applies
            }
            names.push(format!("\"{}\"", col.name));
            values.push(sql_of(&v));
        }
        let sql = if names.is_empty() {
            format!("INSERT INTO \"{table}\" DEFAULT VALUES")
        } else {
            let marks = vec!["?"; names.len()].join(", ");
            format!("INSERT INTO \"{table}\" ({}) VALUES ({marks})", names.join(", "))
        };
        self.c.execute(&sql, params_from_iter(values)).with_context(|| format!("insert into {table}"))?;
        Ok(id.map_or_else(|| json!(self.c.last_insert_rowid()), |id| json!(id)))
    }
}

fn sql_of(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::Number(n) => n.as_i64().map_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0)), Sql::Integer),
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

fn import_rows(c: &Connection, paths: &Paths, doc: &Value) -> Result<(i64, PathBuf)> {
    let project = doc.get("project").and_then(Value::as_object).context("file has no project")?;
    let name = project.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).context("project has no name")?;
    let name = unique_name(c, name)?;

    // The project row. Its extra_data is kept apart from the old `project_path`, which is set below.
    let mut row = project.clone();
    row.insert("name".into(), json!(name));
    row.insert("deleted_at".into(), Value::Null);
    let mut extra = match row.get("extra_data") {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_default(),
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    extra.remove("project_path");
    row.insert("extra_data".into(), json!(Value::Object(extra.clone()).to_string()));
    let mut cx = Ctx { c, pid: 0, maps: HashMap::new() };
    let pid = cx.insert("projects", &columns(c, "projects")?, &row, None)?.as_i64().context("project id")?;
    cx.pid = pid;

    let mut folder = paths.projects.join(folder_name(&name));
    if folder.exists() {
        folder = paths.projects.join(format!("{}-{pid}", folder_name(&name)));
    }
    extra.insert("project_path".into(), json!(folder.to_string_lossy()));
    c.execute("UPDATE projects SET extra_data = ?1 WHERE id = ?2", params![Value::Object(extra).to_string(), pid])?;

    for table in IMPORT_ORDER {
        let rows = match doc.get(table) {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(a)) => a.as_slice(),
            Some(_) => bail!("{table} is not a list"),
        };
        import_table(&mut cx, table, rows)?;
    }
    Ok((pid, folder))
}

/// `name`, else `name (imported)`, `name (imported 2)`, ... the first no live project has.
fn unique_name(c: &Connection, name: &str) -> Result<String> {
    let taken = |n: &str| -> Result<bool> {
        Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM projects WHERE name = ?1 AND deleted_at IS NULL)", [n], |r| r.get(0))?)
    };
    if !taken(name)? {
        return Ok(name.to_string());
    }
    let mut candidate = format!("{name} (imported)");
    let mut n = 2;
    while taken(&candidate)? {
        candidate = format!("{name} (imported {n})");
        n += 1;
    }
    Ok(candidate)
}

/// Old key of the row of the same table that must be inserted first, if any.
fn same_table_dep(table: &str, row: &Map<String, Value>) -> Option<String> {
    match table {
        "ad_domains" => row.get("parent_domain_id").and_then(key_of),
        "executions" => parent_execution(row).and_then(|v| key_of(&v)),
        _ => None,
    }
}

/// `variables_used.parent_execution_id` of a batch child run (the link to its batch parent).
fn parent_execution(row: &Map<String, Value>) -> Option<Value> {
    let used = match row.get("variables_used")? {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    used.get("parent_execution_id").filter(|v| !v.is_null()).cloned()
}

/// Per-table changes applied to a row before it is inserted. Returns the explicit id, if the
/// table's ids are generated here (flow runs get a fresh uuid like the engine's).
fn prepare(cx: &Ctx, table: &str, row: &mut Map<String, Value>) -> Result<Option<String>> {
    let cancel = |row: &mut Map<String, Value>, open: &[&str]| {
        if row.get("status").and_then(Value::as_str).is_some_and(|s| open.contains(&s)) {
            row.insert("status".into(), json!("cancelled"));
        }
    };
    match table {
        "flow_executions" => {
            cancel(row, &["pending", "running", "paused"]);
            let id: String = cx.c.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
            Ok(Some(id))
        }
        "executions" => {
            cancel(row, &["pending", "running"]);
            // A flow run id; anything the file does not hold is dropped.
            if let Some(v) = row.get("flow_execution_id").filter(|v| !v.is_null()) {
                let new = cx.mapped("flow_executions", v).unwrap_or(Value::Null);
                row.insert("flow_execution_id".into(), new);
            }
            if let Some(parent) = parent_execution(row) {
                let mut used: Value = match row.get("variables_used") {
                    Some(Value::String(s)) => serde_json::from_str(s)?,
                    Some(other) => other.clone(),
                    None => unreachable!("parent_execution found it"),
                };
                match cx.mapped("executions", &parent) {
                    Some(new) => used["parent_execution_id"] = new,
                    None => {
                        used.as_object_mut().map(|o| o.remove("parent_execution_id"));
                    }
                }
                row.insert("variables_used".into(), json!(used.to_string()));
            }
            Ok(None)
        }
        "project_variables" => {
            // A variable scoped to a host or domain the file lacks would become a global one.
            for col in ["host_id", "ad_domain_id"] {
                if row.get(col).is_some_and(|v| !v.is_null() && cx.mapped(fk_target(col).unwrap_or_default(), v).is_none()) {
                    let key = row.get("key").and_then(Value::as_str).unwrap_or("?");
                    bail!("variable {key:?} is scoped to a {col} that is not in the file");
                }
            }
            Ok(None)
        }
        "discovered_files" => {
            // File contents are not in the export.
            row.insert("local_path".into(), Value::Null);
            row.insert("downloaded_at".into(), Value::Null);
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn import_table(cx: &mut Ctx, table: &'static str, rows: &[Value]) -> Result<()> {
    let cols = columns(cx.c, table)?;
    let mut keyed = Vec::new();
    for v in rows {
        let row = v.as_object().with_context(|| format!("{table} holds a row that is not an object"))?;
        let key = row.get("id").and_then(key_of).with_context(|| format!("{table} row without an id"))?;
        keyed.push((key, row));
    }
    for i in insert_order(table, &keyed)? {
        let (key, row) = &keyed[i];
        let mut row = (*row).clone();
        let id = prepare(cx, table, &mut row)?;
        let new = cx.insert(table, &cols, &row, id.as_deref())?;
        cx.maps.entry(table).or_default().insert(key.clone(), new);
    }
    Ok(())
}

/// Indexes of `rows` in insert order: file order, except that a row whose parent (a row of the same
/// table in the file) has not been inserted yet waits and goes right after it. Linear in the
/// number of rows. A parent that is not in the file is no dependency (the link becomes NULL or is
/// dropped); rows that wait on each other, or on themselves, are refused.
fn insert_order(table: &str, rows: &[(String, &Map<String, Value>)]) -> Result<Vec<usize>> {
    let index: HashMap<&str, usize> = rows.iter().enumerate().map(|(i, (k, _))| (k.as_str(), i)).collect();
    let parents: Vec<Option<usize>> =
        rows.iter().map(|(_, row)| same_table_dep(table, row).and_then(|d| index.get(d.as_str()).copied())).collect();
    let mut waiting: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut done = vec![false; rows.len()];
    let mut order = Vec::with_capacity(rows.len());
    for (start, &parent) in parents.iter().enumerate() {
        if let Some(p) = parent.filter(|&p| p == start || !done[p]) {
            waiting.entry(p).or_default().push(start);
            continue;
        }
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            done[i] = true;
            order.push(i);
            if let Some(children) = waiting.remove(&i) {
                stack.extend(children.into_iter().rev());
            }
        }
    }
    if let Some(stuck) = (0..rows.len()).find(|&i| !done[i]) {
        bail!("{table} rows refer to each other as parents in a cycle (row {})", rows[stuck].0);
    }
    Ok(order)
}
