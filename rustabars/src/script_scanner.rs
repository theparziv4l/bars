//! Generates service-scan checklist items (one "NSE <TAG> Scan" item per service tag) and the
//! per-host "Host Script Scan" item, in the project's "Nmap Script Scan" group.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::checklists as cl;
use crate::hosts::{self, HostFilter};
use crate::pycompat::{shlex_quote, shlex_split};

const GROUP_NAME: &str = "Nmap Script Scan";
const TIMING: i64 = 4;
const HOST_ITEM_NAME: &str = "Host Script Scan";

/// Service name (lower-cased, trimmed) to canonical host tag.
fn tag_for(service: &str) -> Option<&'static str> {
    Some(match service {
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

/// Service name (lower-cased, trimmed) to NSE script wildcard.
fn scripts_for(service: &str) -> Option<&'static str> {
    Some(match service {
        "http" => "http*",
        "https" => "http*,ssl*",
        "ssl" => "ssl*",
        "ssh" => "ssh*",
        "smb" | "microsoft-ds" | "netbios-ssn" => "smb*",
        "ftp" => "ftp*",
        "smtp" => "smtp*",
        "mysql" => "mysql*",
        "mssql" | "ms-sql-s" => "ms-sql*",
        "rdp" | "ms-wbt-server" => "rdp*",
        "dns" | "domain" => "dns*",
        "snmp" => "snmp*",
        "ldap" => "ldap*",
        "nfs" => "nfs*",
        "vnc" => "vnc*",
        "telnet" => "telnet*",
        "pop3" => "pop3*",
        "imap" => "imap*",
        "kerberos" => "krb5*",
        "msrpc" => "msrpc*",
        "ajp13" => "ajp*",
        _ => return None,
    })
}

/// Outcome of `generate_service_scans`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanResult {
    /// 0 when no open service maps to a tag.
    pub group_id: i64,
    pub item_ids: Vec<i64>,
    /// Open services with no tag or script mapping, as first seen (host id, then service id order),
    /// de-duplicated case-insensitively.
    pub skipped_services: Vec<String>,
}

/// Creates or refreshes the project's "Nmap Script Scan" group with one item per service tag found
/// on open services of live, in-scope hosts. `host_ids` limits the hosts considered (empty = all).
/// Returns the group id and the ids of the created or overwritten items (group 0 and no items
/// when no open service maps to a tag), plus the skipped service names.
///
/// An existing live group of that name is reused (F11: a trashed one is ignored and a new group is
/// made). An existing item of the same name is overwritten, so user edits to it are lost. The
/// timing is the UI default, 4; `extra_args` (when non-empty) is appended to the command after
/// [`clean_extra_args`] (an error there creates nothing).
pub fn generate_service_scans(c: &Connection, project_id: i64, host_ids: &[i64], extra_args: &str) -> Result<ScanResult> {
    let extra_args = clean_extra_args(extra_args)?;
    // tag -> (script pattern of the first service seen, ports)
    let mut skipped_services: Vec<String> = Vec::new();
    let mut tags: BTreeMap<&str, (&str, BTreeSet<i64>)> = BTreeMap::new();
    let filter = HostFilter { excluded: Some(false), ..Default::default() };
    let mut rows = hosts::list(c, project_id, &filter)?.0;
    rows.sort_by_key(|r| r.host.id);
    for mut row in rows.into_iter().filter(|r| host_ids.is_empty() || host_ids.contains(&r.host.id)) {
        row.services.sort_by_key(|s| s.id);
        for s in row.services.iter().filter(|s| s.state == "open") {
            let name = s.name.as_deref().unwrap_or_default();
            let key = name.trim().to_lowercase();
            if let (Some(tag), Some(scripts)) = (tag_for(&key), scripts_for(&key)) {
                tags.entry(tag).or_insert((scripts, BTreeSet::new())).1.insert(s.port);
            } else if !name.is_empty() && !skipped_services.iter().any(|k| k.to_lowercase() == name.to_lowercase()) {
                skipped_services.push(name.to_owned());
            }
        }
    }
    if tags.is_empty() {
        return Ok(ScanResult { group_id: 0, item_ids: vec![], skipped_services });
    }

    let mut template = String::from("nmap -sV --script {scripts} -p {ports} -iL {targets} -T{timing}");
    if !extra_args.is_empty() {
        template.push(' ');
        template.push_str(&extra_args);
    }

    let (group_id, item_ids) = atomic(c, || {
        let group_id = find_or_create_group(
            c,
            project_id,
            "Nmap NSE script scans per service type (targets resolved by host tags)",
        )?;
        let mut ids = Vec::with_capacity(tags.len());
        for (index, (tag, (scripts, ports))) in tags.iter().enumerate() {
            let display = if tag.len() <= 4 { tag.to_uppercase() } else { capitalize(tag) };
            let name = format!("NSE {display} Scan");
            let ports = ports.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            let mut fields = json!({
                "command_template": template,
                "variables": {"scripts": scripts, "ports": ports, "timing": TIMING},
                "target_filter": {"tags": [tag]},
                "parameter_schema": {"targets": {"type": "file"}},
                "output_regex": {"nse_findings": r"\|\s+(\S+):\s+(.+)"},
                "alert_patterns": {"critical": ["VULNERABLE", r"CVE-\d{4}-\d+"], "warning": ["potentially risky", "Anonymous"]},
            });
            let same_name: Option<i64> = c
                .query_row(
                    "SELECT id FROM checklist_items WHERE group_id = ?1 AND name = ?2 ORDER BY id LIMIT 1",
                    params![group_id, name],
                    |r| r.get(0),
                )
                .optional()?;
            ids.push(match same_name {
                Some(id) => {
                    cl::update_item(c, id, &fields)?;
                    id
                }
                None => {
                    fields["name"] = Value::from(name);
                    fields["description"] = Value::from(format!("Nmap NSE scripts for {tag} on discovered hosts (targets from tag filter)"));
                    fields["order_index"] = Value::from(index);
                    cl::create_item(c, group_id, &fields)?
                }
            });
        }
        Ok((group_id, ids))
    })?;
    Ok(ScanResult { group_id, item_ids, skipped_services })
}

