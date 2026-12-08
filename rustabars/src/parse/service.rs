//! Service parser (nmap, rustscan, masscan, netexec): port of
//! `core/service_parser.py`, plus the pure service helpers of
//! `core/orchestrator.py` (duplicate merge, name preference, generic IPv4
//! scan) that run on its result.
//!
//! The result types mirror the Python dataclasses; their `Serialize` output
//! is the golden format (`{"hosts": {ip: {...}}, "services": {ip: [...]}}`).
//!
//! Known limits (all irrelevant for real tool output): port numbers are read
//! as ASCII `i64`, so a Unicode-digit or overflowing port skips that match
//! instead of becoming a Python bigint; `\w` follows Rust's Unicode word
//! class, which differs from Python's `str.isalnum` for a few numeric symbols.

use crate::model::Service;
use crate::pycompat::{shlex_split, split_ws, splitlines, strip_ansi};
use regex::Regex;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

// Python `\s` also matches \x1c-\x1f, Rust `\s` does not: the patterns below
// spell the class out as `[\s\x1c-\x1f]` (and its negation for `\S`).
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

// ------------------------------------------------------------------ result types

/// Insertion-ordered string-keyed map, like a Python `dict`: replacing a key
/// keeps its position.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderedMap<V> {
    entries: Vec<(String, V)>,
    index: HashMap<String, usize>,
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self { entries: Vec::new(), index: HashMap::new() }
    }
}

impl<V> OrderedMap<V> {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.index.get(key).map(|&i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        let i = *self.index.get(key)?;
        Some(&mut self.entries[i].1)
    }

    /// Replaces the value of an existing key in place, else appends.
    pub fn insert(&mut self, key: String, value: V) {
        match self.index.get(&key) {
            Some(&i) => self.entries[i].1 = value,
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, value));
            }
        }
    }

    /// `dict.setdefault(key, make())`, returning the stored value.
    pub fn get_or_insert_with(&mut self, key: &str, make: impl FnOnce() -> V) -> &mut V {
        let i = match self.index.get(key) {
            Some(&i) => i,
            None => {
                self.index.insert(key.to_string(), self.entries.len());
                self.entries.push((key.to_string(), make()));
                self.entries.len() - 1
            }
        };
        &mut self.entries[i].1
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }
}

impl<V: Serialize> Serialize for OrderedMap<V> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.iter())
    }
}

/// Python `ServiceInfo`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceFind {
    pub port: i64,
    pub protocol: String,
    pub state: String,
    pub name: Option<String>,
    pub product: Option<String>,
    pub version: Option<String>,
    pub extra_info: Option<String>,
    /// NSE script name -> output text.
    pub script_output: OrderedMap<String>,
}

impl ServiceFind {
    fn new(port: i64, protocol: &str, state: &str, name: &str) -> Self {
        Self {
            port,
            protocol: protocol.into(),
            state: state.into(),
            name: Some(name.into()),
            product: None,
            version: None,
            extra_info: None,
            script_output: OrderedMap::default(),
        }
    }
}

/// Python `HostInfo`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostFind {
    pub ip: String,
    pub hostname: Option<String>,
    pub os_info: Option<String>,
    pub domain: Option<String>,
    /// Only ever holds `smb_signing: bool`.
    pub extra_data: Map<String, Value>,
}

impl HostFind {
    fn new(ip: &str) -> Self {
        Self { ip: ip.into(), hostname: None, os_info: None, domain: None, extra_data: Map::new() }
    }
}

/// Python `ParseResult`. Both maps keep insertion order, service lists keep
/// raw order including duplicates (merged later by [`merge_duplicate_services`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServiceParse {
    pub hosts: OrderedMap<HostFind>,
    pub services: OrderedMap<Vec<ServiceFind>>,
}

impl ServiceParse {
    fn host_mut(&mut self, ip: &str) -> &mut HostFind {
        self.hosts.get_or_insert_with(ip, || HostFind::new(ip))
    }

