//! Persists parse results: host/service/file upserts and the generic IPv4 sweep.
//! Owned by Task 21.
//!
//! Port of the finalize half of `core/orchestrator.py`: `_process_discovered_files`
//! (shares and files), `_process_asset_discovery` (hosts, services, tags, IPv4
//! sweep) and `_insert_host_or_existing`. The parsing itself lives in
//! `parse::service` and `parse::share`. Nothing here sends events: [`persist`]
//! returns what changed and the engine sends `HostCreated`, `HostUpdated` and
//! `SharesDiscovered` after the caller's commit.

use crate::model::{Host, Service};
use crate::parse::service::{self, ServiceFind, merge_duplicate_services, merge_service};
use crate::parse::share::{self, escalates, is_interesting_file, to_discovered_file_data};
use crate::parse::output;
use anyhow::{Result, anyhow, bail};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

/// What one [`persist`] call changed, for the events sent after commit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovered {
    /// Hosts created (`HostCreated`), in creation order.
    pub created_hosts: Vec<i64>,
    /// Hosts whose hostname, fqdn, os_info or extra_data changed (`HostUpdated`).
    /// A host created and filled in by the same run is in both lists, as in Python.
    /// Tag and service changes do not count.
    pub updated_hosts: Vec<i64>,
    /// Per host, how many shares were created or escalated plus how many files
    /// were created (`SharesDiscovered` count). Hosts with a zero count are absent.
    pub shares: Vec<(i64, usize)>,
}

impl Discovered {
    fn bump_shares(&mut self, host_id: i64) {
        match self.shares.iter_mut().find(|(h, _)| *h == host_id) {
            Some((_, n)) => *n += 1,
            None => self.shares.push((host_id, 1)),
        }
    }

    fn mark_updated(&mut self, host_id: i64) {
        if !self.updated_hosts.contains(&host_id) {
            self.updated_hosts.push(host_id);
        }
    }
}

/// Canonical host tag for a service name (nmap/tool output), lower-cased by the
/// caller. Same table as `SERVICE_TAG_MAP` in `orchestrator.py` and `script_scanner.py`.
pub fn service_tag(name: &str) -> Option<&'static str> {
    Some(match name {
        "http" | "https" => "http",
        "ssl" => "ssl",
        "ssh" => "ssh",
        "smb" | "microsoft-ds" | "netbios-ssn" => "smb",
        "ftp" => "ftp",
        "smtp" => "smtp",
        "mysql" => "mysql",
        "mssql" | "ms-sql-s" => "mssql",
        "rdp" | "ms-wbt-server" => "rdp",
        "dns" | "domain" => "dns",
        "snmp" => "snmp",
        "ldap" => "ldap",
        "nfs" => "nfs",
        "vnc" => "vnc",
        "telnet" => "telnet",
        "pop3" => "pop3",
        "imap" => "imap",
        "kerberos" => "kerberos",
        "msrpc" => "msrpc",
        "ajp13" => "ajp",
        _ => return None,
    })
}

/// Stores what an execution's stdout revealed: shares and files of the execution
/// host, then hosts, services and tags, then the generic IPv4 sweep.
///
/// Runs in its own savepoint: on error everything it wrote is rolled back and the
/// caller's transaction stays usable (Python: callers wrapped it in `begin_nested`).
/// `project_id` is the project of the execution's item (the caller skips template
/// items). Share and file discovery needs `exec_host_id`; asset discovery does not.
///
/// `share_name` is the value the item's `share_name` extractor produced for this run (the
/// engine runs `cmd:` extractors, so its value may come from one); it names the share of
/// generic file listings. Without it, a plain-regex `share_name` extractor of the item's
/// `output_regex` is applied here, then the `//host/share` of the command.
pub fn persist(
    c: &Connection,
    project_id: i64,
    execution_id: i64,
    exec_host_id: Option<i64>,
    command: &str,
    stdout: &str,
    share_name: Option<&str>,
) -> Result<Discovered> {
    let mut out = Discovered::default();
    if stdout.is_empty() {
        return Ok(out);
    }
    c.execute_batch("SAVEPOINT discovery")?;
    let result = (|| {
        if let Some(host_id) = exec_host_id {
            discover_files(c, execution_id, host_id, command, stdout, share_name, &mut out)?;
        }
        discover_assets(c, project_id, exec_host_id, command, stdout, &mut out)
    })();
    match result {
        Ok(()) => {
            c.execute_batch("RELEASE discovery")?;
            Ok(out)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK TO discovery; RELEASE discovery");
            Err(e)
        }
    }
}