/// Runs `f` inside a savepoint: rolled back when it fails.
fn atomic<T>(c: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    c.execute_batch("SAVEPOINT script_scanner")?;
    match f() {
        Ok(v) => {
            c.execute_batch("RELEASE script_scanner")?;
            Ok(v)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK TO script_scanner; RELEASE script_scanner");
            Err(e)
        }
    }
}

/// The project's live "Nmap Script Scan" group, created with `description` when missing (F11).
fn find_or_create_group(c: &Connection, project_id: i64, description: &str) -> Result<i64> {
    let existing = c
        .query_row(
            "SELECT id FROM checklist_groups WHERE project_id = ?1 AND name = ?2 AND is_trashed = 0 ORDER BY id LIMIT 1",
            params![project_id, GROUP_NAME],
            |r| r.get(0),
        )
        .optional()?;
    match existing {
        Some(id) => Ok(id),
        None => cl::create_group(
            c,
            Some(project_id),
            &json!({"name": GROUP_NAME, "description": description, "order_index": 0}),
        ),
    }
}

/// `extra_args` as shell-safe text. Python appends the string raw (command injection through `sh -c`);
/// here it is split like a shell would (quotes, escapes), refused when it holds a shell operator
/// (`; | & < > ( )` outside quotes) or has unbalanced quotes, and rebuilt with each token quoted.
/// Plain options such as `--min-rate 100` come back unchanged; blank gives "".
fn clean_extra_args(extra_args: &str) -> Result<String> {
    let tokens = shlex_split(extra_args).map_err(|e| anyhow!("Invalid extra arguments: {e}"))?;
    if tokens.iter().any(|t| t.chars().all(|c| "();<>|&".contains(c))) {
        bail!("Invalid extra arguments: shell operators are not allowed");
    }
    Ok(tokens.iter().map(|t| shlex_quote(t)).collect::<Vec<_>>().join(" "))
}

/// What one host's script scan runs: all the same for the command and the item.
struct HostScan {
    project_id: i64,
    scripts: String,
    ports: String,
    target: String,
    /// Cleaned, possibly empty.
    extra_args: String,
}