    fn add_service(&mut self, ip: &str, svc: ServiceFind) {
        self.services.get_or_insert_with(ip, Vec::new).push(svc);
    }
}

// ------------------------------------------------------------------ text helpers

/// Python `str.strip()`: Unicode whitespace plus `\x1c-\x1f`.
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn port_num(s: &str) -> Option<i64> {
    s.parse().ok()
}

// ------------------------------------------------------------------ dispatch

pub(crate) const NETEXEC_NAMES: [&str; 4] = ["netexec", "nxc", "crackmapexec", "cme"];

/// Detect the tool from the command line's executables and parse its output.
/// `default_ip` is the target host, used when the output has no IP of its own
/// (the nmap hostname-only report form).
pub fn parse(command: &str, output: &str, default_ip: Option<&str>) -> ServiceParse {
    let exes = command_executables(command);
    let default_ip = default_ip.filter(|ip| !ip.is_empty());
    let mut result = ServiceParse::default();
    if exes.contains("nmap") {
        parse_nmap(output, &mut result, default_ip);
    } else if exes.contains("rustscan") {
        parse_rustscan(output, &mut result, default_ip);
    } else if exes.contains("masscan") {
        parse_masscan(output, &mut result);
    } else if NETEXEC_NAMES.iter().any(|n| exes.contains(*n)) {
        parse_netexec(output, &mut result);
    } else if !output.is_empty() && looks_like_nmap_output(output) {
        // Wrapper or script: sniff nmap from stdout.
        parse_nmap(output, &mut result, default_ip);
    }
    result
}

static NMAP_PORT_ROW: LazyLock<Regex> =
    LazyLock::new(|| re(r"\d+/tcp[\s\x1c-\x1f]+\w+[\s\x1c-\x1f]+[^\s\x1c-\x1f]+"));

fn looks_like_nmap_output(output: &str) -> bool {
    if output.chars().count() < 50 {
        return false;
    }
    output.contains("Nmap scan report for") && (output.contains("PORT") || NMAP_PORT_ROW.is_match(output))
}

// ------------------------------------------------------------------ nmap

// Alternative 3 had `(?!\S)` in Python: the greedy run must be followed by
// whitespace or the end, which is the only way a shorter run could ever pass.
static NMAP_HOST: LazyLock<Regex> = LazyLock::new(|| {
    re(r"Nmap scan report for (?:([\w.-]+) \(([0-9a-fA-F:.]+)\)|([0-9a-fA-F:.]+)(?:[\s\x1c-\x1f]|$)|([\w.-]+))")
});
static NMAP_PORT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(\d+)/(tcp|udp)[\s\x1c-\x1f]+([\w|]+)(?:[\s\x1c-\x1f]+([^\s\x1c-\x1f]+))?[\s\x1c-\x1f]*(.*)$")
});
static NMAP_OS: LazyLock<Regex> = LazyLock::new(|| re(r"OS details:[\s\x1c-\x1f]*(.+)"));
static NMAP_SERVICE_INFO: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)Service Info:.*?OS:[\s\x1c-\x1f]*([^;]+)"));

/// NSE script text being collected for the last service of `ip`.
#[derive(Default)]
struct ScriptBuf {
    ip: Option<String>,
    name: String,
    lines: Vec<String>,
}

impl ScriptBuf {
    fn flush(&mut self, result: &mut ServiceParse) {
        if !self.name.is_empty() && !self.lines.is_empty() {
            let text = py_strip(&self.lines.join("\n")).to_string();
            let last = self.ip.as_deref().and_then(|ip| result.services.get_mut(ip)).and_then(|l| l.last_mut());
            if let (false, Some(svc)) = (text.is_empty(), last) {
                svc.script_output.insert(std::mem::take(&mut self.name), text);
            }
        }
        self.name.clear();
        self.lines.clear();
    }
}

