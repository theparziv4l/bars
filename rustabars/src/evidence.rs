//! Evidence attach/list/delete. Owned by Task 7.
//!
//! Files live under `<storage>/evidence/<project id>/<32 hex>_<basename>` and the row keeps
//! the path relative to `<storage>`, so moving the data directory does not break anything.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::db::Paths;
use crate::model::Evidence;

const MAX_BYTES: u64 = 25 * 1024 * 1024;
const KINDS: [&str; 4] = ["screenshot", "file", "text", "output_excerpt"];

/// Copies `src` into the evidence store and records it. Images become `screenshot`, others `file`.
pub fn attach_file(
    c: &Connection,
    paths: &Paths,
    project_id: i64,
    finding_id: Option<i64>,
    host_id: Option<i64>,
    src: &Path,
    caption: Option<&str>,
) -> Result<i64> {
    check_links(c, finding_id, host_id)?;
    let mut data = Vec::new();
    std::fs::File::open(src)
        .with_context(|| format!("open {}", src.display()))?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .with_context(|| format!("read {}", src.display()))?;
    if data.len() as u64 > MAX_BYTES {
        bail!("Evidence file too large (max 25 MiB)");
    }
    let name = src.file_name().map_or_else(|| "evidence".into(), |n| n.to_string_lossy().into_owned());
    let hex: String = c.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    let rel = format!("evidence/{project_id}/{hex}_{name}");
    let dest = storage_dir(paths).join(&rel);
    std::fs::create_dir_all(dest.parent().context("evidence path has no parent")?)?;
    std::fs::write(&dest, &data).with_context(|| format!("write {}", dest.display()))?;

    let mime = guess_mime(&name);
    let kind = if mime.starts_with("image/") { "screenshot" } else { "file" };
    let inserted = c.execute(
        "INSERT INTO evidence (project_id, finding_id, host_id, kind, caption, local_path, mime, filename)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![project_id, finding_id, host_id, kind, caption, rel, mime, name],
    );
    if let Err(e) = inserted {
        let _ = std::fs::remove_file(&dest);
        return Err(e.into());
    }
    Ok(c.last_insert_rowid())
}

/// Text evidence stored in the database (no file).
pub fn attach_text(c: &Connection, project_id: i64, finding_id: Option<i64>, kind: &str, content: &str, caption: Option<&str>) -> Result<i64> {
    if !KINDS.contains(&kind) {
        bail!("invalid evidence kind: {kind}");
    }
    check_links(c, finding_id, None)?;
    c.execute(
        "INSERT INTO evidence (project_id, finding_id, kind, caption, content) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project_id, finding_id, kind, caption, content],
    )?;
    Ok(c.last_insert_rowid())
}

/// Live evidence of a finding, newest first.
pub fn list_evidence(c: &Connection, finding_id: i64) -> Result<Vec<Evidence>> {
    query(c, "finding_id", finding_id)
}

/// Live evidence of a project, newest first.
pub fn list_project_evidence(c: &Connection, project_id: i64) -> Result<Vec<Evidence>> {
    query(c, "project_id", project_id)
}

fn query(c: &Connection, column: &str, id: i64) -> Result<Vec<Evidence>> {
    let mut stmt = c.prepare(&format!("SELECT * FROM evidence WHERE {column} = ?1 AND deleted_at IS NULL ORDER BY created_at DESC, id DESC"))?;
    let rows = stmt.query_map([id], Evidence::from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Soft delete; the stored file stays on disk. Missing or already deleted ids are fine.
pub fn delete_evidence(c: &Connection, id: i64) -> Result<()> {
    c.execute("UPDATE evidence SET deleted_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = ?1 AND deleted_at IS NULL", [id])?;
    Ok(())
}

/// Absolute path of a live evidence file. Fails for text-only, deleted or missing evidence,
/// and for any path that does not resolve (symlinks included) inside the storage directory.
pub fn resolve_file(c: &Connection, paths: &Paths, id: i64) -> Result<PathBuf> {
    let local: Option<String> = c
        .query_row("SELECT local_path FROM evidence WHERE id = ?1 AND deleted_at IS NULL", [id], |r| r.get(0))
        .optional()?
        .flatten();
    let local = local.context("Evidence file not found")?;
    let storage = storage_dir(paths);
    let base = storage.canonicalize().with_context(|| format!("resolve {}", storage.display()))?;
    // An absolute stored path replaces the base in join; the containment check then rejects it.
    let path = storage.join(local).canonicalize().context("Evidence file missing on disk")?;
    if !path.starts_with(&base) {
        bail!("Evidence file not found");
    }
    Ok(path)
}

fn storage_dir(paths: &Paths) -> PathBuf {
    paths.evidence_dir().parent().map_or_else(|| paths.data.clone(), Path::to_path_buf)
}

fn check_links(c: &Connection, finding_id: Option<i64>, host_id: Option<i64>) -> Result<()> {
    let exists = |sql: &str, id: i64| c.query_row(sql, [id], |r| r.get::<_, bool>(0));
    if let Some(id) = finding_id
        && !exists("SELECT EXISTS(SELECT 1 FROM findings WHERE id = ?1 AND deleted_at IS NULL)", id)?
    {
        bail!("Finding not found");
    }
    if let Some(id) = host_id
        && !exists("SELECT EXISTS(SELECT 1 FROM hosts WHERE id = ?1)", id)?
    {
        bail!("Host not found");
    }
    Ok(())
}

/// Mime type by file extension (what Python's mimetypes would say for the kinds of files
/// pentesters attach); unknown extensions are `application/octet-stream`.
fn guess_mime(name: &str) -> &'static str {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/vnd.microsoft.icon",
        "tif" | "tiff" => "image/tiff",
        "txt" | "log" | "conf" | "cfg" | "ini" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "text/xml",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "pcap" | "pcapng" => "application/vnd.tcpdump.pcap",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => "application/octet-stream",
    }
}
