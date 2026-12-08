//! Local browse, discovered-file tree, SMB fetch (path guards). Owned by Task 8.
//!
//! Port of `api/files.py`. Every guard of the Python endpoint is kept: remote path
//! components are checked by [`path_parts`], the local destination must stay under
//! `<project>/files` (realpath containment), and values embedded in smbclient's `-c`
//! script go through [`smb_arg`]. smbclient is spawned with an argument vector (no
//! shell); the password travels in a 0600 temp authfile (F20), never on argv.

use crate::db::Paths;
use crate::model::DiscoveredFile;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicU64, Ordering};

// ---------------------------------------------------------------- local browse

/// One row of the in-app file picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Byte size for regular files, None for directories and special files.
    pub size: Option<u64>,
}

/// Lists a local directory: no dotfiles, unreadable entries skipped, directories first,
/// then case-insensitive name order. Entry paths are under the resolved directory.
pub fn browse(dir: &Path) -> Result<Vec<Entry>> {
    let target = dir.canonicalize().map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => anyhow::anyhow!("Permission denied"),
        _ => anyhow::anyhow!("Path not found"),
    })?;
    if !target.is_dir() {
        bail!("Not a directory");
    }
    let read = std::fs::read_dir(&target).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => anyhow::anyhow!("Permission denied"),
        _ => anyhow::anyhow!("Cannot read directory: {e}"),
    })?;
    let mut names: Vec<_> = read.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    names.sort();
    let mut entries = Vec::new();
    for name in names {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let full = target.join(&name);
        let Ok(meta) = std::fs::metadata(&full) else { continue };
        entries.push(Entry {
            name,
            path: full,
            is_dir: meta.is_dir(),
            size: meta.is_file().then_some(meta.len()),
        });
    }
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(entries)
}

// ---------------------------------------------------------------- guards

/// Splits a remote path into safe local components: rejects NUL, treats `\` as `/`,
/// drops empty and `.` parts, rejects any `..`.
pub fn path_parts(value: &str, what: &str) -> Result<Vec<String>> {
    if value.contains('\0') {
        bail!("Invalid {what}");
    }
    let parts: Vec<String> =
        value.replace('\\', "/").split('/').filter(|p| !p.is_empty() && *p != ".").map(String::from).collect();
    if parts.iter().any(|p| p == "..") {
        bail!("Invalid {what}");
    }
    Ok(parts)
}

/// Double-quotes one argument for smbclient's own `-c` parser. smbclient splits `-c` on
/// `;`, has a `!cmd` local-shell escape and cannot escape `"` inside quotes, so such
/// values are refused outright.
pub fn smb_arg(value: &str) -> Result<String> {
    if value.chars().any(|c| matches!(c, '"' | ';' | '\0' | '\r' | '\n')) {
        bail!("Name contains characters not allowed in an SMB command");
    }
    Ok(format!("\"{value}\""))
}

/// Full smbclient argv (program first): `smbclient //host/share -A <authfile> -c 'get "remote" "local"'`.
/// `remote` is the backslash-joined remote path. Validates both script arguments, so call
/// it before running or creating anything.
pub fn smb_command(authfile: &Path, host: &str, share: &str, remote: &str, local: &Path) -> Result<Vec<String>> {
    let script = format!("get {} {}", smb_arg(remote)?, smb_arg(&local.to_string_lossy())?);
    Ok(vec![
        "smbclient".into(),
        format!("//{host}/{share}"),
        "-A".into(),
        authfile.to_string_lossy().into_owned(),
        "-c".into(),
        script,
    ])
}

/// Python's `os.path.realpath`: resolves symlinks of the existing part of the path and
/// appends the rest (which may not exist yet) lexically.
fn realpath(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut norm = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::ParentDir => {
                norm.pop();
            }
            Component::CurDir => {}
            c => norm.push(c),
        }
    }
    let mut existing = norm.as_path();
    let mut tail = Vec::new();
    let mut real = loop {
        match existing.canonicalize() {
            Ok(c) => break c,
            Err(_) => match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    tail.push(name.to_owned());
                    existing = parent;
                }
                _ => break existing.to_path_buf(),
            },
        }
    };
    real.extend(tail.iter().rev());
    real
}

