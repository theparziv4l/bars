//! AD domain facts from DNS: the PDC and every DC of a domain, looked up with `dig` against the
//! project's DNS servers, then written to the domain row and to variables commands can use.
//!
//! The NetBIOS domain name comes from a CLDAP ping to a DC (DNS does not hold it).
//!
//! Written variables (domain scope; also the project-wide scope while the project has exactly
//! one domain, so groups without a domain see them too): `domain`, `domain_short`,
//! `domain_tld`, `pdcip`, `pdcfqdn`, `dcips`, `dcfqdns` (lists are space-separated).

use crate::{ad_domains, cldap, variables};
use anyhow::{Result, bail};
use rusqlite::Connection;
use serde_json::Value;
use std::net::IpAddr;
use std::process::Command;

/// Project-wide variable holding the DNS servers (space-separated IPs).
pub const DNS_SERVERS_KEY: &str = "dns_servers";

/// What DNS knows about a domain. The PDC falls back to the first DC when the domain has no
/// PDC record.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct DomainInfo {
    pub pdc_fqdn: Option<String>,
    pub pdc_ip: Option<String>,
    pub dc_fqdns: Vec<String>,
    pub dc_ips: Vec<String>,
    /// NetBIOS domain name (CLDAP ping); None when no DC answered.
    pub netbios: Option<String>,
}

/// The network calls a lookup makes, swappable in tests.
pub struct Tools<'a> {
    /// `dig +short` output for (record type, name, server): [`run_dig`].
    pub dig: &'a dyn Fn(&str, &str, &str) -> Result<String>,
    /// CLDAP ping (DC ip, domain): [`cldap::ping`].
    pub ping: &'a dyn Fn(&str, &str) -> Result<cldap::Netlogon>,
}

/// The real `dig` and CLDAP ping.
pub const SYSTEM: Tools<'static> = Tools { dig: &run_dig, ping: &cldap::ping };

/// DNS servers typed by the user: separated by commas or whitespace; each must be an IP address.
pub fn parse_servers(text: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for s in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
        if s.parse::<IpAddr>().is_err() {
            bail!("not an IP address: {s}");
        }
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

/// The project's DNS servers (empty when unset).
pub fn project_servers(c: &Connection, project_id: i64) -> Result<Vec<String>> {
    let v = variables::list(c, project_id)?
        .into_iter()
        .find(|v| v.key == DNS_SERVERS_KEY && v.host_id.is_none() && v.ad_domain_id.is_none());
    Ok(v.and_then(|v| v.value.as_str().map(String::from)).map(|s| parse_servers(&s).unwrap_or_default()).unwrap_or_default())
}

/// Stores the project's DNS servers; an empty list deletes the variable.
pub fn set_project_servers(c: &Connection, project_id: i64, servers: &[String]) -> Result<()> {
    if servers.is_empty() {
        c.execute(
            "DELETE FROM project_variables WHERE project_id = ?1 AND \"key\" = ?2 AND host_id IS NULL AND ad_domain_id IS NULL",
            rusqlite::params![project_id, DNS_SERVERS_KEY],
        )?;
        return Ok(());
    }
    variables::upsert(c, project_id, DNS_SERVERS_KEY, &Value::String(servers.join(" ")), "string", None, None)?;
    Ok(())
}

/// Host names of `dig +short SRV` lines (`0 100 389 dc01.corp.local.`): lower case, no trailing
/// dot, no duplicates, in answer order. Other lines (comments, errors) are skipped.
fn srv_targets(out: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() != 4 || !f[..3].iter().all(|n| n.parse::<u32>().is_ok()) {
            continue;
        }
        let host = f[3].trim_end_matches('.').to_lowercase();
        if !host.is_empty() && !v.contains(&host) {
            v.push(host);
        }
    }
    v
}

/// Addresses of `dig +short A` output; CNAME lines and errors are skipped.
fn addresses(out: &str) -> Vec<String> {
    out.lines().map(str::trim).filter(|l| l.parse::<IpAddr>().is_ok()).map(String::from).collect()
}

