//! Local browse, discovered-file tree, SMB fetch (path guards). Owned by Task 8.
//!
//! Port of `api/files.py`. Every guard of the Python endpoint is kept: remote path
//! components are checked by [`path_parts`], the local destination must stay under
//! `<project>/files` (realpath containment), and values embedded in smbclient's `-c`
//! script go through [`smb_arg`]. smbclient is spawned with an argument vector (no
//! shell); the password travels in a 0600 temp authfile (F20), never on argv.

use crate::db::Paths;
use crate::model::DiscoveredFile;
use crate::pycompat::py_str;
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
    let script = format!("get {} {}", smb_arg(remote)?, smb_arg(utf8(local)?)?);
    smb_argv(authfile, host, share, script)
}

/// The path as text for a command line. A lossy conversion would point smbclient at another
/// file than the one chosen, so a path that is not UTF-8 is refused.
fn utf8(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("Path is not valid UTF-8: {}", path.display()))
}

fn smb_argv(authfile: &Path, host: &str, share: &str, script: String) -> Result<Vec<String>> {
    Ok(vec!["smbclient".into(), format!("//{host}/{share}"), "-A".into(), utf8(authfile)?.to_owned(), "-c".into(), script])
}

/// smbclient argv for an upload: `put "<local>" "<file name>"`, after `cd "<remote_dir>"` when
/// `remote_dir` is not empty (`/` becomes `\`). Every value goes through [`smb_arg`].
pub fn upload_command(authfile: &Path, host: &str, share: &str, remote_dir: &str, local: &Path) -> Result<Vec<String>> {
    let name = utf8(Path::new(local.file_name().context("Local file has no name")?))?;
    let mut script = format!("put {} {}", smb_arg(utf8(local)?)?, smb_arg(name)?);
    if !remote_dir.is_empty() {
        script = format!("cd {}; {script}", smb_arg(&remote_dir.replace('/', "\\"))?);
    }
    smb_argv(authfile, host, share, script)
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

/// stderr, or stdout when stderr is blank (Python `stderr or stdout`).
fn failure_text(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let text = if stderr.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { stderr };
    text.trim().to_string()
}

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
    fn create(dir: &Path, user: &str, password: &str, domain: Option<&str>) -> Result<AuthFile> {
        static N: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = dir.join(format!("smb-{}-{}-{nanos}.auth", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        // create_new = O_EXCL: never follows a planted symlink or reuses an existing file.
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        let guard = AuthFile(path);
        let mut body = format!("username = {user}\npassword = {password}\n");
        if let Some(d) = domain.filter(|d| !d.is_empty()) {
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

/// Refuses empty usernames and values that would break the line-based authfile.
fn check_creds(user: &str, password: &str, domain: Option<&str>) -> Result<()> {
    if user.is_empty() {
        bail!("No SMB credentials configured. Set credentials in Files tab settings or configure AD domain variables.");
    }
    // A newline would let a value inject further authfile fields.
    for v in [user, password, domain.unwrap_or("")] {
        if v.contains(['\0', '\r', '\n']) {
            bail!("SMB credentials contain characters not allowed in an authentication file");
        }
    }
    // smbclient trims the values of its authentication file: the password it would use is not
    // the one that was typed.
    if password != password.trim() {
        bail!("The SMB password starts or ends with whitespace, which smbclient's authentication file cannot hold");
    }
    Ok(())
}

/// Downloads one remote file into `<project>/files/<host>/<share>/<dirs>/<name>` with
/// `program` (smbclient). Blocking: call it off the UI thread. Returns the local path;
/// the caller records it with [`record_download`]. Every guard runs before any file,
/// directory or process is created.
pub fn fetch_with(program: &Path, c: &Connection, paths: &Paths, f: &Fetch) -> Result<PathBuf> {
    check_creds(f.user, f.password, f.domain)?;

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
    let auth = AuthFile::create(&authfile_dir, f.user, f.password, f.domain)?;
    let argv = smb_command(&auth.0, &target_host, f.share, &remote.join("\\"), &local_file)?;
    let out = run_bounded(program, &argv[1..], f.timeout);
    drop(auth);
    let out = out?;
    if !out.status.success() {
        bail!("Download failed: {}", failure_text(&out));
    }
    Ok(local_file)
}

/// Kills the child's whole process group, reaps the child and joins its pipe readers, so nothing
/// outlives the call.
pub fn kill_and_reap(child: &mut std::process::Child, readers: Vec<std::thread::JoinHandle<Vec<u8>>>) {
    // SAFETY: plain kill(2) on the child's own process group (pgid == pid).
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
    for r in readers {
        let _ = r.join();
    }
}

/// Removes authfiles (`smb-<pid>-...auth`) that a crashed run left in `dir`: those of other
/// processes that are gone. Call once at startup.
pub fn sweep_stale_authfiles(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let pid = name.strip_prefix("smb-").filter(|_| name.ends_with(".auth")).and_then(|r| r.split('-').next()?.parse::<u32>().ok());
        if let Some(pid) = pid
            && pid != std::process::id()
            && !Path::new(&format!("/proc/{pid}")).exists()
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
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
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(e) => {
                kill_and_reap(&mut child, vec![out_t, err_t]);
                return Err(anyhow::Error::from(e).context("Failed to wait for smbclient"));
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let Some(status) = status else {
        kill_and_reap(&mut child, vec![out_t, err_t]);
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

// ---------------------------------------------------------------- upload

/// What to upload. `remote_dir` uses either slash and may be empty (share root).
pub struct Upload<'a> {
    pub host_id: i64,
    pub share: &'a str,
    pub remote_dir: &'a str,
    pub local_file: &'a Path,
    pub user: &'a str,
    pub password: &'a str,
    pub domain: Option<&'a str>,
    /// Deadline for the smbclient run (Python used 60 s).
    pub timeout: Duration,
}

/// Uploads `local_file` to `//host/share/<remote_dir>` with `program` (smbclient). Blocking.
/// Like Python there is no `..` check on the remote dir (the server decides) and no check
/// that the share is writable; the `-c` script values are refused by [`smb_arg`] rules.
pub fn upload_with(program: &Path, c: &Connection, paths: &Paths, u: &Upload) -> Result<()> {
    check_creds(u.user, u.password, u.domain)?;
    if u.share.is_empty() || u.local_file.as_os_str().is_empty() {
        bail!("host_id, share_name, and local_file_path are required");
    }
    let (ip, hostname): (Option<String>, Option<String>) = c
        .query_row(
            "SELECT ip_address, hostname FROM hosts WHERE id = ?1 AND deleted_at IS NULL",
            params![u.host_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("Host not found")?;
    let target_host = ip.filter(|s| !s.is_empty()).or(hostname.filter(|s| !s.is_empty())).context("Host has no address")?;

    let authfile_dir = paths.tmp_dir();
    // Validate the script before creating anything.
    upload_command(&authfile_dir.join("smb-pending.auth"), &target_host, u.share, u.remote_dir, u.local_file)?;
    let auth = AuthFile::create(&authfile_dir, u.user, u.password, u.domain)?;
    let argv = upload_command(&auth.0, &target_host, u.share, u.remote_dir, u.local_file)?;
    let out = run_bounded(program, &argv[1..], u.timeout);
    drop(auth);
    let out = out?;
    if !out.status.success() {
        bail!("Upload failed: {}", failure_text(&out));
    }
    Ok(())
}

/// Uploads with `smbclient` on PATH and the default 60 s deadline.
#[allow(clippy::too_many_arguments)]
pub fn upload_smb(
    c: &Connection,
    paths: &Paths,
    host_id: i64,
    share: &str,
    remote_dir: &str,
    local_file: &Path,
    user: &str,
    password: &str,
    domain: Option<&str>,
) -> Result<()> {
    let u = Upload { host_id, share, remote_dir, local_file, user, password, domain, timeout: SMB_TIMEOUT };
    upload_with(Path::new("smbclient"), c, paths, &u)
}

// ---------------------------------------------------------------- credentials

/// Result of [`resolve_smb_credentials`] (Python's dict). `source` is "auto" (AD domain
/// variables), "project" (project credentials) or "none"; `domain_name` is set for "auto".
#[derive(Debug, Clone, PartialEq)]
pub struct SmbCreds {
    pub username: String,
    pub password: String,
    pub domain: String,
    pub source: String,
    pub domain_name: Option<String>,
}

const CRED_KEYS: [(&str, &[&str]); 3] = [
    ("username", &["smb_user", "username", "user", "smb_username"]),
    ("password", &["smb_pass", "password", "pass", "smb_password"]),
    ("domain", &["smb_domain", "domain", "netbios_domain"]),
];

/// Python `_resolve_smb_credentials`: the first live AD domain of the host's project that
/// matches (fqdn ends with `.<domain>`, `extra_data.domain` equals the name ignoring case, or
/// equals the NetBIOS name upper-cased) supplies the credentials from its domain variables
/// (keys lowercased, key lists tried in order). A match without a username is discarded and
/// the project's `smb_credentials` are used instead.
pub fn resolve_smb_credentials(c: &Connection, host_id: i64) -> Result<SmbCreds> {
    let (project_id, fqdn, extra): (i64, Option<String>, String) = c
        .query_row(
            "SELECT project_id, fqdn, extra_data FROM hosts WHERE id = ?1 AND deleted_at IS NULL",
            params![host_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("Host not found")?;
    let fqdn = fqdn.unwrap_or_default();
    let hint = serde_json::from_str::<Value>(&extra)
        .ok()
        .and_then(|v| v.get("domain").and_then(Value::as_str).map(String::from))
        .unwrap_or_default();

    let mut creds = SmbCreds { username: String::new(), password: String::new(), domain: String::new(), source: "manual".into(), domain_name: None };
    let mut matched = None;
    if !fqdn.is_empty() || !hint.is_empty() {
        let domains: Vec<(i64, String, Option<String>)> = c
            .prepare("SELECT id, name, netbios_name FROM ad_domains WHERE project_id = ?1 AND deleted_at IS NULL ORDER BY id")?
            .query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        matched = domains.into_iter().find(|(_, name, netbios)| {
            let name = name.to_lowercase();
            !name.is_empty()
                && ((!fqdn.is_empty() && fqdn.to_lowercase().ends_with(&format!(".{name}")))
                    || (!hint.is_empty() && hint.to_lowercase() == name)
                    || netbios.as_deref().is_some_and(|n| !n.is_empty() && !hint.is_empty() && hint.to_uppercase() == n.to_uppercase()))
        });
    }
    if let Some((domain_id, name, netbios)) = matched {
        let mut vars = std::collections::HashMap::new();
        let mut stmt = c.prepare("SELECT \"key\", value FROM project_variables WHERE project_id = ?1 AND ad_domain_id = ?2 ORDER BY id")?;
        for row in stmt.query_map(params![project_id, domain_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (key, value) = row?;
            let value = serde_json::from_str::<Value>(&value).map(|v| py_str(&v)).unwrap_or(value);
            vars.insert(key.to_lowercase(), value);
        }
        for (field, keys) in CRED_KEYS {
            if let Some(v) = keys.iter().find_map(|k| vars.get(*k)) {
                match field {
                    "username" => creds.username = v.clone(),
                    "password" => creds.password = v.clone(),
                    _ => creds.domain = v.clone(),
                }
            }
        }
        if !creds.username.is_empty() {
            creds.source = "auto".into();
            creds.domain_name = Some(name);
            if creds.domain.is_empty() {
                creds.domain = netbios.unwrap_or_default();
            }
        }
    }
    if creds.username.is_empty() {
        let extra: String = c.query_row("SELECT extra_data FROM projects WHERE id = ?1", params![project_id], |r| r.get(0))?;
        let stored = serde_json::from_str::<Value>(&extra).ok().and_then(|v| v.get("smb_credentials").cloned()).unwrap_or(Value::Null);
        let field = |k: &str| stored.get(k).map(py_str).unwrap_or_default();
        creds.username = field("username");
        creds.password = field("password");
        creds.domain = field("domain");
        creds.source = if creds.username.is_empty() { "none" } else { "project" }.into();
        creds.domain_name = None;
    }
    Ok(creds)
}

// ---------------------------------------------------------------- listing and details

/// Filters of [`list_files`]. Empty strings count as "no filter", like Python's truthiness checks.
#[derive(Debug, Clone, Default)]
pub struct FileFilter {
    /// Exact share name.
    pub share: Option<String>,
    /// Path prefix (`%`, `_`, `\` literal).
    pub path: Option<String>,
    /// Exact file_type; share rows are listed unless this is set.
    pub file_type: Option<String>,
    pub interesting_only: bool,
    /// Case-insensitive substring of the name (`%`, `_`, `\` literal).
    pub search: Option<String>,
    pub offset: i64,
    /// 0 or negative = no cap.
    pub limit: i64,
}

fn nz(o: &Option<String>) -> Option<&str> {
    o.as_deref().filter(|s| !s.is_empty())
}

/// One page of a live host's discovered files, ordered by path, name, id, plus the total
/// matching the filter (before paging). Unknown or soft-deleted hosts list nothing.
pub fn list_files(c: &Connection, host_id: i64, f: &FileFilter) -> Result<(Vec<DiscoveredFile>, i64)> {
    use rusqlite::types::Value as Sql;
    let mut sql = String::from("FROM discovered_files f JOIN hosts h ON h.id = f.host_id WHERE f.host_id = ?1 AND h.deleted_at IS NULL");
    let mut args = vec![Sql::Integer(host_id)];
    let mut and = |clause: &str, arg: Option<Sql>| {
        sql.push_str(" AND ");
        match arg {
            Some(a) => {
                args.push(a);
                sql.push_str(&clause.replace('?', &format!("?{}", args.len())));
            }
            None => sql.push_str(clause),
        }
    };
    if let Some(s) = nz(&f.share) {
        and("f.share_name = ?", Some(Sql::Text(s.into())));
    }
    if let Some(s) = nz(&f.path) {
        and("f.path LIKE ? ESCAPE '\\'", Some(Sql::Text(format!("{}%", like_escape(s)))));
    }
    if let Some(s) = nz(&f.file_type) {
        and("f.file_type = ?", Some(Sql::Text(s.into())));
    }
    if f.interesting_only {
        and("f.is_interesting = 1", None);
    }
    if let Some(s) = nz(&f.search) {
        and("f.name LIKE ? ESCAPE '\\'", Some(Sql::Text(format!("%{}%", like_escape(s)))));
    }
    let total: i64 = c.query_row(&format!("SELECT COUNT(*) {sql}"), rusqlite::params_from_iter(args.iter()), |r| r.get(0))?;
    args.push(Sql::Integer(if f.limit > 0 { f.limit } else { -1 }));
    args.push(Sql::Integer(f.offset.max(0)));
    let page = format!("SELECT f.* {sql} ORDER BY f.path, f.name, f.id LIMIT ?{} OFFSET ?{}", args.len() - 1, args.len());
    let rows = c
        .prepare(&page)?
        .query_map(rusqlite::params_from_iter(args.iter()), DiscoveredFile::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok((rows, total))
}

/// Share list of a live host; same shape and rules as Python's `list_shares`, implemented by
/// [`crate::hosts::shares`].
pub fn list_shares(c: &Connection, host_id: i64) -> Result<Value> {
    crate::hosts::shares(c, host_id)
}

/// A discovered file in Python's `_file_to_dict` shape: the columns plus `full_path`
/// (`//share/path/name` with every run of slashes collapsed to one, as Python's regex does)
/// and `last_modified` (`extra_data.date`).
pub fn file_to_json(f: &DiscoveredFile) -> Value {
    let raw = format!("//{}/{}/{}", f.share_name, f.path, f.name);
    let mut full_path = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch != '/' || !full_path.ends_with('/') {
            full_path.push(ch);
        }
    }
    json!({
        "id": f.id, "host_id": f.host_id, "execution_id": f.execution_id,
        "share_name": f.share_name, "path": f.path, "name": f.name,
        "file_type": f.file_type, "size": f.size,
        "permissions": f.permissions, "is_readable": f.is_readable,
        "is_writable": f.is_writable, "is_interesting": f.is_interesting,
        "interest_reason": f.interest_reason, "content_preview": f.content_preview,
        "local_path": f.local_path, "downloaded_at": f.downloaded_at,
        "discovered_at": f.discovered_at, "full_path": full_path,
        "last_modified": f.extra_data.get("date").cloned().unwrap_or(Value::Null),
        "extra_data": f.extra_data,
    })
}

/// A file of a live host by id.
fn load_file(c: &Connection, file_id: i64) -> Result<DiscoveredFile> {
    c.query_row(
        "SELECT f.* FROM discovered_files f JOIN hosts h ON h.id = f.host_id WHERE f.id = ?1 AND h.deleted_at IS NULL",
        params![file_id],
        DiscoveredFile::from_row,
    )
    .optional()?
    .context("File not found")
}

/// Python `get_file_details` (`_file_to_dict`). Files of soft-deleted hosts are not found (F24).
pub fn file_details(c: &Connection, file_id: i64) -> Result<Value> {
    Ok(file_to_json(&load_file(c, file_id)?))
}

/// The downloaded copy of `f`, resolved. Refuses a file that is not downloaded, is missing
/// on disk, or resolves (symlinks and `..` included) outside `<project>/files`.
fn copy_path(c: &Connection, paths: &Paths, f: &DiscoveredFile) -> Result<PathBuf> {
    let local = f.local_path.as_deref().filter(|s| !s.is_empty()).context("File not downloaded locally yet")?;
    if !Path::new(local).exists() {
        bail!("Local file not found on disk");
    }
    let project_id: i64 = c.query_row("SELECT project_id FROM hosts WHERE id = ?1", params![f.host_id], |r| r.get(0))?;
    let base = realpath(&project_dir(c, project_id, paths)?.join("files"));
    let real = realpath(Path::new(local));
    if !real.starts_with(&base) {
        bail!("Path escapes the project files directory");
    }
    Ok(real)
}

/// Local copy of a downloaded file (serve/open). The result is inside the project files dir.
pub fn local_copy_path(c: &Connection, paths: &Paths, file_id: i64) -> Result<PathBuf> {
    copy_path(c, paths, &load_file(c, file_id)?)
}

/// Extensions the text viewer accepts (Python `TEXT_EXTENSIONS`).
pub const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "xml", "conf", "ini", "cfg", "yaml", "yml", "json", "log", "md", "csv", "bat", "ps1", "sh", "py", "html",
    "htm", "css", "js", "ts", "toml", "env", "properties", "sql", "rb", "pl", "php", "java", "c", "h", "cpp", "hpp",
    "cs", "go", "rs", "vbs", "reg", "inf", "pol", "psm1", "psd1", "cmd", "jsx", "tsx",
];

const MAX_TEXT_SIZE: u64 = 1024 * 1024;

/// First 1 MiB of a downloaded text file (lossy UTF-8) and whether the file is longer.
pub fn view_text(c: &Connection, paths: &Paths, file_id: i64) -> Result<(String, bool)> {
    let f = load_file(c, file_id)?;
    if f.local_path.as_deref().is_none_or(str::is_empty) {
        bail!("File not downloaded locally yet");
    }
    let ext = f.name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    if !TEXT_EXTENSIONS.contains(&ext.as_str()) {
        bail!("File type '.{ext}' is not viewable as text");
    }
    let file = std::fs::File::open(copy_path(c, paths, &f)?).context("Failed to read file")?;
    let len = file.metadata()?.len();
    let mut buf = Vec::new();
    file.take(MAX_TEXT_SIZE).read_to_end(&mut buf).context("Failed to read file")?;
    Ok((String::from_utf8_lossy(&buf).into_owned(), len > MAX_TEXT_SIZE))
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
