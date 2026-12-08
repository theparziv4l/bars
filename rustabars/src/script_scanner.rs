//! Generates service-scan checklist items: one "NSE <TAG> Scan" item per service tag,
//! in the project's "Nmap Script Scan" group.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::checklists as cl;
use crate::hosts::{self, HostFilter};

const GROUP_NAME: &str = "Nmap Script Scan";
const TIMING: i64 = 4;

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

/// Creates or refreshes the project's "Nmap Script Scan" group with one item per service tag found
/// on open services of live, in-scope hosts. `host_ids` limits the hosts considered (empty = all).
/// Returns the group id and the ids of the created or overwritten items; `(0, [])` when no open
/// service maps to a tag.
///
/// An existing live group of that name is reused (F11: a trashed one is ignored and a new group is
/// made). An existing item of the same name is overwritten, so user edits to it are lost. The
/// timing is the UI default, 4; `extra_args` (when non-empty) is appended to the command as is.
pub fn generate_service_scans(c: &Connection, project_id: i64, host_ids: &[i64], extra_args: &str) -> Result<(i64, Vec<i64>)> {
    // tag -> (script pattern of the first service seen, ports)
    let mut tags: BTreeMap<&str, (&str, BTreeSet<i64>)> = BTreeMap::new();
    let filter = HostFilter { excluded: Some(false), ..Default::default() };
    let mut rows = hosts::list(c, project_id, &filter)?.0;
    rows.sort_by_key(|r| r.host.id);
    for mut row in rows.into_iter().filter(|r| host_ids.is_empty() || host_ids.contains(&r.host.id)) {
        row.services.sort_by_key(|s| s.id);
        for s in row.services.iter().filter(|s| s.state == "open") {
            let name = s.name.as_deref().unwrap_or_default().trim().to_lowercase();
            if let (Some(tag), Some(scripts)) = (tag_for(&name), scripts_for(&name)) {
                tags.entry(tag).or_insert((scripts, BTreeSet::new())).1.insert(s.port);
            }
        }
    }
    if tags.is_empty() {
        return Ok((0, vec![]));
    }

    let mut template = String::from("nmap -sV --script {scripts} -p {ports} -iL {targets} -T{timing}");
    if !extra_args.is_empty() {
        template.push(' ');
        template.push_str(extra_args);
    }

    c.execute_batch("SAVEPOINT script_scanner")?;
    let result = (|| {
        let existing = c
            .query_row(
                "SELECT id FROM checklist_groups WHERE project_id = ?1 AND name = ?2 AND is_trashed = 0 ORDER BY id LIMIT 1",
                params![project_id, GROUP_NAME],
                |r| r.get(0),
            )
            .optional()?;
        let group_id = match existing {
            Some(id) => id,
            None => cl::create_group(
                c,
                Some(project_id),
                &json!({
                    "name": GROUP_NAME,
                    "description": "Nmap NSE script scans per service type (targets resolved by host tags)",
                    "order_index": 0,
                }),
            )?,
        };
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
    })();
    match result {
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

/// First letter upper case, the rest lower case (Python `str.capitalize`).
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |f| f.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect())
}