fn parse_nmap(output: &str, result: &mut ServiceParse, default_ip: Option<&str>) {
    let mut current_ip: Option<String> = default_ip.map(String::from);
    if let Some(ip) = default_ip {
        result.host_mut(ip);
    }
    let mut script = ScriptBuf::default();

    for raw in splitlines(output) {
        let stripped = strip_ansi(raw);
        let line = py_strip(&stripped);

        if let Some(m) = NMAP_HOST.captures(line) {
            script.flush(result);
            script.ip = None;
            let hostname;
            if let Some(h) = m.get(1) {
                hostname = Some(h.as_str());
                current_ip = m.get(2).map(|g| g.as_str().to_string());
            } else if let Some(ip) = m.get(3) {
                hostname = None;
                current_ip = Some(ip.as_str().to_string());
            } else {
                // Hostname only: attribute to the target we were given, if any.
                hostname = m.get(4).map(|g| g.as_str());
                current_ip = default_ip.map(String::from);
            }
            if let Some(ip) = &current_ip {
                let host = result.host_mut(ip);
                if let Some(h) = hostname {
                    host.hostname = Some(h.to_string());
                }
            }
            continue;
        }

        let Some(ip) = current_ip.clone() else { continue };

        if let Some(m) = NMAP_PORT.captures(line) {
            let Some(port) = port_num(&m[1]) else { continue };
            script.flush(result);
            let name = m.get(4).map_or("", |g| g.as_str());
            let version = py_strip(&m[5]);
            let mut svc = ServiceFind::new(port, &m[2], &m[3], if name.is_empty() { "unknown" } else { name });
            svc.version = (!version.is_empty()).then(|| version.to_string());
            result.add_service(&ip, svc);
            script.ip = Some(ip);
            continue;
        }

        // NSE output: `| name: text`, `|   continuation`, `|_ last line`.
        if line.starts_with('|') && script.ip.is_some() {
            let rest = py_strip(&line[1..]);
            if let Some(last) = rest.strip_prefix('_') {
                if !script.name.is_empty() {
                    script.lines.push(py_strip(last).to_string());
                }
                script.flush(result);
            } else if let Some(idx) = rest.find(':') {
                script.flush(result);
                script.name = py_strip(&rest[..idx]).to_string();
                let value = py_strip(&rest[idx + 1..]);
                script.lines = if value.is_empty() { vec![] } else { vec![value.to_string()] };
            } else if !script.name.is_empty() {
                script.lines.push(rest.to_string());
            }
            continue;
        }

        if let Some(m) = NMAP_OS.captures(line) {
            result.host_mut(&ip).os_info = Some(m[1].to_string());
        }
        if let Some(m) = NMAP_SERVICE_INFO.captures(line) {
            let host = result.host_mut(&ip);
            if host.os_info.as_deref().is_none_or(str::is_empty) {
                host.os_info = Some(m[1].to_string());
            }
        }
    }
    script.flush(result);
}

// ------------------------------------------------------------------ rustscan / masscan

const IPV4: &str = r"\d{1,3}(?:\.\d{1,3}){3}";

static RUSTSCAN_GREPPABLE: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"({IPV4})[\s\x1c-\x1f]*->[\s\x1c-\x1f]*\[([\d,]+)\]")));
static RUSTSCAN_OPEN: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"(?m)^Open[\s\x1c-\x1f]+({IPV4}):(\d+)")));
static MASSCAN_LIST: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"Discovered open port (\d+)/(tcp|udp) on ({IPV4})")));
static MASSCAN_GREPPABLE: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"Host:[\s\x1c-\x1f]*({IPV4}).*?Ports:[\s\x1c-\x1f]*(\d+)/open/(tcp|udp)")));

fn add_open(result: &mut ServiceParse, ip: &str, port: i64, proto: &str) {
    result.host_mut(ip);
    result.add_service(ip, ServiceFind::new(port, proto, "open", "unknown"));
}