/// Python `launch_host_script_scan` up to the command: the host's open mapped services combine
/// into one sorted, de-duplicated script list and port list. `service_names` limits the
/// services (case-insensitively; a service without a name is not limited). The target is the IP,
/// else the hostname, else the host id.
fn host_scan(c: &Connection, host_id: i64, service_names: Option<&[String]>, extra_args: &str) -> Result<HostScan> {
    let extra_args = clean_extra_args(extra_args)?;
    let row = hosts::get(c, host_id)?;
    if row.host.excluded {
        bail!("Host is excluded from scope");
    }
    let (mut scripts, mut ports) = (BTreeSet::new(), BTreeSet::new());
    for s in row.services.iter().filter(|s| s.state == "open") {
        let name = s.name.as_deref().unwrap_or_default();
        let listed = name.is_empty()
            || service_names.is_none_or(|names| names.iter().any(|n| n.to_lowercase() == name.to_lowercase()));
        if let (true, Some(wild)) = (listed, scripts_for(&name.trim().to_lowercase())) {
            scripts.extend(wild.split(','));
            ports.insert(s.port);
        }
    }
    if scripts.is_empty() {
        bail!("No mapped services found for this host");
    }
    let target = [row.host.ip_address, row.host.hostname]
        .into_iter()
        .flatten()
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| host_id.to_string());
    Ok(HostScan {
        project_id: row.host.project_id,
        scripts: scripts.into_iter().collect::<Vec<_>>().join(","),
        ports: ports.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
        target,
        extra_args,
    })
}

/// The command Python's `launch_host_script_scan` runs for one host:
/// `nmap -sV --script <scripts> -p <ports> <target> -T<timing>[ <extra_args>]`, with `extra_args`
/// cleaned (see [`clean_extra_args`]). Returns the host's project id and the command.
pub fn host_script_scan_command(
    c: &Connection,
    host_id: i64,
    service_names: Option<&[String]>,
    timing: i64,
    extra_args: &str,
) -> Result<(i64, String)> {
    let h = host_scan(c, host_id, service_names, extra_args)?;
    let mut cmd = format!("nmap -sV --script {} -p {} {} -T{timing}", h.scripts, h.ports, h.target);
    if !h.extra_args.is_empty() {
        cmd.push(' ');
        cmd.push_str(&h.extra_args);
    }
    Ok((h.project_id, cmd))
}

/// Python `launch_host_script_scan`, item part: finds or creates the project's "Nmap Script Scan"
/// group and its "Host Script Scan" item and points the item at this host (scripts, ports,
/// target and timing 4 as item variables, cleaned `extra_args` appended to the template).
/// Returns the item id; the caller runs it for the host through the engine. Errors: unknown,
/// excluded or foreign host, no open mapped service, bad `extra_args`; nothing is created then.
///
/// Deviation from Python: Python passes a one-off command as the execution's command override
/// and leaves the shared item generic. Here the item is rewritten per host, so two host scans
/// started at the same moment would race on it.
pub fn host_script_scan_item(c: &Connection, project_id: i64, host_id: i64, extra_args: &str) -> Result<i64> {
    let h = host_scan(c, host_id, None, extra_args)?;
    if h.project_id != project_id {
        bail!("Host not found");
    }
    let mut template = String::from("nmap -sV --script {scripts} -p {ports} {target} -T{timing}");
    if !h.extra_args.is_empty() {
        template.push(' ');
        template.push_str(&h.extra_args);
    }
    let variables = json!({"scripts": h.scripts, "ports": h.ports, "timing": TIMING, "target": h.target});
    atomic(c, || {
        let group_id = find_or_create_group(c, project_id, "Nmap NSE script scans")?;
        let existing: Option<i64> = c
            .query_row(
                "SELECT id FROM checklist_items WHERE group_id = ?1 AND name = ?2 AND is_trashed = 0 ORDER BY id LIMIT 1",
                params![group_id, HOST_ITEM_NAME],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            Some(id) => {
                cl::update_item(c, id, &json!({"command_template": template, "variables": variables}))?;
                Ok(id)
            }
            None => cl::create_item(
                c,
                group_id,
                &json!({
                    "name": HOST_ITEM_NAME,
                    "description": "Per-host NSE script scan (single host)",
                    "command_template": template,
                    "variables": variables,
                    "order_index": 9999,
                }),
            ),
        }
    })
}

/// First letter upper case, the rest lower case (Python `str.capitalize`).
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |f| f.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect())
}