// ---------------------------------------------------------------- SMB fetch

/// Default smbclient deadline, as Python's `execute_sync(timeout=60)`.
pub const SMB_TIMEOUT: Duration = Duration::from_secs(60);

/// What to download. `dir` and `name` are the discovered file's `path` and `name` columns.
pub struct Fetch<'a> {
    pub host_id: i64,
    pub share: &'a str,
    pub dir: &'a str,
    pub name: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    pub domain: Option<&'a str>,
    /// Deadline for the smbclient run (Python used 60 s).
    pub timeout: Duration,
}

/// `projects.extra_data.project_path` unless empty or containing `$`, else
/// `<projects base>/<sanitized project name>` (Python `resolve_project_path`).
fn project_dir(c: &Connection, project_id: i64, paths: &Paths) -> Result<PathBuf> {
    let (name, extra): (String, String) = c
        .query_row("SELECT name, extra_data FROM projects WHERE id = ?1", params![project_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .context("Project not found")?;
    let stored = serde_json::from_str::<Value>(&extra)
        .ok()
        .and_then(|v| v.get("project_path")?.as_str().map(String::from))
        .filter(|s| !s.is_empty() && !s.contains('$'));
    if let Some(s) = stored {
        return Ok(PathBuf::from(s));
    }
    if name.is_empty() {
        bail!("Project name cannot be empty");
    }
    let mut safe = String::new();
    for ch in name.chars() {
        let ch = if ch.is_ascii_alphanumeric() || ch == '-' { ch } else { '_' };
        if ch != '_' || !safe.ends_with('_') {
            safe.push(ch);
        }
    }
    let safe = safe.trim_matches('_');
    Ok(paths.projects.join(if safe.is_empty() { "unnamed_project" } else { safe }))
}

/// Temp authfile that deletes itself on drop.
struct AuthFile(PathBuf);

impl AuthFile {
    fn create(dir: &Path, f: &Fetch) -> Result<AuthFile> {
        static N: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = dir.join(format!("smb-{}-{}-{nanos}.auth", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        // create_new = O_EXCL: never follows a planted symlink or reuses an existing file.
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        let guard = AuthFile(path);
        let mut body = format!("username = {}\npassword = {}\n", f.user, f.password);
        if let Some(d) = f.domain.filter(|d| !d.is_empty()) {
            body.push_str(&format!("domain = {d}\n"));
        }
        file.write_all(body.as_bytes())?;
        Ok(guard)
    }
}

impl Drop for AuthFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Downloads one remote file into `<project>/files/<host>/<share>/<dirs>/<name>` with
/// `program` (smbclient). Blocking: call it off the UI thread. Returns the local path;
/// the caller records it with [`record_download`]. Every guard runs before any file,
/// directory or process is created.
pub fn fetch_with(program: &Path, c: &Connection, paths: &Paths, f: &Fetch) -> Result<PathBuf> {
    if f.user.is_empty() {
        bail!("No SMB credentials configured. Set credentials in Files tab settings or configure AD domain variables.");
    }
    // The authfile is line based: a newline would let a value inject further fields.
    for v in [f.user, f.password, f.domain.unwrap_or("")] {
        if v.contains(['\0', '\r', '\n']) {
            bail!("SMB credentials contain characters not allowed in an authentication file");
        }
    }

    let non_empty = |s: Option<String>| s.filter(|s| !s.is_empty());
    let (project_id, ip, hostname): (i64, Option<String>, Option<String>) = c
        .query_row(
            "SELECT project_id, ip_address, hostname FROM hosts WHERE id = ?1 AND deleted_at IS NULL",
            params![f.host_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("Host not found")?;
    let (ip, hostname) = (non_empty(ip), non_empty(hostname));
    let host_identifier = ip.clone().or(hostname.clone()).unwrap_or_else(|| format!("host_{}", f.host_id));
    let target_host = ip.or(hostname).context("Host has no address")?;

    // Every component comes from the target (or a peer): refuse '..', separators, NUL and
    // keep the result inside <project_path>/files.
    let host_part = path_parts(&host_identifier, "host")?;
    let share_part = path_parts(if f.share.is_empty() { "unknown" } else { f.share }, "share name")?;
    let dir_parts = path_parts(f.dir, "remote path")?;
    let name_parts = path_parts(f.name, "file name")?;
    if host_part.len() != 1 || share_part.len() != 1 || name_parts.len() != 1 {
        bail!("Invalid host, share or file name");
    }
    let base_dir = realpath(&project_dir(c, project_id, paths)?.join("files"));
    let mut wanted = base_dir.clone();
    wanted.extend(host_part.iter().chain(&share_part).chain(&dir_parts));
    let local_dir = realpath(&wanted);
    let local_file = local_dir.join(&name_parts[0]);
    if !local_dir.starts_with(&base_dir) {
        bail!("Path escapes the project files directory");
    }
    if std::fs::symlink_metadata(&local_file).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("Refusing to write through a symlink: {}", local_file.display());
    }

    let remote: Vec<&str> = dir_parts.iter().chain(&name_parts).map(String::as_str).collect();
    let authfile_dir = paths.tmp_dir();
    // Build (and so validate) the command with the path the authfile will get.
    let probe = authfile_dir.join("smb-pending.auth");
    smb_command(&probe, &target_host, f.share, &remote.join("\\"), &local_file)?;

    std::fs::create_dir_all(&local_dir).with_context(|| format!("Failed to create directory {}", local_dir.display()))?;
    let auth = AuthFile::create(&authfile_dir, f)?;
    let argv = smb_command(&auth.0, &target_host, f.share, &remote.join("\\"), &local_file)?;
    let out = run_bounded(program, &argv[1..], f.timeout);
    drop(auth);
    let out = out?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = if stderr.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { stderr };
        bail!("Download failed: {}", msg.trim());
    }
    Ok(local_file)
}

/// Runs `program` with a deadline, capturing stdout and stderr. The child gets its own
/// process group; on timeout the whole group is killed and reaped, and an error is returned.
fn run_bounded(program: &Path, args: &[String], timeout: Duration) -> Result<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow::anyhow!("{} not found (is smbclient installed and on PATH?)", program.display()),
            _ => anyhow::Error::from(e).context("Failed to run smbclient"),
        })?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_t = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let err_t = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let Some(status) = status else {
        // SAFETY: plain kill(2) on the child's own process group (pgid == pid).
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
        let _ = (out_t.join(), err_t.join());
        bail!("Download timed out after {}s", timeout.as_secs());
    };
    Ok(Output { status, stdout: out_t.join().unwrap_or_default(), stderr: err_t.join().unwrap_or_default() })
}

/// Fetches `remote_path` (`dir/dir/name`, either slash) from `//host/share` with `smbclient` on PATH.
#[allow(clippy::too_many_arguments)]
pub fn fetch_smb(
    c: &Connection,
    paths: &Paths,
    host_id: i64,
    share: &str,
    remote_path: &str,
    user: &str,
    password: &str,
    domain: Option<&str>,
) -> Result<PathBuf> {
    let normalized = remote_path.replace('\\', "/");
    let (dir, name) = normalized.rsplit_once('/').unwrap_or(("", &normalized));
    fetch_with(Path::new("smbclient"), c, paths, &Fetch { host_id, share, dir, name, user, password, domain, timeout: SMB_TIMEOUT })
}

/// Stores the local copy of a discovered file (sets `local_path` and `downloaded_at`).
pub fn record_download(c: &Connection, file_id: i64, local_path: &Path) -> Result<()> {
    let n = c.execute(
        "UPDATE discovered_files SET local_path = ?1, downloaded_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = ?2",
        params![local_path.to_string_lossy(), file_id],
    )?;
    if n == 0 {
        bail!("File not found");
    }
    Ok(())
}

// ---------------------------------------------------------------- tree (F9)

fn children(node: &mut Value) -> &mut Map<String, Value> {
    let Value::Object(map) = node else { unreachable!("tree nodes are objects") };
    match map.entry("children").or_insert_with(|| json!({})) {
        Value::Object(kids) => kids,
        _ => unreachable!("children is an object"),
    }
}

/// Discovered-files tree of a live host: `{share_name: {name, type: "share", children: {..}}}`.
/// Share roots come from the share rows (synthesized when only file rows exist), directories
/// are created from the paths and merged; a leaf never discards the children of a directory
/// node of the same name. Rows are processed in a canonical order, so the result does not
/// depend on the order the database returns them in (F9).
pub fn tree(c: &Connection, host_id: i64) -> Result<Value> {
    let mut stmt = c.prepare(
        "SELECT f.* FROM discovered_files f JOIN hosts h ON h.id = f.host_id
         WHERE f.host_id = ?1 AND h.deleted_at IS NULL",
    )?;
    let rows = stmt.query_map(params![host_id], DiscoveredFile::from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;

    let (mut shares, rest): (Vec<_>, Vec<_>) = rows.iter().partition(|f| f.file_type == "share");
    shares.sort_by(|a, b| (&a.share_name, a.id).cmp(&(&b.share_name, b.id)));
    let mut root = Map::new();
    for f in shares {
        root.entry(f.share_name.clone()).or_insert_with(|| {
            json!({"name": f.share_name, "type": "share", "children": {},
                   "is_readable": f.is_readable, "is_writable": f.is_writable, "permissions": f.permissions})
        });
    }

    let mut rest: Vec<(Vec<&str>, &DiscoveredFile)> =
        rest.into_iter().map(|f| (f.path.trim_matches('/').split('/').filter(|p| !p.is_empty()).collect(), f)).collect();
    rest.sort_by(|(pa, a), (pb, b)| {
        (&a.share_name, pa.len(), pa, &a.name, a.id).cmp(&(&b.share_name, pb.len(), pb, &b.name, b.id))
    });
    for (parts, f) in rest {
        let share = root
            .entry(f.share_name.clone())
            .or_insert_with(|| json!({"name": f.share_name, "type": "share", "children": {}}));
        let writable = share.get("is_writable").and_then(Value::as_bool).unwrap_or(false);
        let mut node = share;
        for part in parts {
            node = children(node)
                .entry(part)
                .or_insert_with(|| json!({"name": part, "type": "directory", "children": {}, "is_writable": writable}));
        }
        let kids = children(node);
        let mut leaf = json!({
            "id": f.id, "name": f.name, "type": f.file_type, "size": f.size,
            "is_interesting": f.is_interesting, "interest_reason": f.interest_reason,
            "last_modified": f.extra_data.get("date").cloned().unwrap_or(Value::Null),
            "local_path": f.local_path,
        });
        if let Some(old) = kids.get(&f.name).and_then(|n| n.get("children")) {
            leaf["children"] = old.clone();
        }
        kids.insert(f.name.clone(), leaf);
    }
    Ok(Value::Object(root))
}

// ---------------------------------------------------------------- search

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Case-insensitive substring search on file names over the live hosts of a project.
/// `q` must be 1..=200 characters. Ordered by path, name, id (F25); at most `limit` rows.
pub fn search_files(c: &Connection, project_id: i64, q: &str, limit: i64) -> Result<Vec<DiscoveredFile>> {
    if !(1..=200).contains(&q.chars().count()) {
        bail!("Query must be 1 to 200 characters");
    }
    let mut stmt = c.prepare(
        "SELECT f.* FROM discovered_files f JOIN hosts h ON h.id = f.host_id
         WHERE h.project_id = ?1 AND h.deleted_at IS NULL AND f.name LIKE ?2 ESCAPE '\\'
         ORDER BY f.path, f.name, f.id LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![project_id, format!("%{}%", like_escape(q)), limit.max(0)], DiscoveredFile::from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
