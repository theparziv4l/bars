//! New-project setup: folder, start-date, attacker-ips, default imports. Owned by Task 20.

use crate::db::Paths;
use crate::pycompat::json_dumps;
use crate::projects::{self, NewProject};
use crate::{ad_domains, checklists, flows, variables};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use std::process::Command;

/// Interface name to first IPv4 address from `ip -j addr` output. Loopback is skipped
/// (name starts with `lo`, any case, or link type `loopback`), as are interfaces without
/// an `inet` address. Anything unparsable gives an empty map.
fn ip_map(ip_json: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let Ok(Value::Array(ifaces)) = serde_json::from_str::<Value>(ip_json) else {
        return out;
    };
    for iface in &ifaces {
        let Some(name) = iface.get("ifname").and_then(Value::as_str).filter(|n| !n.is_empty()) else {
            continue;
        };
        if name.to_lowercase().starts_with("lo") || iface.get("link_type").and_then(Value::as_str) == Some("loopback") {
            continue;
        }
        let addrs = iface.get("addr_info").and_then(Value::as_array).into_iter().flatten();
        let first = addrs.filter(|a| a.get("family").and_then(Value::as_str) == Some("inet")).find_map(|a| a.get("local"));
        if let Some(ip @ Value::String(_)) = first {
            out.insert(name.to_string(), ip.clone());
        }
    }
    out
}

/// The first IPv4 address of each non-loopback interface in `ip -j addr` output, in interface order.
pub fn attacker_ips(ip_json: &str) -> Vec<String> {
    ip_map(ip_json).values().filter_map(|v| v.as_str().map(String::from)).collect()
}

/// Runs `ip -j addr`; None (logged) when it cannot run or fails. Blocking: call off the UI thread.
fn host_ip_json() -> Option<String> {
    match Command::new("ip").args(["-j", "addr"]).output() {
        Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => {
            eprintln!("Failed to get host IPs: {}", String::from_utf8_lossy(&o.stderr).trim());
            None
        }
        Err(e) => {
            eprintln!("Error getting host IPs: {e}");
            None
        }
    }
}

/// Seeds the `attacker-ips` variable from `ip -j addr` output; nothing is written when there is
/// no output or no usable interface. Python stores the JSON text itself as a string value.
pub fn seed_attacker_ips(c: &Connection, project_id: i64, ip_json: Option<&str>) -> Result<()> {
    let ips = ip_json.map(ip_map).unwrap_or_default();
    if !ips.is_empty() {
        let text = json_dumps(&Value::Object(ips));
        variables::upsert(c, project_id, "attacker-ips", &Value::String(text), "json", None, None)?;
    }
    Ok(())
}

/// Creates a project and everything a new project gets: folder, `start-date`, `attacker-ips`,
/// the given AD domains (each `fields` object as for `ad_domains::create`; blank names skipped,
/// names stripped, no dedupe) and the default library groups, flows and variables. A failing
/// host-IP lookup or default import is logged and the project is kept, as Python does.
pub fn create_project(c: &mut Connection, paths: &Paths, p: &NewProject, ad_domains: &[Value]) -> Result<i64> {
    let id = projects::create(c, paths, p)?;

    let project = projects::get(c, id)?;
    let start = project.start_date.unwrap_or_else(|| project.created_at.replacen(' ', "T", 1));
    variables::upsert(c, id, "start-date", &Value::String(start), "string", None, None)?;

    seed_attacker_ips(c, id, host_ip_json().as_deref())?;

    let mut domain_ids = Vec::new();
    for fields in ad_domains {
        let name = fields.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let mut fields = fields.clone();
        fields["name"] = json!(name);
        domain_ids.push(ad_domains::create(c, id, &fields)?);
    }

    if let Err(e) = clone_defaults(c, id, None) {
        eprintln!("[ProjectSetup] Auto-import failed: {e}");
    }
    for domain_id in domain_ids {
        if let Err(e) = auto_import_for_domain(c, id, domain_id) {
            eprintln!("[ProjectSetup] Auto-import for domain {domain_id} failed: {e}");
        }
    }
    Ok(id)
}

/// Ids of default-import library templates in `table` with the given auth flag, in display order.
fn default_templates(c: &Connection, table: &str, order: &str, requires_auth: bool) -> Result<Vec<i64>> {
    let sql = format!(
        "SELECT id FROM {table} WHERE project_id IS NULL AND is_template = 1 AND is_default_import = 1
         AND requires_auth = ?1 ORDER BY {order}"
    );
    let ids = c.prepare(&sql)?.query_map(params![requires_auth], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Clones default groups, then default flows (so steps find the project's own items), for one
/// scope: no domain with `requires_auth` false, or a domain with it true.
fn clone_defaults(c: &Connection, project_id: i64, ad_domain_id: Option<i64>) -> Result<()> {
    let requires_auth = ad_domain_id.is_some();
    for id in default_templates(c, "checklist_groups", "order_index, id", requires_auth)? {
        checklists::clone_group(c, id, project_id, ad_domain_id)?;
    }
    for id in default_templates(c, "flows", "id", requires_auth)? {
        flows::clone_into_project(c, id, project_id, ad_domain_id)?;
    }
    for v in variables::library_list(c)?.into_iter().filter(|v| v.is_default_import) {
        let exists = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM project_variables
             WHERE project_id = ?1 AND \"key\" = ?2 AND host_id IS NULL AND ad_domain_id IS ?3)",
            params![project_id, v.key, ad_domain_id],
            |r| r.get::<_, bool>(0),
        )?;
        if !exists {
            variables::upsert_unchecked(c, project_id, &v.key, &v.value, &v.var_type, None, ad_domain_id)?;
        }
    }
    Ok(())
}

/// Domain defaults for a new AD domain: default groups and flows marked `requires_auth`, plus
/// default variables, scoped to the domain. Existing variables are never overwritten.
pub fn auto_import_for_domain(c: &Connection, project_id: i64, ad_domain_id: i64) -> Result<()> {
    clone_defaults(c, project_id, Some(ad_domain_id))
}