fn parse_rustscan(output: &str, result: &mut ServiceParse, default_ip: Option<&str>) {
    let clean = strip_ansi(output);
    for m in RUSTSCAN_GREPPABLE.captures_iter(&clean) {
        for p in m[2].split(',') {
            if py_strip(p).is_empty() {
                continue;
            }
            if let Some(port) = port_num(p) {
                add_open(result, &m[1], port, "tcp");
            }
        }
    }
    for m in RUSTSCAN_OPEN.captures_iter(&clean) {
        if let Some(port) = port_num(&m[2]) {
            add_open(result, &m[1], port, "tcp");
        }
    }
    // `rustscan -- <nmap args>` appends a real nmap report: delegate on the original text.
    if looks_like_nmap_output(&clean) {
        parse_nmap(output, result, default_ip);
    }
}

fn parse_masscan(output: &str, result: &mut ServiceParse) {
    let clean = strip_ansi(output);
    for m in MASSCAN_LIST.captures_iter(&clean) {
        if let Some(port) = port_num(&m[1]) {
            add_open(result, &m[3], port, &m[2]);
        }
    }
    for m in MASSCAN_GREPPABLE.captures_iter(&clean) {
        if let Some(port) = port_num(&m[2]) {
            add_open(result, &m[1], port, &m[3]);
        }
    }
}

// ------------------------------------------------------------------ netexec

static NETEXEC_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^(\w+)[\s\x1c-\x1f]+({IPV4})[\s\x1c-\x1f]+(\d+)[\s\x1c-\x1f]+([^\s\x1c-\x1f]+)[\s\x1c-\x1f]+\[\*\][\s\x1c-\x1f]+(.+)"
    ))
});
static NETEXEC_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\(name:([^)]+)\)"));
static NETEXEC_DOMAIN: LazyLock<Regex> = LazyLock::new(|| re(r"\(domain:([^)]+)\)"));
static NETEXEC_SIGNING: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\(signing:(True|False)\)"));

/// Only `[*]` banner lines count; host info is written only when the line
/// carries `(name:...)`.
fn parse_netexec(output: &str, result: &mut ServiceParse) {
    for raw in splitlines(output) {
        let stripped = strip_ansi(raw);
        let line = py_strip(&stripped);
        let Some(m) = NETEXEC_LINE.captures(line) else { continue };
        let Some(port) = port_num(&m[3]) else { continue };
        let (proto, ip, rest) = (&m[1], &m[2], &m[5]);

        let name = NETEXEC_NAME.captures(rest).map(|c| c[1].to_string());
        let domain = NETEXEC_DOMAIN.captures(rest).map(|c| c[1].to_string());
        let os_clean = py_strip(rest.split('(').next().unwrap_or(""));
        let os_info = if os_clean.is_empty() { rest } else { os_clean };

        let host = result.host_mut(ip);
        if let Some(name) = name {
            host.hostname = Some(name);
            if let Some(d) = domain {
                host.domain = Some(d);
            }
            host.os_info = Some(os_info.to_string());
        }
        if let Some(s) = NETEXEC_SIGNING.captures(rest) {
            host.extra_data.insert("smb_signing".into(), Value::Bool(s[1].eq_ignore_ascii_case("true")));
        }
        // No product/version: OS lives on the host, and a hard-coded product
        // would clobber an accurate nmap value in the merge step.
        result.add_service(ip, ServiceFind::new(port, "tcp", "open", &proto.to_lowercase()));
    }
}

// ------------------------------------------------------------------ command executables

const WRAPPERS: [&str; 12] = [
    "sudo", "env", "proxychains", "proxychains4", "proxychains-ng", "nohup", "time", "timeout", "stdbuf", "nice",
    "command", "exec",
];
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

static ENV_ASSIGN: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z_]\w*="));
static DURATION: LazyLock<Regex> = LazyLock::new(|| re(r"\A\d+[smhd]?\z"));

