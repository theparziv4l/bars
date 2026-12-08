mod common;

use common::{db, seed_host, seed_item, seed_project};
use rusqlite::{Connection, params};
use rustabars::discovery::{self, Discovered};
use serde_json::{Value, json};

const NMAP: &str = "Nmap scan report for dc01 (10.0.0.5)\n\
Host is up (0.001s latency).\n\
PORT    STATE    SERVICE      VERSION\n\
445/tcp filtered microsoft-ds\n\
80/tcp  open     http         nginx 1.18\n\
| http-title: go to 10.0.0.9\n\
|_Requested resource was /login\n";

const NXC: &str = "SMB         10.0.0.7   445    SRV1   [*] Windows Server 2019 Build 17763 x64 \
(name:SRV1) (domain:corp.local) (signing:True) (SMBv1:False)\n";
const NXC_NODOMAIN: &str = "SMB         10.0.0.7   445    SRV1   [*] Windows Server 2022 (name:SRV1)\n";

const NXC_SHARES: &str = "SMB  10.0.0.1 445  H1  [*] Enumerated shares\n\
SMB  10.0.0.1 445  H1  Share  Permissions  Remark\n\
SMB  10.0.0.1 445  H1  -----  -----------  ------\n\
SMB  10.0.0.1 445  H1  data   READ\n\
SMB  10.0.0.2 445  H2  [*] Enumerated shares\n\
SMB  10.0.0.2 445  H2  Share  Permissions  Remark\n\
SMB  10.0.0.2 445  H2  -----  -----------  ------\n\
SMB  10.0.0.2 445  H2  data   READ,WRITE\n";

const SMBCLIENT_LS: &str = concat!(
    "  .                                   D        0  Mon Jan 20 10:00:00 2025\n",
    "  ..                                  D        0  Mon Jan 20 10:00:00 2025\n",
    "  passwords.txt                       A      123  Mon Jan 20 10:00:00 2025\n",
    "  notes.txt                           A       45  Mon Jan 20 10:00:00 2025\n",
);
const LS_CMD: &str = "smbclient //10.0.0.1/data -c ls";

const SMBMAP_R: &str = "[+] IP: 10.0.0.1:445\tName: h1\n\
\tDisk                                                  Permissions\tComment\n\
\t----                                                  -----------\t-------\n\
\tdata                                                  READ ONLY\t\n\
\t./data\n\
\tdr--r--r--                0 Mon Jan 20 10:00:00 2025\t.\n\
\tfr--r--r--              123 Mon Jan 20 10:00:00 2025\tpasswords.txt\n\
\t./data//sub\n\
\tfr--r--r--               45 Mon Jan 20 10:00:00 2025\tnotes.txt\n";

struct Setup {
    c: Connection,
    project: i64,
    item: i64,
    host: i64,
}

/// Project with one item and an execution host with `host_ip`.
fn setup(host_ip: &str) -> Setup {
    let c = db();
    let project = seed_project(&c, "P");
    let item = seed_item(&c, Some(project), "cmd");
    let host = seed_host(&c, project, host_ip);
    Setup { c, project, item, host }
}

impl Setup {
    fn execution(&self, command: &str, stdout: &str) -> i64 {
        self.c
            .execute(
                "INSERT INTO executions (item_id, host_id, command, stdout) VALUES (?1, ?2, ?3, ?4)",
                params![self.item, self.host, command, stdout],
            )
            .unwrap();
        self.c.last_insert_rowid()
    }

    fn run(&self, command: &str, stdout: &str) -> Discovered {
        let ex = self.execution(command, stdout);
        discovery::persist(&self.c, self.project, ex, Some(self.host), command, stdout, None).unwrap()
    }

    fn host_by_ip(&self, ip: &str) -> Option<i64> {
        self.c
            .query_row(
                "SELECT id FROM hosts WHERE project_id = ?1 AND ip_address = ?2 AND deleted_at IS NULL",
                params![self.project, ip],
                |r| r.get(0),
            )
            .ok()
    }