/// `dig @server +short <rtype> <name>`. Blocking (2 s timeout, one try): call off the UI thread.
pub fn run_dig(rtype: &str, name: &str, server: &str) -> Result<String> {
    let out = match Command::new("dig").args([&format!("@{server}"), "+short", "+time=2", "+tries=1", rtype, name]).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("dig not found: install dnsutils (bind9-dnsutils)"),
        Err(e) => bail!("dig failed: {e}"),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let msg = stdout.lines().chain(String::from_utf8_lossy(&out.stderr).lines()).find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        bail!("dig @{server} {name}: {msg}");
    }
    Ok(stdout)
}

/// Looks the domain up on each server in order until one knows a DC. `dig(rtype, name, server)`
/// returns `dig +short` output ([`run_dig`] in the app).
pub fn resolve(domain: &str, servers: &[String], dig: &dyn Fn(&str, &str, &str) -> Result<String>) -> Result<DomainInfo> {
    if servers.is_empty() {
        bail!("no DNS servers set for this project");
    }
    let domain = domain.trim().trim_end_matches('.');
    let mut last_err = None;
    for server in servers {
        let srv = |name: String| dig("SRV", &name, server).map(|o| srv_targets(&o));
        let (pdc, dcs) = match (srv(format!("_ldap._tcp.pdc._msdcs.{domain}")), srv(format!("_ldap._tcp.dc._msdcs.{domain}"))) {
            (Ok(p), Ok(d)) => (p, d),
            (Err(e), _) | (_, Err(e)) => {
                last_err = Some(e);
                continue;
            }
        };
        if pdc.is_empty() && dcs.is_empty() {
            last_err = Some(anyhow::anyhow!("{server} has no DC records for {domain}"));
            continue;
        }
        // The PDC leads the DC list.
        let mut dc_fqdns = dcs;
        if let Some(p) = pdc.first() {
            dc_fqdns.retain(|h| h != p);
            dc_fqdns.insert(0, p.clone());
        }
        let ip_of = |host: &str| dig("A", host, server).ok().and_then(|o| addresses(&o).into_iter().next());
        let ips: Vec<(String, Option<String>)> = dc_fqdns.iter().map(|h| (h.clone(), ip_of(h))).collect();
        let pdc_fqdn = pdc.first().or(dc_fqdns.first()).cloned();
        let pdc_ip = ips.iter().find(|(h, _)| Some(h) == pdc_fqdn.as_ref()).and_then(|(_, ip)| ip.clone());
        let mut dc_ips: Vec<String> = Vec::new();
        for ip in ips.into_iter().filter_map(|(_, ip)| ip) {
            if !dc_ips.contains(&ip) {
                dc_ips.push(ip);
            }
        }
        return Ok(DomainInfo { pdc_fqdn, pdc_ip, dc_fqdns, dc_ips, netbios: None });
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no answer for {domain}")))
}

/// [`resolve`], then the NetBIOS name from the first DC (PDC first) that answers a CLDAP ping.
/// A silent DC is not an error: the name stays unknown. At most three DCs are tried (2 s each).
pub fn lookup(domain: &str, servers: &[String], tools: &Tools) -> Result<DomainInfo> {
    let mut info = resolve(domain, servers, tools.dig)?;
    let domain = domain.trim().trim_end_matches('.');
    let mut tried: Vec<&String> = Vec::new();
    for ip in info.pdc_ip.iter().chain(&info.dc_ips) {
        if !tried.contains(&ip) && tried.len() < 3 {
            tried.push(ip);
        }
    }
    let ips = tried.into_iter();
    info.netbios = ips.filter_map(|ip| (tools.ping)(ip, domain).ok()).map(|n| n.netbios_domain).find(|n| !n.is_empty());
    Ok(info)
}

/// `CORP.LOCAL` style top-level label of a domain name.
fn tld(domain: &str) -> String {
    domain.trim_end_matches('.').rsplit('.').next().unwrap_or("").to_uppercase()
}

/// Variable key and value pairs for a domain; empty values are left out (never overwrite with
/// nothing).
pub fn variable_values(domain: &str, info: &DomainInfo) -> Vec<(&'static str, String)> {
    let pairs = [
        ("domain", domain.to_string()),
        ("domain_short", info.netbios.clone().unwrap_or_default()),
        ("domain_tld", tld(domain)),
        ("pdcip", info.pdc_ip.clone().unwrap_or_default()),
        ("pdcfqdn", info.pdc_fqdn.clone().unwrap_or_default()),
        ("dcips", info.dc_ips.join(" ")),
        ("dcfqdns", info.dc_fqdns.join(" ")),
    ];
    pairs.into_iter().filter(|(_, v)| !v.is_empty()).collect()
}

/// Every variable key [`apply`] may write, in display order.
pub const VARIABLE_KEYS: [&str; 7] = ["domain", "domain_short", "domain_tld", "pdcip", "pdcfqdn", "dcips", "dcfqdns"];

/// Saves the info: the domain row's DC IP / FQDN / NetBIOS name, the domain variables and, while the project has
/// exactly one domain, the project-wide ones. Returns whether the project-wide ones were written.
pub fn apply(c: &Connection, domain_id: i64, info: &DomainInfo) -> Result<bool> {
    let d = ad_domains::get(c, domain_id)?;
    let tx = crate::db::write_tx(c)?;
    let mut patch = serde_json::Map::new();
    if let Some(ip) = &info.pdc_ip {
        patch.insert("dc_ip".into(), Value::String(ip.clone()));
    }
    if let Some(f) = &info.pdc_fqdn {
        patch.insert("dc_fqdn".into(), Value::String(f.clone()));
    }
    if let Some(n) = &info.netbios {
        patch.insert("netbios_name".into(), Value::String(n.clone()));
    }
    ad_domains::update(&tx, domain_id, &Value::Object(patch))?;
    let live: i64 = tx.query_row(
        "SELECT COUNT(*) FROM ad_domains WHERE project_id = ?1 AND deleted_at IS NULL",
        [d.project_id],
        |r| r.get(0),
    )?;
    let global = live == 1;
    for (k, v) in variable_values(&d.name, info) {
        let v = Value::String(v);
        variables::upsert(&tx, d.project_id, k, &v, "string", None, Some(domain_id))?;
        if global {
            variables::upsert(&tx, d.project_id, k, &v, "string", None, None)?;
        }
    }
    tx.commit()?;
    Ok(global)
}

/// A one-line result for the user: what was found (Ok), or why not (Err).
pub fn summary(domain: &str, r: &Result<DomainInfo>) -> std::result::Result<String, String> {
    match r {
        Ok(i) => Ok(format!(
            "{domain}: PDC {} ({}), {} DC(s), NetBIOS {}",
            i.pdc_fqdn.as_deref().unwrap_or("?"),
            i.pdc_ip.as_deref().unwrap_or("no IP"),
            i.dc_fqdns.len(),
            i.netbios.as_deref().unwrap_or("? (no CLDAP answer)")
        )),
        Err(e) => Err(format!("{domain}: {e:#}")),
    }
}

/// Resolves and saves every live domain of the project with the project's DNS servers (none set:
/// nothing to do). One [`summary`] per domain. Blocking.
pub fn resolve_project(
    c: &Connection,
    project_id: i64,
    tools: &Tools,
) -> Result<Vec<std::result::Result<String, String>>> {
    let servers = project_servers(c, project_id)?;
    if servers.is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    for d in ad_domains::list(c, project_id)? {
        let r = lookup(&d.name, &servers, tools);
        if let Ok(info) = &r {
            apply(c, d.id, info)?;
        }
        lines.push(summary(&d.name, &r));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dig_output() {
        let srv = "0 100 389 DC01.corp.local.\n;; comment\n0 100 389 dc02.corp.local.\n0 100 389 dc01.corp.local.\n";
        assert_eq!(srv_targets(srv), ["dc01.corp.local", "dc02.corp.local"]);
        assert!(srv_targets(";; connection timed out; no servers could be reached\n").is_empty());
        assert_eq!(addresses("alias.corp.local.\n10.0.0.5\nfe80::1\n"), ["10.0.0.5", "fe80::1"]);
        assert_eq!(tld("corp.local."), "LOCAL");
    }

    #[test]
    fn servers_are_ips() {
        assert_eq!(parse_servers(" 10.0.0.53, 10.0.0.54  10.0.0.53 ").unwrap(), ["10.0.0.53", "10.0.0.54"]);
        assert!(parse_servers("10.0.0.53, dns.corp").is_err());
        assert!(parse_servers("").unwrap().is_empty());
    }
}
