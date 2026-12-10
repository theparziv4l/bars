use anyhow::{Result, bail};
use rustabars::cldap::Netlogon;
use rustabars::dns_resolve::{self, DomainInfo, Tools};
use rustabars::{ad_domains, variables};
use serde_json::{Value, json};

/// A fake `dig`: answers for 10.0.0.53 only; 10.0.0.99 times out.
fn dig(rtype: &str, name: &str, server: &str) -> Result<String> {
    if server == "10.0.0.99" {
        bail!("dig @10.0.0.99 {name}: ;; connection timed out; no servers could be reached");
    }
    Ok(match (rtype, name) {
        ("SRV", "_ldap._tcp.pdc._msdcs.corp.local") => "0 100 389 dc01.corp.local.\n",
        ("SRV", "_ldap._tcp.dc._msdcs.corp.local") => "0 100 389 dc02.corp.local.\n0 100 389 dc01.corp.local.\n",
        ("A", "dc01.corp.local") => "10.0.0.10\n",
        ("A", "dc02.corp.local") => "10.0.0.11\n",
        // No PDC record: the first DC stands in.
        ("SRV", "_ldap._tcp.dc._msdcs.dev.local") => "0 100 389 dcdev.dev.local.\n",
        ("A", "dcdev.dev.local") => "10.1.0.10\n",
        _ => "",
    }
    .to_string())
}

/// A fake CLDAP ping: dc01 (the PDC) is silent, dc02 answers for corp.local.
fn ping(ip: &str, domain: &str) -> Result<Netlogon> {
    match (ip, domain) {
        ("10.0.0.11", "corp.local") => Ok(Netlogon { netbios_domain: "CORP".into(), dc_netbios: "DC02".into(), ..Default::default() }),
        _ => bail!("no CLDAP answer from {ip}"),
    }
}

const TOOLS: Tools<'static> = Tools { dig: &dig, ping: &ping };

fn servers(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
}

#[test]
fn resolves_pdc_and_dcs_with_failover() {
    let info = dns_resolve::resolve("corp.local", &servers(&["10.0.0.99", "10.0.0.53"]), &dig).unwrap();
    assert_eq!(
        info,
        DomainInfo {
            pdc_fqdn: Some("dc01.corp.local".into()),
            pdc_ip: Some("10.0.0.10".into()),
            dc_fqdns: vec!["dc01.corp.local".into(), "dc02.corp.local".into()],
            dc_ips: vec!["10.0.0.10".into(), "10.0.0.11".into()],
            netbios: None,
        }
    );
    // The NetBIOS name comes from the first DC that answers the CLDAP ping.
    let full = dns_resolve::lookup("corp.local", &servers(&["10.0.0.53"]), &TOOLS).unwrap();
    assert_eq!(full.netbios.as_deref(), Some("CORP"));
    // No DC answers: still a result, the name stays unknown.
    let dev = dns_resolve::lookup("dev.local", &servers(&["10.0.0.53"]), &TOOLS).unwrap();
    assert_eq!((dev.pdc_ip.as_deref(), dev.netbios), (Some("10.1.0.10"), None));
    let dev = dns_resolve::resolve("dev.local.", &servers(&["10.0.0.53"]), &dig).unwrap();
    assert_eq!((dev.pdc_fqdn.as_deref(), dev.pdc_ip.as_deref()), (Some("dcdev.dev.local"), Some("10.1.0.10")));

    let err = dns_resolve::resolve("nope.local", &servers(&["10.0.0.53"]), &dig).unwrap_err();
    assert!(format!("{err:#}").contains("no DC records"), "{err:#}");
    let err = dns_resolve::resolve("corp.local", &servers(&["10.0.0.99"]), &dig).unwrap_err();
    assert!(format!("{err:#}").contains("timed out"), "{err:#}");
    assert!(dns_resolve::resolve("corp.local", &[], &dig).is_err());
}

fn var(c: &rusqlite::Connection, p: i64, key: &str, domain: Option<i64>) -> Option<Value> {
    variables::list(c, p).unwrap().into_iter().find(|v| v.key == key && v.host_id.is_none() && v.ad_domain_id == domain).map(|v| v.value)
}

#[test]
fn saves_to_domain_and_project_while_single() {
    let c = rustabars::db::open_memory().unwrap();
    let p = c.execute("INSERT INTO projects (name) VALUES ('P')", []).map(|_| c.last_insert_rowid()).unwrap();
    let corp = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    // Library defaults leave empty project-wide rows; resolving fills them.
    variables::upsert_unchecked(&c, p, "pdcip", &json!(""), "string", None, None).unwrap();

    // Nothing happens without DNS servers.
    assert!(dns_resolve::resolve_project(&c, p, &TOOLS).unwrap().is_empty());
    dns_resolve::set_project_servers(&c, p, &servers(&["10.0.0.53"])).unwrap();
    assert_eq!(dns_resolve::project_servers(&c, p).unwrap(), ["10.0.0.53"]);

    let lines = dns_resolve::resolve_project(&c, p, &TOOLS).unwrap();
    assert_eq!(lines, [Ok("corp.local: PDC dc01.corp.local (10.0.0.10), 2 DC(s), NetBIOS CORP".to_string())]);
    let d = ad_domains::get(&c, corp).unwrap();
    assert_eq!((d.dc_ip.as_deref(), d.dc_fqdn.as_deref()), (Some("10.0.0.10"), Some("dc01.corp.local")));
    assert_eq!(d.netbios_name.as_deref(), Some("CORP"));
    for scope in [Some(corp), None] {
        assert_eq!(var(&c, p, "pdcip", scope), Some(json!("10.0.0.10")));
        assert_eq!(var(&c, p, "pdcfqdn", scope), Some(json!("dc01.corp.local")));
        assert_eq!(var(&c, p, "domain", scope), Some(json!("corp.local")));
        assert_eq!(var(&c, p, "domain_short", scope), Some(json!("CORP")));
        assert_eq!(var(&c, p, "domain_tld", scope), Some(json!("LOCAL")));
        assert_eq!(var(&c, p, "dcips", scope), Some(json!("10.0.0.10 10.0.0.11")));
    }

    // A second domain: only its own scope; the project-wide values stay those of the first.
    let dev = ad_domains::create(&c, p, &json!({"name": "dev.local"})).unwrap();
    let info = dns_resolve::lookup("dev.local", &servers(&["10.0.0.53"]), &TOOLS).unwrap();
    assert!(!dns_resolve::apply(&c, dev, &info).unwrap());
    assert_eq!(var(&c, p, "pdcip", Some(dev)), Some(json!("10.1.0.10")));
    assert_eq!(var(&c, p, "pdcip", None), Some(json!("10.0.0.10")));
    // Unknown NetBIOS: nothing written for it, the first domain's tag stays its own.
    assert_eq!(var(&c, p, "domain_short", Some(dev)), None);
    assert_eq!(var(&c, p, "domain_short", None), Some(json!("CORP")));
    assert_eq!(ad_domains::get(&c, dev).unwrap().netbios_name, None);

    // Clearing the servers removes the variable.
    dns_resolve::set_project_servers(&c, p, &[]).unwrap();
    assert!(dns_resolve::project_servers(&c, p).unwrap().is_empty());
}