    fn live_ips(&self) -> Vec<String> {
        let mut st = self.c.prepare("SELECT ip_address FROM hosts WHERE deleted_at IS NULL ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }
}

fn host_col(c: &Connection, id: i64, col: &str) -> Option<String> {
    c.query_row(&format!("SELECT {col} FROM hosts WHERE id = ?1"), params![id], |r| r.get(0)).unwrap()
}

fn host_json(c: &Connection, id: i64, col: &str) -> Value {
    serde_json::from_str(&host_col(c, id, col).unwrap()).unwrap()
}

fn add_service(c: &Connection, host: i64, port: i64, name: &str, state: &str, extra: Value) {
    c.execute(
        "INSERT INTO services (host_id, port, protocol, name, state, extra_data) VALUES (?1, ?2, 'tcp', ?3, ?4, ?5)",
        params![host, port, name, state, extra.to_string()],
    )
    .unwrap();
}

struct Svc {
    port: i64,
    name: Option<String>,
    product: Option<String>,
    version: Option<String>,
    state: String,
    extra: Value,
}

fn services(c: &Connection, host: i64) -> Vec<Svc> {
    let mut st = c
        .prepare("SELECT port, name, product, version, state, extra_data FROM services WHERE host_id = ?1 ORDER BY port, id")
        .unwrap();
    st.query_map(params![host], |r| {
        let extra: String = r.get(5)?;
        Ok(Svc {
            port: r.get(0)?,
            name: r.get(1)?,
            product: r.get(2)?,
            version: r.get(3)?,
            state: r.get(4)?,
            extra: serde_json::from_str(&extra).unwrap(),
        })
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

struct ShareRow {
    host_id: i64,
    name: String,
    readable: bool,
    writable: bool,
    permissions: Value,
    extra: Value,
    interesting: bool,
}

fn shares(c: &Connection) -> Vec<ShareRow> {
    let mut st = c
        .prepare(
            "SELECT host_id, share_name, is_readable, is_writable, permissions, extra_data, is_interesting \
             FROM discovered_files WHERE file_type = 'share' ORDER BY id",
        )
        .unwrap();
    st.query_map([], |r| {
        let (p, e): (String, String) = (r.get(4)?, r.get(5)?);
        Ok(ShareRow {
            host_id: r.get(0)?,
            name: r.get(1)?,
            readable: r.get(2)?,
            writable: r.get(3)?,
            permissions: serde_json::from_str(&p).unwrap(),
            extra: serde_json::from_str(&e).unwrap(),
            interesting: r.get(6)?,
        })
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

type FileRow = (String, String, String, String, Option<i64>);

/// (share_name, path, name, file_type, size) of the non-share rows, by id.
fn files(c: &Connection) -> Vec<FileRow> {
    let mut st = c
        .prepare("SELECT share_name, path, name, file_type, size FROM discovered_files WHERE file_type != 'share' ORDER BY id")
        .unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(|r| r.unwrap()).collect()
}

fn file_col(c: &Connection, name: &str, col: &str) -> String {
    c.query_row(&format!("SELECT CAST({col} AS TEXT) FROM discovered_files WHERE name = ?1"), params![name], |r| r.get(0)).unwrap()
}

// ------------------------------------------------------------------ hosts and services

#[test]
fn ipv4_sweep_creates_hosts() {
    let s = setup("10.0.0.5");
    let out = s.run("nmap -sV 10.0.0.5", NMAP);
    let new = s.host_by_ip("10.0.0.9").expect("sweep host");
    assert_eq!(out.created_hosts, vec![new]);
    assert_eq!(host_json(&s.c, new, "extra_data"), json!({"discovery_method": "auto_output_scan"}));
    // The execution host is not duplicated.
    assert_eq!(s.live_ips(), vec!["10.0.0.5", "10.0.0.9"]);
}

#[test]
fn ipv4_sweep_skips_existing_sorted_and_reserved() {
    let s = setup("10.0.0.5");
    seed_host(&s.c, s.project, "10.0.0.4");
    let out = s.run("cat hosts.txt", "10.0.0.20 10.0.0.4 127.0.0.1 224.0.0.1 240.0.0.1 10.0.0.3 1.2.3.4.5\n");
    let ips: Vec<String> = out.created_hosts.iter().map(|id| host_col(&s.c, *id, "ip_address").unwrap()).collect();
    assert_eq!(ips, vec!["10.0.0.20", "10.0.0.3"]);
}

#[test]
fn service_parse_creates_services_and_updates_host() {
    let s = setup("10.0.0.5");
    let out = s.run("nmap -sV 10.0.0.5", NMAP);
    let svcs = services(&s.c, s.host);
    assert_eq!(svcs.len(), 2);
    assert_eq!(svcs[0].port, 80);
    assert_eq!(svcs[0].name.as_deref(), Some("http"));
    assert_eq!(svcs[0].version.as_deref(), Some("nginx 1.18"));
    assert_eq!(svcs[1].state, "filtered");
    // The execution host got the nmap hostname, so it is reported updated.
    assert_eq!(host_col(&s.c, s.host, "hostname").as_deref(), Some("dc01"));
    assert_eq!(out.updated_hosts, vec![s.host]);
}

#[test]
fn nse_scripts_merged_into_existing_service() {
    let s = setup("10.0.0.5");
    add_service(&s.c, s.host, 80, "http", "open", json!({"nse_scripts": {"old-script": "keep"}}));
    s.run("nmap -sV 10.0.0.5", NMAP);
    let svc = services(&s.c, s.host).into_iter().find(|v| v.port == 80).unwrap();
    let scripts = &svc.extra["nse_scripts"];
    assert_eq!(scripts["old-script"], "keep");
    assert!(scripts["http-title"].as_str().unwrap().contains("go to 10.0.0.9"));
}

#[test]
fn filtered_port_does_not_tag_host() {
    let s = setup("10.0.0.5");
    s.run("nmap -sV 10.0.0.5", NMAP);
    let tags = host_json(&s.c, s.host, "tags");
    assert!(tags.as_array().unwrap().contains(&json!("http")));
    assert!(!tags.as_array().unwrap().contains(&json!("smb")));
}

#[test]
fn tags_sorted_never_removed_and_include_stored_open_services() {
    let s = setup("10.0.0.5");
    s.c.execute("UPDATE hosts SET tags = '[\"zzz\"]' WHERE id = ?1", params![s.host]).unwrap();
    add_service(&s.c, s.host, 22, "ssh", "open", json!({}));
    add_service(&s.c, s.host, 3389, "ms-wbt-server", "closed", json!({}));
    s.run("nmap -sV 10.0.0.5", NMAP);
    assert_eq!(host_json(&s.c, s.host, "tags"), json!(["http", "ssh", "zzz"]));
}

#[test]
fn service_name_never_downgrades_to_generic() {
    let s = setup("10.0.0.5");
    add_service(&s.c, s.host, 80, "http", "open", json!({}));
    s.c.execute("UPDATE services SET product = 'nginx', version = '1.18' WHERE port = 80", []).unwrap();
    s.run("nmap -sV 10.0.0.5", "Nmap scan report for 10.0.0.5\nPORT   STATE SERVICE\n80/tcp open  tcpwrapped\n");
    let svc = &services(&s.c, s.host)[0];
    assert_eq!(svc.name.as_deref(), Some("http"));
    assert_eq!(svc.product.as_deref(), Some("nginx"));
    assert_eq!(svc.version.as_deref(), Some("1.18"));
}

#[test]
fn specific_service_name_replaces_generic() {
    let s = setup("10.0.0.5");
    add_service(&s.c, s.host, 80, "tcpwrapped", "open", json!({}));
    s.run("nmap -sV 10.0.0.5", "Nmap scan report for 10.0.0.5\nPORT   STATE SERVICE\n80/tcp open  http\n");
    assert_eq!(services(&s.c, s.host)[0].name.as_deref(), Some("http"));
}

#[test]
fn duplicate_parsed_services_merged_into_one_row() {
    let s = setup("10.0.0.5");
    s.run(
        "nmap -sV 10.0.0.5",
        "Nmap scan report for 10.0.0.5\nPORT   STATE SERVICE VERSION\n80/tcp open  tcpwrapped\n80/tcp open  http nginx 1.18\n",
    );
    let svcs = services(&s.c, s.host);
    assert_eq!(svcs.len(), 1);
    assert_eq!(svcs[0].name.as_deref(), Some("http"));
}

#[test]
fn netexec_does_not_clobber_hostname_and_builds_fqdn() {
    let s = setup("10.0.0.7");
    s.c.execute("UPDATE hosts SET hostname = 'my-label' WHERE id = ?1", params![s.host]).unwrap();
    let out = s.run("nxc smb 10.0.0.7", NXC);
    assert_eq!(host_col(&s.c, s.host, "hostname").as_deref(), Some("my-label"));
    assert_eq!(host_col(&s.c, s.host, "fqdn").as_deref(), Some("SRV1.corp.local"));
    assert!(host_col(&s.c, s.host, "os_info").unwrap().starts_with("Windows Server 2019"));
    let extra = host_json(&s.c, s.host, "extra_data");
    assert_eq!(extra["domain"], "corp.local");
    assert_eq!(extra["smb_signing"], true);
    assert_eq!(out.updated_hosts, vec![s.host]);
}

#[test]
fn netexec_netbios_domain_is_not_fqdn() {
    let s = setup("10.0.0.7");
    s.run("nxc smb 10.0.0.7", &NXC.replace("corp.local", "CORP"));
    assert_eq!(host_col(&s.c, s.host, "fqdn"), None);
    assert_eq!(host_col(&s.c, s.host, "hostname").as_deref(), Some("SRV1"));
}

#[test]
fn only_nxc_banner_overwrites_os_info() {
    let s = setup("10.0.0.7");
    s.c.execute("UPDATE hosts SET os_info = 'Windows' WHERE id = ?1", params![s.host]).unwrap();
    s.run("nxc smb 10.0.0.7", NXC_NODOMAIN);
    assert_eq!(host_col(&s.c, s.host, "os_info").as_deref(), Some("Windows"));
    // A real banner does overwrite.
    s.run("nxc smb 10.0.0.7", NXC);
    assert!(host_col(&s.c, s.host, "os_info").unwrap().starts_with("Windows Server 2019"));
}

#[test]
fn fqdn_repaired_when_it_equals_bare_domain() {
    let s = setup("10.0.0.7");
    s.c.execute("UPDATE hosts SET fqdn = 'corp.local' WHERE id = ?1", params![s.host]).unwrap();
    s.run("nxc smb 10.0.0.7", NXC);
    assert_eq!(host_col(&s.c, s.host, "fqdn").as_deref(), Some("SRV1.corp.local"));
    // An fqdn the user set is kept.
    s.c.execute("UPDATE hosts SET fqdn = 'mine.example' WHERE id = ?1", params![s.host]).unwrap();
    s.run("nxc smb 10.0.0.7", NXC);
    assert_eq!(host_col(&s.c, s.host, "fqdn").as_deref(), Some("mine.example"));
}

#[test]
fn extra_data_copy_on_write_per_key() {
    let s = setup("10.0.0.7");
    s.c.execute("UPDATE hosts SET extra_data = '{\"note\": 1, \"smb_signing\": false}' WHERE id = ?1", params![s.host]).unwrap();
    s.run("nxc smb 10.0.0.7", NXC);
    let extra = host_json(&s.c, s.host, "extra_data");
    assert_eq!(extra["note"], 1);
    assert_eq!(extra["smb_signing"], true);
}

#[test]
fn unchanged_host_is_not_reported_updated() {
    let s = setup("10.0.0.7");
    s.run("nxc smb 10.0.0.7", NXC);
    let again = s.run("nxc smb 10.0.0.7", NXC);
    assert_eq!(again, Discovered::default());
}

#[test]
fn nmap_hostname_attributes_to_execution_host() {
    // Batch child: the host row carries the hostname as its address.
    let s = setup("dc01");
    s.run("nmap -sV dc01", NMAP);
    let ports: Vec<i64> = services(&s.c, s.host).iter().map(|v| v.port).collect();
    assert_eq!(ports, vec![80, 445]);
    assert!(!s.live_ips().contains(&"10.0.0.5".to_string()));
}

#[test]
fn new_host_created_when_scan_reports_other_ip() {
    let s = setup("10.0.0.1");
    let out = s.run("nmap -sV 10.0.0.0/30", NMAP);
    let new = s.host_by_ip("10.0.0.5").unwrap();
    assert!(out.created_hosts.contains(&new));
    assert_eq!(host_json(&s.c, new, "extra_data")["discovery_method"], "auto_service_scan");
    assert_eq!(services(&s.c, new).len(), 2);
    assert!(services(&s.c, s.host).is_empty());
}

#[test]
fn soft_deleted_host_not_reused() {
    let c = db();
    let project = seed_project(&c, "P");
    let item = seed_item(&c, Some(project), "cmd");
    let ghost = seed_host(&c, project, "10.0.0.5");
    c.execute("UPDATE hosts SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", params![ghost]).unwrap();
    c.execute("INSERT INTO executions (item_id, command, stdout) VALUES (?1, 'nmap -sV 10.0.0.5', ?2)", params![item, NMAP]).unwrap();
    let ex = c.last_insert_rowid();
    let out = discovery::persist(&c, project, ex, None, "nmap -sV 10.0.0.5", NMAP, None).unwrap();
    let live: Vec<i64> = c
        .prepare("SELECT id FROM hosts WHERE ip_address = '10.0.0.5' AND deleted_at IS NULL")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(live.len(), 1);
    assert_ne!(live[0], ghost);
    assert!(out.created_hosts.contains(&live[0]));
    assert!(services(&c, ghost).is_empty());
}

#[test]
fn host_insert_race_reselects() {
    let s = setup("10.0.0.5");
    let (id, created) = discovery::insert_host_or_existing(&s.c, s.project, "10.0.0.5", "auto_service_scan").unwrap();
    assert_eq!((id, created), (s.host, false));
    let (id, created) = discovery::insert_host_or_existing(&s.c, s.project, "10.0.0.6", "auto_service_scan").unwrap();
    assert!(created);
    assert_eq!(s.host_by_ip("10.0.0.6"), Some(id));
}

#[test]
fn empty_stdout_does_nothing() {
    let s = setup("10.0.0.5");
    let ex = s.execution("nmap -sV 10.0.0.5", "");
    let out = discovery::persist(&s.c, s.project, ex, Some(s.host), "nmap -sV 10.0.0.5", "", None).unwrap();
    assert_eq!(out, Discovered::default());
    assert!(services(&s.c, s.host).is_empty());
}

#[test]
fn failure_rolls_back_discovery_only() {
    let s = setup("10.0.0.5");
    s.c.execute_batch(
        "CREATE TRIGGER boom BEFORE INSERT ON hosts WHEN NEW.ip_address = '10.0.0.9' \
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .unwrap();
    s.c.execute_batch("BEGIN").unwrap();
    s.c.execute("UPDATE hosts SET notes = 'outer' WHERE id = ?1", params![s.host]).unwrap();
    let ex = s.execution("nmap -sV 10.0.0.5", NMAP);
    let err = discovery::persist(&s.c, s.project, ex, Some(s.host), "nmap -sV 10.0.0.5", NMAP, None);
    assert!(err.is_err());
    s.c.execute_batch("COMMIT").unwrap();
    // The caller's own write survives; the services parsed before the failure do not.
    assert_eq!(host_col(&s.c, s.host, "notes").as_deref(), Some("outer"));
    assert!(services(&s.c, s.host).is_empty());
    assert_eq!(host_col(&s.c, s.host, "hostname"), None);
}

// ------------------------------------------------------------------ shares

fn two_host_setup() -> (Setup, i64) {
    let s = setup("10.0.0.1");
    let h2 = seed_host(&s.c, s.project, "10.0.0.2");
    (s, h2)
}

#[test]
fn share_goes_to_own_ip_host() {
    let (s, h2) = two_host_setup();
    let out = s.run("nxc smb 10.0.0.0/30 --shares", NXC_SHARES);
    let rows = shares(&s.c);
    assert_eq!(rows.len(), 2);
    let by_host = |h: i64| rows.iter().find(|r| r.host_id == h).unwrap();
    assert!(!by_host(s.host).writable);
    assert!(by_host(h2).writable);
    assert_eq!(by_host(h2).permissions, json!({"access_level": "read_write", "share_type": "smb"}));
    assert_eq!(out.shares, vec![(s.host, 1), (h2, 1)]);
}

#[test]
fn unknown_ip_falls_back_to_execution_host_and_dedupes() {
    let s = setup("10.0.0.1");
    let out = s.run("nxc smb 10.0.0.0/30 --shares", NXC_SHARES);
    let rows = shares(&s.c);
    assert_eq!(rows.iter().map(|r| r.host_id).collect::<Vec<_>>(), vec![s.host]);
    // The 10.0.0.2 row (READ,WRITE) lands on the same host and escalates the share.
    assert!(rows[0].writable);
    assert_eq!(out.shares, vec![(s.host, 2)]);
}

#[test]
fn soft_deleted_host_does_not_receive_shares() {
    let (s, h2) = two_host_setup();
    s.c.execute("UPDATE hosts SET deleted_at = '2026-01-01 00:00:00.000' WHERE id = ?1", params![h2]).unwrap();
    s.run("nxc smb 10.0.0.0/30 --shares", NXC_SHARES);
    assert!(shares(&s.c).iter().all(|r| r.host_id == s.host));
}

#[test]
fn share_discovery_ansi_and_guard() {
    let s = setup("10.0.0.1");
    let colored = NXC_SHARES.replace("SMB ", "\x1b[1;34mSMB\x1b[0m");
    s.run("nxc smb 10.0.0.1 --shares", &colored);
    assert!(!shares(&s.c).is_empty());

    // No execution host: no share or file discovery.
    let c = db();
    let project = seed_project(&c, "P");
    let item = seed_item(&c, Some(project), "cmd");
    c.execute("INSERT INTO executions (item_id, command, stdout) VALUES (?1, 'x', 'y')", params![item]).unwrap();
    let ex = c.last_insert_rowid();
    let out = discovery::persist(&c, project, ex, None, "nxc smb 10.0.0.1 --shares", NXC_SHARES, None).unwrap();
    assert!(out.shares.is_empty());
    assert!(shares(&c).is_empty());
}

fn nxc_share(perm: &str) -> String {
    format!(
        "SMB  10.0.0.1 445  H1  [*] Enumerated shares\nSMB  10.0.0.1 445  H1  Share  Permissions  Remark\n\
         SMB  10.0.0.1 445  H1  -----  -----------  ------\nSMB  10.0.0.1 445  H1  data   {perm}\n"
    )
}

#[test]
fn share_upsert_access_priority() {
    let s = setup("10.0.0.1");
    let cmd = "nxc smb 10.0.0.1 --shares";
    let first = s.run(cmd, &nxc_share("READ"));
    assert_eq!(first.shares, vec![(s.host, 1)]);
    let none = s.run(cmd, &nxc_share("NO ACCESS"));
    assert!(none.shares.is_empty(), "a downgrade is not an update");
    let row = &shares(&s.c)[0];
    assert_eq!(row.permissions["access_level"], "read");
    assert!(row.readable && !row.writable);
    let up = s.run(cmd, &nxc_share("READ,WRITE"));
    assert_eq!(up.shares, vec![(s.host, 1)]);
    let rows = shares(&s.c);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].permissions, json!({"access_level": "read_write", "share_type": "smb"}));
    assert!(rows[0].readable && rows[0].writable);
}

fn smbclient_shares(comment: &str) -> String {
    format!("\tSharename       Type      Comment\n\t---------       ----      -------\n\tdata            Disk      {comment}\n")
}

#[test]
fn share_comment_overwritten_only_when_non_empty() {
    let s = setup("10.0.0.1");
    let cmd = "smbclient -L //10.0.0.1";
    s.run(cmd, &smbclient_shares("first"));
    assert_eq!(shares(&s.c)[0].extra["comment"], "first");
    s.run(cmd, &smbclient_shares("second"));
    assert_eq!(shares(&s.c)[0].extra["comment"], "second");
    s.run(cmd, &smbclient_shares(""));
    assert_eq!(shares(&s.c)[0].extra["comment"], "second");
    assert_eq!(shares(&s.c)[0].extra["allowed_hosts"], "");
}

#[test]
fn new_share_row_shape_and_interesting_flag() {
    let s = setup("10.0.0.1");
    s.run("smbclient -L //10.0.0.1", &smbclient_shares("old").replace("data ", "backup_keys"));
    let rows = shares(&s.c);
    assert_eq!(rows[0].name, "backup_keys");
    assert!(rows[0].interesting);
    assert_eq!(rows[0].permissions, json!({"access_level": "unknown", "share_type": "smb"}));
    let (path, name, size, ex): (String, String, Option<i64>, Option<i64>) = s
        .c
        .query_row("SELECT path, name, size, execution_id FROM discovered_files WHERE file_type = 'share'", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!((path.as_str(), name.as_str(), size), ("/", "backup_keys", None));
    assert!(ex.is_some());
}

#[test]
fn smbmap_recursive_files_dedupe() {
    let s = setup("10.0.0.1");
    let out = s.run("smbmap -H 10.0.0.1 -r data", SMBMAP_R);
    let f = files(&s.c);
    assert_eq!(f.len(), 2, "{f:?}");
    assert!(f.contains(&("data".into(), "/".into(), "passwords.txt".into(), "file".into(), Some(123))));
    assert!(f.contains(&("data".into(), "/sub".into(), "notes.txt".into(), "file".into(), Some(45))));
    // One new share plus two new files, all on the execution host.
    assert_eq!(out.shares, vec![(s.host, 3)]);
    let perm = file_col(&s.c, "passwords.txt", "permissions");
    assert_eq!(serde_json::from_str::<Value>(&perm).unwrap(), json!({"raw": "fr--r--r--"}));
    let extra = file_col(&s.c, "passwords.txt", "extra_data");
    assert_eq!(serde_json::from_str::<Value>(&extra).unwrap(), json!({"date": "Mon Jan 20 10:00:00 2025", "hidden": false}));

    // Re-run with a new size: no new rows, only size and execution change.
    let out = s.run("smbmap -H 10.0.0.1 -r data", &SMBMAP_R.replace("123", "999"));
    let f = files(&s.c);
    assert_eq!(f.len(), 2);
    assert!(f.iter().any(|r| r.2 == "passwords.txt" && r.4 == Some(999)));
    assert!(out.shares.is_empty(), "a size change alone is not a new file: {out:?}");
    let last_ex: i64 = s.c.query_row("SELECT MAX(id) FROM executions", [], |r| r.get(0)).unwrap();
    assert_eq!(file_col(&s.c, "passwords.txt", "execution_id"), last_ex.to_string());
}

// ------------------------------------------------------------------ file listings

#[test]
fn file_listing_rerun_no_duplicate() {
    let s = setup("10.0.0.1");
    let first = s.run(LS_CMD, SMBCLIENT_LS);
    s.run(LS_CMD, SMBCLIENT_LS);
    let mut names: Vec<String> = files(&s.c).into_iter().map(|f| f.2).collect();
    names.sort();
    assert_eq!(names, vec!["notes.txt", "passwords.txt"]);
    assert_eq!(first.shares, vec![(s.host, 2)]);
    assert_eq!(file_col(&s.c, "passwords.txt", "is_interesting"), "1");
    assert_eq!(file_col(&s.c, "passwords.txt", "interest_reason"), "password_file");
    let perm = file_col(&s.c, "notes.txt", "permissions");
    assert_eq!(serde_json::from_str::<Value>(&perm).unwrap(), json!({"raw": "A", "owner": "", "group": ""}));
}

#[test]
fn share_name_from_command_then_unknown() {
    let s = setup("10.0.0.1");
    s.run(LS_CMD, SMBCLIENT_LS);
    let f = files(&s.c);
    assert_eq!(f.len(), 2);
    assert!(f.iter().all(|f| f.0 == "data" && f.1 == "/"));

    let s = setup("10.0.0.1");
    s.run("smbclient -c ls", SMBCLIENT_LS);
    assert!(files(&s.c).iter().all(|f| f.0 == "UNKNOWN"));
}

#[test]
fn share_name_from_parsed_value_list_takes_first() {
    let s = setup("10.0.0.1");
    s.c.execute(
        "UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2",
        params![r#"{"share_name": "(share-[a-z]+)"}"#, s.item],
    )
    .unwrap();
    s.run(&format!("{LS_CMD} # share-first share-second"), SMBCLIENT_LS);
    let f = files(&s.c);
    assert_eq!(f.len(), 2);
    assert!(f.iter().all(|f| f.0 == "data"), "the parsed value comes from stdout, not the command: {f:?}");

    // Matches in stdout: the first element wins.
    let s = setup("10.0.0.1");
    s.c.execute(
        "UPDATE checklist_items SET output_regex = ?1 WHERE id = ?2",
        params![r#"{"share_name": "(share-[a-z]+)"}"#, s.item],
    )
    .unwrap();
    s.run(LS_CMD, &format!("share-first share-second\n{SMBCLIENT_LS}"));
    assert!(files(&s.c).iter().all(|f| f.0 == "share-first"));
}

#[test]
fn share_name_given_by_the_engine_wins() {
    let s = setup("10.0.0.1");
    let ex = s.execution(LS_CMD, SMBCLIENT_LS);
    discovery::persist(&s.c, s.project, ex, Some(s.host), LS_CMD, SMBCLIENT_LS, Some("from-cmd")).unwrap();
    let f = files(&s.c);
    assert_eq!(f.len(), 2);
    assert!(f.iter().all(|f| f.0 == "from-cmd"), "{f:?}");
}

#[test]
fn f17_tool_routing_by_executable_name() {
    let s = setup("10.0.0.1");
    // "ls" and "dir" appear inside other words, but the executable is `echo`.
    let out = s.run("echo falls-and-dirty", SMBCLIENT_LS);
    assert!(files(&s.c).is_empty());
    assert!(out.shares.is_empty());
}