fn basename(path: &str) -> &str {
    &path[path.rfind('/').map_or(0, |i| i + 1)..]
}

/// Lower-case basenames of the programs a shell command line runs: a
/// quote-aware split on `&& || ; |` that skips `VAR=val`, flags, durations and
/// wrapper words (sudo, proxychains, ...), and looks inside `sh -c '...'`.
/// `nxc smb nmap_hosts.txt` yields `{"nxc"}`, not a substring hit on "nmap".
pub fn command_executables(command: &str) -> BTreeSet<String> {
    let tokens =
        shlex_split(command).unwrap_or_else(|_| split_ws(command).into_iter().map(String::from).collect());
    let mut exes = BTreeSet::new();
    let mut segment: Vec<&str> = Vec::new();
    for tok in tokens.iter().map(String::as_str).chain(std::iter::once(";")) {
        if tok.is_empty() || !tok.chars().all(|c| "();<>|&".contains(c)) {
            segment.push(tok);
            continue;
        }
        let skip = |t: &str| {
            ENV_ASSIGN.is_match(t)
                || t.starts_with('-')
                || DURATION.is_match(t)
                || WRAPPERS.contains(&basename(t).to_lowercase().as_str())
        };
        if let Some(i) = segment.iter().position(|t| !skip(t)) {
            let exe = basename(segment[i]).to_lowercase();
            let dash_c = segment[i + 1..].iter().position(|t| *t == "-c").map(|p| i + 1 + p);
            match dash_c {
                Some(c) if SHELLS.contains(&exe.as_str()) => {
                    if let Some(inner) = segment.get(c + 1) {
                        exes.extend(command_executables(inner));
                    }
                }
                _ => {
                    exes.insert(exe);
                }
            }
        }
        segment.clear();
    }
    exes
}

// ------------------------------------------------------------------ merge helpers

const GENERIC_SERVICE_NAMES: [&str; 8] = [
    "unknown",
    "tcpwrapped",
    "tcpwrapped|ssl",
    "ssl|tcpwrapped",
    "tcpwrapped|http",
    "http|tcpwrapped",
    "tcpwrapped|https",
    "https|tcpwrapped",
];

fn is_generic_service_name(name: Option<&str>) -> bool {
    match name.map(py_strip) {
        None | Some("") => true,
        Some(n) => GENERIC_SERVICE_NAMES.contains(&n.to_lowercase().as_str()),
    }
}

/// Whether `new` should overwrite `existing`: a specific name replaces a
/// generic or different one, a generic name never replaces anything.
pub fn should_update_service_name(existing: Option<&str>, new: Option<&str>) -> bool {
    let Some(new) = new.map(py_strip).filter(|n| !n.is_empty()) else { return false };
    let new_lower = new.to_lowercase();
    if GENERIC_SERVICE_NAMES.contains(&new_lower.as_str()) {
        return false;
    }
    match existing.map(py_strip) {
        None | Some("") => true,
        Some(e) => {
            let e = e.to_lowercase();
            GENERIC_SERVICE_NAMES.contains(&e.as_str()) || new_lower != e
        }
    }
}

fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// Collapse services with the same (port, protocol) into one, keeping the best
/// name, last non-empty product/version, last non-open state and merged
/// script output. Order is first appearance.
pub fn merge_duplicate_services(services: &[ServiceFind]) -> Vec<ServiceFind> {
    let mut groups: Vec<((i64, &str), Vec<&ServiceFind>)> = Vec::new();
    for svc in services {
        let key = (svc.port, svc.protocol.as_str());
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.push(svc),
            None => groups.push((key, vec![svc])),
        }
    }
    groups
        .into_iter()
        .map(|(_, group)| {
            if group.len() == 1 {
                return group[0].clone();
            }
            let first = group[0];
            let mut scripts = OrderedMap::default();
            let (mut name, mut product, mut version): (Option<&String>, Option<&String>, Option<&String>) =
                (None, None, None);
            let mut state = "open";
            for s in &group {
                for (k, v) in s.script_output.iter() {
                    scripts.insert(k.to_string(), v.clone());
                }
                if !s.state.is_empty() && s.state != "open" {
                    state = &s.state;
                }
                if truthy(&s.name) && !is_generic_service_name(s.name.as_deref()) {
                    name = s.name.as_ref();
                }
                if name.is_none() && truthy(&s.name) {
                    name = s.name.as_ref();
                }
                if truthy(&s.product) {
                    product = s.product.as_ref();
                }
                if truthy(&s.version) {
                    version = s.version.as_ref();
                }
            }
            ServiceFind {
                port: first.port,
                protocol: first.protocol.clone(),
                state: state.to_string(),
                name: name.cloned().or_else(|| first.name.clone()),
                product: product.cloned().or_else(|| first.product.clone()),
                version: version.cloned().or_else(|| first.version.clone()),
                extra_info: first.extra_info.clone(),
                script_output: scripts,
            }
        })
        .collect()
}

/// Apply a freshly parsed service to the stored row of the same (port,
/// protocol). Returns whether anything changed. Name follows
/// [`should_update_service_name`]; product/version only change to a non-empty
/// different value; NSE output is merged into `extra_data["nse_scripts"]`.
pub fn merge_service(existing: &mut Service, new: &ServiceFind) -> bool {
    let mut updated = false;
    if new.state != existing.state {
        existing.state = new.state.clone();
        updated = true;
    }
    if should_update_service_name(existing.name.as_deref(), new.name.as_deref()) {
        existing.name = new.name.clone();
        updated = true;
    }
    if truthy(&new.product) && new.product != existing.product {
        existing.product = new.product.clone();
        updated = true;
    }
    if truthy(&new.version) && new.version != existing.version {
        existing.version = new.version.clone();
        updated = true;
    }
    if !new.script_output.is_empty() {
        let mut extra = match &existing.extra_data {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        let mut scripts = match extra.get("nse_scripts") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        for (k, v) in new.script_output.iter() {
            scripts.insert(k.to_string(), Value::String(v.clone()));
        }
        extra.insert("nse_scripts".into(), Value::Object(scripts));
        existing.extra_data = Value::Object(extra);
        updated = true;
    }
    updated
}

// ------------------------------------------------------------------ generic IPv4 scan

static DOTTED_RUN: LazyLock<Regex> = LazyLock::new(|| re(r"[\d.]+"));
static DOTTED_QUAD: LazyLock<Regex> = LazyLock::new(|| re(r"\A(?:\d{1,3}\.){3}\d{1,3}\z"));

/// Strict dotted-quad parse like Python `ipaddress.IPv4Address`: ASCII digits,
/// at most three per octet, no leading zeros, each at most 255.
fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for slot in &mut out {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// IPv4 addresses mentioned in command output (the orchestrator's "generic
/// IPv4 discovery"), sorted and deduplicated. Candidates are maximal runs of
/// digits and dots that are exactly a dotted quad, so `1.2.3.4.5` and
/// `v1.2.3.4x` style fragments do not count; loopback, unspecified, multicast
/// and reserved (240/4) addresses are dropped.
pub fn scan_ipv4(stdout: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    for run in DOTTED_RUN.find_iter(stdout) {
        let cand = run.as_str();
        if !DOTTED_QUAD.is_match(cand) {
            continue;
        }
        let Some(octets) = parse_ipv4(cand) else { continue };
        // Python: is_unspecified (0.0.0.0), is_loopback (127/8), is_multicast (224/4), is_reserved (240/4).
        let skip = octets == [0, 0, 0, 0] || octets[0] == 127 || octets[0] >= 224;
        if !skip {
            found.insert(cand.to_string());
        }
    }
    found.into_iter().collect()
}