// ------------------------------------------------------------------ helpers

fn get_host(c: &Connection, id: i64) -> Result<Option<Host>> {
    Ok(c.query_row("SELECT * FROM hosts WHERE id = ?1", params![id], Host::from_row).optional()?)
}

fn live_host_id(c: &Connection, project_id: i64, ip: &str) -> Result<Option<i64>> {
    Ok(c
        .query_row(
            "SELECT id FROM hosts WHERE project_id = ?1 AND ip_address = ?2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
            params![project_id, ip],
            |r| r.get(0),
        )
        .optional()?)
}

fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

fn object(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// Inserts a live host, or returns the live host that already owns the ip
/// (`_insert_host_or_existing`: another run may have created it first).
/// The bool is whether this call created it.
pub fn insert_host_or_existing(c: &Connection, project_id: i64, ip: &str, discovery_method: &str) -> Result<(i64, bool)> {
    let extra = json!({ "discovery_method": discovery_method }).to_string();
    let inserted = c.execute(
        "INSERT INTO hosts (project_id, ip_address, extra_data) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
        params![project_id, ip, extra],
    )?;
    if inserted > 0 {
        return Ok((c.last_insert_rowid(), true));
    }
    match live_host_id(c, project_id, ip)? {
        Some(id) => Ok((id, false)),
        None => bail!("host insert for {ip} was rejected and no live host owns it"),
    }
}

// ------------------------------------------------------------------ assets

/// Hosts, services and tags from the service parsers, then the generic IPv4 sweep.
fn discover_assets(
    c: &Connection,
    project_id: i64,
    exec_host_id: Option<i64>,
    command: &str,
    stdout: &str,
    out: &mut Discovered,
) -> Result<()> {
    let found = get_host(c, exec_host_id.unwrap_or(-1))?;
    let default_ip = found.as_ref().and_then(|h| h.ip_address.clone());
    // A soft-deleted execution host still names the default ip but is never reused.
    let exec_host = found.filter(|h| h.deleted_at.is_none());
    let parsed = service::parse(command, stdout, default_ip.as_deref());

    let mut handled_ips: BTreeSet<String> = BTreeSet::new();
    for (ip, info) in parsed.hosts.iter() {
        // "Nmap scan report for dc01 (10.0.0.5)": a batch child's host may carry the
        // hostname as its address, so match on hostname too.
        let reported = info.hostname.as_deref().unwrap_or("").to_lowercase();
        let attributed = exec_host.as_ref().filter(|h| {
            h.ip_address.as_deref() == Some(ip)
                || (!reported.is_empty()
                    && (reported == h.ip_address.as_deref().unwrap_or("").to_lowercase()
                        || reported == h.hostname.as_deref().unwrap_or("").to_lowercase()))
        });
        let host_id = match attributed {
            Some(h) => {
                handled_ips.insert(ip.to_string());
                h.id
            }
            None => match live_host_id(c, project_id, ip)? {
                Some(id) => id,
                None => {
                    let (id, created) = insert_host_or_existing(c, project_id, ip, "auto_service_scan")?;
                    if created {
                        out.created_hosts.push(id);
                    }
                    id
                }
            },
        };

        if merge_host_fields(c, host_id, info)? {
            out.mark_updated(host_id);
        }

        let find_services = parsed.services.get(ip).map(Vec::as_slice).unwrap_or(&[]);
        let merged = merge_duplicate_services(find_services);
        let mut stored = load_services(c, host_id)?;
        for svc in &merged {
            upsert_service(c, host_id, &mut stored, svc)?;
        }
        update_tags(c, host_id, &merged, &stored)?;
    }

    ipv4_sweep(c, project_id, stdout, &handled_ips, out)
}

/// Applies the parser's host info to the stored host. Returns whether a field
/// that `HostUpdated` covers changed. A user-set hostname is never replaced and
/// only an SMB banner (name and domain) may overwrite os_info.
fn merge_host_fields(c: &Connection, host_id: i64, info: &service::HostFind) -> Result<bool> {
    let host = get_host(c, host_id)?.ok_or_else(|| anyhow!("host {host_id} vanished"))?;
    let mut hostname = host.hostname.clone();
    let mut os_info = host.os_info.clone();
    let mut fqdn = host.fqdn.clone();
    let mut extra = object(&host.extra_data);
    let mut updated = false;

    let is_banner = truthy(&info.hostname) && truthy(&info.domain);
    if truthy(&info.hostname) && !truthy(&hostname) {
        hostname = info.hostname.clone();
        updated = true;
    }
    if truthy(&info.os_info) && (!truthy(&os_info) || (is_banner && info.os_info != os_info)) {
        os_info = info.os_info.clone();
        updated = true;
    }
    if let Some(domain) = info.domain.as_deref().filter(|d| !d.is_empty()) {
        // fqdn = name.domain, only for a DNS-style domain (NetBIOS "CORP" is not one);
        // also repairs the legacy value where fqdn was set to the bare domain.
        if is_banner && domain.contains('.') && (!truthy(&fqdn) || fqdn.as_deref() == Some(domain)) {
            fqdn = Some(format!("{}.{domain}", info.hostname.as_deref().unwrap_or("")));
            updated = true;
        }
        if extra.get("domain") != Some(&json!(domain)) {
            extra.insert("domain".into(), json!(domain));
            updated = true;
        }
    }
    for (k, v) in &info.extra_data {
        if extra.get(k) != Some(v) {
            extra.insert(k.clone(), v.clone());
            updated = true;
        }
    }
    if updated {
        c.execute(
            "UPDATE hosts SET hostname = ?1, os_info = ?2, fqdn = ?3, extra_data = ?4 WHERE id = ?5",
            params![hostname, os_info, fqdn, Value::Object(extra).to_string(), host_id],
        )?;
    }
    Ok(updated)
}

/// The host's services keyed by (port, protocol); the newest row wins a duplicate key.
fn load_services(c: &Connection, host_id: i64) -> Result<HashMap<(i64, String), Service>> {
    let mut st = c.prepare("SELECT * FROM services WHERE host_id = ?1 ORDER BY id")?;
    let rows = st.query_map(params![host_id], Service::from_row)?;
    let mut map = HashMap::new();
    for row in rows {
        let s = row?;
        map.insert((s.port, s.protocol.clone()), s);
    }
    Ok(map)
}

/// Creates the service or merges it into the stored row of the same (port, protocol).
fn upsert_service(
    c: &Connection,
    host_id: i64,
    stored: &mut HashMap<(i64, String), Service>,
    svc: &ServiceFind,
) -> Result<()> {
    match stored.get_mut(&(svc.port, svc.protocol.clone())) {
        Some(existing) => {
            if merge_service(existing, svc) {
                c.execute(
                    "UPDATE services SET state = ?1, name = ?2, product = ?3, version = ?4, extra_data = ?5 WHERE id = ?6",
                    params![existing.state, existing.name, existing.product, existing.version, existing.extra_data.to_string(), existing.id],
                )?;
            }
        }
        None => {
            let mut extra = Map::new();
            if !svc.script_output.is_empty() {
                let scripts: Map<String, Value> = svc.script_output.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
                extra.insert("nse_scripts".into(), Value::Object(scripts));
            }
            c.execute(
                "INSERT INTO services (host_id, port, protocol, state, name, product, version, extra_data) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![host_id, svc.port, svc.protocol, svc.state, svc.name, svc.product, svc.version, Value::Object(extra).to_string()],
            )?;
            let id = c.last_insert_rowid();
            let row = c.query_row("SELECT * FROM services WHERE id = ?1", params![id], Service::from_row)?;
            stored.insert((row.port, row.protocol.clone()), row);
        }
    }
    Ok(())
}

/// Adds tags for the host's open services (parsed ones plus stored ones). Tags are
/// kept sorted and never removed; a filtered port does not tag the host.
fn update_tags(c: &Connection, host_id: i64, parsed: &[ServiceFind], stored: &HashMap<(i64, String), Service>) -> Result<()> {
    let names = parsed
        .iter()
        .filter(|s| s.state == "open")
        .filter_map(|s| s.name.as_deref())
        .chain(stored.values().filter(|s| s.state == "open").filter_map(|s| s.name.as_deref()));
    let host = get_host(c, host_id)?.ok_or_else(|| anyhow!("host {host_id} vanished"))?;
    let current: Vec<Value> = host.tags.as_array().cloned().unwrap_or_default();
    let mut tags: BTreeSet<String> = current.iter().filter_map(|t| t.as_str().map(String::from)).collect();
    tags.extend(names.filter_map(|n| service_tag(&n.to_lowercase())).map(String::from));
    let sorted: Vec<Value> = tags.into_iter().map(Value::String).collect();
    if sorted != current {
        c.execute("UPDATE hosts SET tags = ?1 WHERE id = ?2", params![Value::Array(sorted).to_string(), host_id])?;
    }
    Ok(())
}

/// Creates hosts for IPv4 addresses mentioned anywhere in the output (sorted),
/// skipping live hosts and hosts the execution host already stands for.
fn ipv4_sweep(c: &Connection, project_id: i64, stdout: &str, handled: &BTreeSet<String>, out: &mut Discovered) -> Result<()> {
    for ip in service::scan_ipv4(stdout) {
        if handled.contains(&ip) || live_host_id(c, project_id, &ip)?.is_some() {
            continue;
        }
        let (id, created) = insert_host_or_existing(c, project_id, &ip, "auto_output_scan")?;
        if created {
            out.created_hosts.push(id);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ shares and files

static COMMAND_SHARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"//[^/]+/([^\s\x1c-\x1f]+)").expect("static regex"));

/// Shares and files of the execution host (`_process_discovered_files`).
fn discover_files(
    c: &Connection,
    execution_id: i64,
    exec_host_id: i64,
    command: &str,
    stdout: &str,
    share_name: Option<&str>,
    out: &mut Discovered,
) -> Result<()> {
    let parsed = share::parse(command, stdout);
    let exec_host = get_host(c, exec_host_id)?;

    // Each share belongs to the host named by its own IP; unknown IPs fall back to
    // the execution host.
    let mut host_for_ip: HashMap<String, i64> = HashMap::new();
    if let Some(ip) = exec_host.as_ref().and_then(|h| h.ip_address.clone()).filter(|ip| !ip.is_empty()) {
        host_for_ip.insert(ip, exec_host_id);
    }
    for sh in &parsed.shares {
        if sh.host_ip.is_empty() || host_for_ip.contains_key(&sh.host_ip) {
            continue;
        }
        if let Some(h) = &exec_host
            && let Some(id) = live_host_id(c, h.project_id, &sh.host_ip)?
        {
            host_for_ip.insert(sh.host_ip.clone(), id);
        }
    }
    for sh in &parsed.shares {
        let host_id = host_for_ip.get(&sh.host_ip).copied().unwrap_or(exec_host_id);
        upsert_share(c, execution_id, host_id, sh, out)?;
    }

    for (share_name, entries) in &parsed.files_by_share {
        for entry in entries {
            let path = entry.extra_data.get("share_path").and_then(Value::as_str).unwrap_or("/");
            let (interesting, reason) = is_interesting_file(&entry.name);
            let new = NewFile {
                share_name,
                path,
                name: &entry.name,
                file_type: &entry.file_type,
                size: entry.size,
                permissions: json!({ "raw": entry.permissions }),
                readable: entry.is_readable,
                writable: entry.is_writable,
                interesting,
                reason,
                extra: json!({ "date": entry.date, "hidden": entry.is_hidden }),
            };
            if insert_file(c, execution_id, exec_host_id, &new)? {
                out.bump_shares(exec_host_id);
            }
        }
    }

    if !parsed.files.is_empty() {
        let share_name = listing_share_name(c, execution_id, command, stdout, share_name)?;
        for entry in &parsed.files {
            let d = to_discovered_file_data(entry, &share_name, "/");
            let new = NewFile {
                share_name: &d.share_name,
                path: &d.path,
                name: &d.name,
                file_type: &d.file_type,
                size: d.size,
                permissions: serde_json::to_value(&d.permissions)?,
                readable: d.is_readable,
                writable: d.is_writable,
                interesting: d.is_interesting,
                reason: d.interest_reason,
                extra: Value::Object(d.extra_data.clone()),
            };
            if insert_file(c, execution_id, exec_host_id, &new)? {
                out.bump_shares(exec_host_id);
            }
        }
    }
    Ok(())
}

/// Creates the share row, or escalates the stored one ("most permissive wins") and
/// refreshes its comment. Counts new and escalated shares.
fn upsert_share(c: &Connection, execution_id: i64, host_id: i64, sh: &share::ShareInfo, out: &mut Discovered) -> Result<()> {
    let access = sh.access_level.as_str();
    let existing: Option<(i64, String, String)> = c
        .query_row(
            "SELECT id, permissions, extra_data FROM discovered_files \
             WHERE host_id = ?1 AND share_name = ?2 AND file_type = 'share' ORDER BY id DESC LIMIT 1",
            params![host_id, sh.share_name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let permissions = json!({ "access_level": access, "share_type": sh.share_type.as_str() });
    match existing {
        Some((id, stored_permissions, stored_extra)) => {
            let stored_permissions: Value = serde_json::from_str(&stored_permissions).unwrap_or(Value::Null);
            let current = stored_permissions.get("access_level").and_then(Value::as_str).unwrap_or("unknown");
            if escalates(current, access) {
                c.execute(
                    "UPDATE discovered_files SET permissions = ?1, is_readable = ?2, is_writable = ?3 WHERE id = ?4",
                    params![permissions.to_string(), matches!(access, "read" | "read_write"), access == "read_write", id],
                )?;
                out.bump_shares(host_id);
            }
            if !sh.comment.is_empty() {
                let mut extra = object(&serde_json::from_str(&stored_extra).unwrap_or(Value::Null));
                extra.insert("comment".into(), json!(sh.comment));
                c.execute("UPDATE discovered_files SET extra_data = ?1 WHERE id = ?2", params![Value::Object(extra).to_string(), id])?;
            }
        }
        None => {
            let (interesting, reason) = is_interesting_file(&sh.share_name);
            let mut extra = Map::new();
            extra.insert("comment".into(), json!(sh.comment));
            extra.insert("allowed_hosts".into(), json!(sh.allowed_hosts));
            extra.extend(sh.extra_data.clone());
            c.execute(
                "INSERT INTO discovered_files (host_id, execution_id, share_name, path, name, file_type, size, \
                 is_readable, is_writable, is_interesting, interest_reason, permissions, extra_data) \
                 VALUES (?1, ?2, ?3, '/', ?3, 'share', NULL, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    host_id,
                    execution_id,
                    sh.share_name,
                    matches!(access, "read" | "read_write"),
                    access == "read_write",
                    interesting,
                    reason,
                    permissions.to_string(),
                    Value::Object(extra).to_string(),
                ],
            )?;
            out.bump_shares(host_id);
        }
    }
    Ok(())
}

struct NewFile<'a> {
    share_name: &'a str,
    path: &'a str,
    name: &'a str,
    file_type: &'a str,
    size: Option<u64>,
    permissions: Value,
    readable: bool,
    writable: bool,
    interesting: bool,
    reason: Option<&'a str>,
    extra: Value,
}

/// Inserts a listed file unless (share, path, name) is already stored for the host;
/// a stored row only takes a changed size and the new execution. Returns whether a
/// row was created.
fn insert_file(c: &Connection, execution_id: i64, host_id: i64, f: &NewFile) -> Result<bool> {
    let size = f.size.map(|s| s as i64);
    let existing: Option<i64> = c
        .query_row(
            "SELECT id FROM discovered_files \
             WHERE host_id = ?1 AND file_type != 'share' AND share_name = ?2 AND path = ?3 AND name = ?4 \
             ORDER BY id DESC LIMIT 1",
            params![host_id, f.share_name, f.path, f.name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        if size.is_some() {
            c.execute(
                "UPDATE discovered_files SET size = ?1, execution_id = ?2 WHERE id = ?3 AND size IS NOT ?1",
                params![size, execution_id, id],
            )?;
        }
        return Ok(false);
    }
    c.execute(
        "INSERT INTO discovered_files (host_id, execution_id, share_name, path, name, file_type, size, \
         is_readable, is_writable, is_interesting, interest_reason, permissions, extra_data) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            host_id,
            execution_id,
            f.share_name,
            f.path,
            f.name,
            f.file_type,
            size,
            f.readable,
            f.writable,
            f.interesting,
            f.reason,
            f.permissions.to_string(),
            f.extra.to_string(),
        ],
    )?;
    Ok(true)
}

/// Share name for a generic listing: the item's `share_name` extractor (first match),
/// else the `//host/share` of the command, else `UNKNOWN`.
fn listing_share_name(c: &Connection, execution_id: i64, command: &str, stdout: &str, given: Option<&str>) -> Result<String> {
    if let Some(name) = given.filter(|n| !n.is_empty()) {
        return Ok(name.to_string());
    }
    if let Some(name) = extracted_share_name(c, execution_id, stdout)? {
        return Ok(name);
    }
    Ok(COMMAND_SHARE.captures(command).map_or_else(|| "UNKNOWN".to_string(), |m| m[1].to_string()))
}

fn extracted_share_name(c: &Connection, execution_id: i64, stdout: &str) -> Result<Option<String>> {
    let regex: Option<String> = c
        .query_row(
            "SELECT i.output_regex FROM executions e JOIN checklist_items i ON i.id = e.item_id WHERE e.id = ?1",
            params![execution_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(Value::Object(patterns)) = regex.and_then(|r| serde_json::from_str(&r).ok()) else { return Ok(None) };
    let Some(pattern) = patterns.get("share_name").filter(|p| !p.as_str().is_some_and(|p| p.starts_with("cmd:"))) else {
        return Ok(None);
    };
    let only = Value::Object(Map::from_iter([("share_name".to_string(), pattern.clone())]));
    let no_commands = |_: &str, _: &str| Err(anyhow!("cmd: extractors are not run during discovery"));
    let value = output::extract(stdout, &only, &no_commands).into_iter().next().map(|e| e.value);
    let first = match value {
        Some(Value::Array(a)) => a.into_iter().next(),
        other => other,
    };
    Ok(match first {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    })
}
