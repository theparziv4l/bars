//! Share parser (smbmap, netexec, smbclient, showmount, enum4linux, ls/ftp). Owned by Task 13.
//!
//! Port of `core/share_parser.py` plus the pure routing half of
//! `Orchestrator._process_discovered_files` ([`parse`], with F17: tools are
//! matched by executable name, not by substring of the command line) and
//! `DiscoveredFile.is_interesting_file`. The result structs serialize to the
//! same keys the Python dataclasses have, so golden tests compare as JSON.
//!
//! Regex notes (Python `re` on `str` vs the `regex` crate): Python `\s` also
//! matches `\x1c-\x1f`, `\S` excludes them and `\w` is alphanumeric plus `_`, so
//! those escapes are rewritten by [`rx`]. `\d` is written as `[0-9]`: Python also
//! accepts other Unicode decimal digits, which no tool prints.

use crate::pycompat::{shlex_split, split_ws, strip_ansi};
use regex::{Regex, RegexBuilder};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

// ------------------------------------------------------------------ types

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShareType {
    Smb,
    Nfs,
    Ftp,
    Unknown,
}

impl ShareType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smb => "smb",
            Self::Nfs => "nfs",
            Self::Ftp => "ftp",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccessLevel {
    NoAccess,
    Read,
    ReadWrite,
    Unknown,
}

impl AccessLevel {
    /// The stored value (`AccessLevel.value` in Python).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoAccess => "no_access",
            Self::Read => "read",
            Self::ReadWrite => "read_write",
            Self::Unknown => "unknown",
        }
    }
}

/// `Orchestrator._ACCESS_PRIORITY.get(access, 0)`: no_access 0 < unknown 1 <
/// read 2 < read_write 3; anything unrecognised ranks 0.
pub fn access_priority(access: &str) -> u8 {
    match access {
        "no_access" => 0,
        "unknown" => 1,
        "read" => 2,
        "read_write" => 3,
        _ => 0,
    }
}

/// "Most permissive wins": a stored access level is only replaced by a strictly
/// higher-priority one, never downgraded.
pub fn escalates(existing: &str, new: &str) -> bool {
    access_priority(new) > access_priority(existing)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ShareInfo {
    pub share_name: String,
    pub share_type: ShareType,
    pub access_level: AccessLevel,
    pub comment: String,
    pub host_ip: String,
    /// NFS exports only.
    pub allowed_hosts: String,
    pub extra_data: Map<String, Value>,
}

impl ShareInfo {
    fn new(name: &str, share_type: ShareType, access_level: AccessLevel) -> Self {
        Self {
            share_name: name.to_string(),
            share_type,
            access_level,
            comment: String::new(),
            host_ip: String::new(),
            allowed_hosts: String::new(),
            extra_data: Map::new(),
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub name: String,
    /// `file`, `directory` or `link`.
    pub file_type: String,
    pub size: Option<u64>,
    pub permissions: String,
    pub owner: String,
    pub group: String,
    pub date: String,
    pub is_hidden: bool,
    pub is_readable: bool,
    pub is_writable: bool,
    pub extra_data: Map<String, Value>,
}

impl FileEntry {
    fn new(name: String, file_type: &str) -> Self {
        Self {
            name,
            file_type: file_type.to_string(),
            size: None,
            permissions: String::new(),
            owner: String::new(),
            group: String::new(),
            date: String::new(),
            is_hidden: false,
            is_readable: true,
            is_writable: false,
            extra_data: Map::new(),
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RawPermissions {
    pub raw: String,
    pub owner: String,
    pub group: String,
}

/// `to_discovered_file_data` result: the dict used to build a `DiscoveredFile`.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DiscoveredFileData {
    pub share_name: String,
    pub path: String,
    pub name: String,
    pub file_type: String,
    pub size: Option<u64>,
    pub permissions: RawPermissions,
    pub is_readable: bool,
    pub is_writable: bool,
    pub is_interesting: bool,
    pub interest_reason: Option<&'static str>,
    pub extra_data: Map<String, Value>,
}

/// Files per share, in order of first appearance (a Python dict).
pub type FilesByShare = Vec<(String, Vec<FileEntry>)>;

fn serialize_files_by_share<S: Serializer>(v: &FilesByShare, s: S) -> Result<S::Ok, S::Error> {
    s.collect_map(v.iter().map(|(k, files)| (k, files)))
}

/// What the discovery step needs from one execution's output.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ShareParse {
    /// `detect_tool` result for the ANSI-stripped output.
    pub tool: String,
    /// Share listing tools; `host_ip` is the share's own IP or empty (the caller
    /// falls back to the execution host).
    pub shares: Vec<ShareInfo>,
    /// smbmap recursive listing (`-r`, `--depth`).
    #[serde(serialize_with = "serialize_files_by_share")]
    pub files_by_share: FilesByShare,
    /// Generic listing (smbclient without `-L`, ls, ftp, dir).
    pub files: Vec<FileEntry>,
}

// ------------------------------------------------------------------ helpers

/// Compile a Python-flavoured pattern, see the module notes.
fn rx(pat: &str, ignore_case: bool, multi_line: bool) -> Regex {
    let pat = pat
        .replace(r"\s", r"[\s\x1c-\x1f]")
        .replace(r"\w", r"[\p{L}\p{N}_]")
        .replace(r"\S", r"[^\s\x1c-\x1f]");
    RegexBuilder::new(&pat)
        .case_insensitive(ignore_case)
        .multi_line(multi_line)
        .build()
        .expect("static regex")
}

fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.strip()`.
fn strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// `int(digits)`; a value beyond u64 saturates (no real tool prints one).
fn int(digits: &str) -> u64 {
    digits.parse().unwrap_or(u64::MAX)
}

fn group<'a>(c: &regex::Captures<'a>, i: usize) -> &'a str {
    c.get(i).map_or("", |m| m.as_str())
}

// ------------------------------------------------------------------ detection

static TOOL_SIGNATURES: LazyLock<Vec<(&'static str, Vec<Regex>)>> = LazyLock::new(|| {
    let table: [(&str, &[&str]); 6] = [
        ("smbmap", &[r"\[\+\]\s+IP:\s+[0-9.]+:[0-9]+", r"Disk\s+Permissions\s+Comment"]),
        ("netexec", &[r"(SMB|NXC)\s+[0-9.]+\s+[0-9]+\s+\w+", r"CRACKMAPEXEC", r"nxc smb"]),
        ("enum4linux", &[r"enum4linux", r"Sharename\s+Type\s+Comment", r"\[\+\]\s+Enumerating"]),
        ("smbclient", &[r"^\s+\S+\s+[DAHRSN]+\s+[0-9]+\s+\w+\s+\w+\s+[0-9]+", r"smb:\s*\\\\"]),
        ("showmount", &[r"Export list for", r"^/\S+\s+"]),
        ("ftp", &[r"^[d-][rwx-]{9}", r"^total\s+[0-9]+"]),
    ];
    table.iter().map(|(tool, pats)| (*tool, pats.iter().map(|p| rx(p, true, true)).collect())).collect()
});

/// Which tool produced `output`: the first tool in signature order with any
/// matching pattern, else `"unknown"`. Order is behavior.
pub fn detect_tool(output: &str) -> &'static str {
    TOOL_SIGNATURES
        .iter()
        .find(|(_, pats)| pats.iter().any(|p| p.is_match(output)))
        .map_or("unknown", |(tool, _)| tool)
}

// ------------------------------------------------------------------ shares

/// Parse share-discovery output. `tool` is auto-detected when `None` or empty;
/// shares without a host IP get `host_ip`.
pub fn parse_shares(output: &str, tool: Option<&str>, host_ip: &str) -> Vec<ShareInfo> {
    let output = strip_ansi(output);
    let tool = match tool {
        Some(t) if !t.is_empty() => t,
        _ => detect_tool(&output),
    };
    let mut shares = match tool {
        "smbmap" => parse_smbmap(&output),
        "netexec" => parse_netexec(&output),
        "enum4linux" | "smbclient" => parse_smbclient_shares(&output),
        "showmount" => parse_showmount(&output),
        _ => Vec::new(), // ftp has no share concept; unknown tools parse nothing
    };
    for share in &mut shares {
        if share.host_ip.is_empty() {
            share.host_ip = host_ip.to_string();
        }
    }
    shares
}

static SMBMAP_IP: LazyLock<Regex> = LazyLock::new(|| rx(r"\[\+\]\s+IP:\s+([0-9.]+):[0-9]+\s+Name:\s*(\S*)", false, false));
static SMBMAP_HEADER: LazyLock<Regex> = LazyLock::new(|| rx(r"Disk\s+Permissions\s+Comment", true, false));
static SMBMAP_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| rx(r"^\s*-+\s+-+", false, false));
static SMBMAP_LEAVE: LazyLock<Regex> = LazyLock::new(|| rx(r"^\s*\./", false, false));
static SMBMAP_FILE_LIKE: LazyLock<Regex> = LazyLock::new(|| rx(r"^\s+[fdr][rwx-]{2,}", false, false));
static SMBMAP_SHARE: LazyLock<Regex> = LazyLock::new(|| {
    rx(r"^\s+(.+?)(?:\s{2,}(NO ACCESS|READ ONLY|READ,?\s*WRITE|WRITE ONLY|READ|WRITE))?(?:\s{2,}(.*))?\s*$", true, false)
});

/// smbmap: `[+] IP:` sets the current host, the `Disk Permissions Comment`
/// header starts the share table, a `./` line leaves it (scanning continues for
/// further hosts).
fn parse_smbmap(output: &str) -> Vec<ShareInfo> {
    let mut shares = Vec::new();
    let (mut current_ip, mut current_host) = (String::new(), String::new());
    let mut in_share_section = false;

    for line in output.split('\n') {
        if let Some(c) = SMBMAP_IP.captures(line) {
            current_ip = group(&c, 1).to_string();
            current_host = group(&c, 2).to_string();
            continue;
        }
        if SMBMAP_HEADER.is_match(line) {
            in_share_section = true;
            continue;
        }
        if SMBMAP_SEPARATOR.is_match(line) {
            continue;
        }
        if SMBMAP_LEAVE.is_match(line) {
            in_share_section = false;
            continue;
        }
        if !in_share_section || strip(line).is_empty() || SMBMAP_FILE_LIKE.is_match(line) {
            continue;
        }
        let Some(c) = SMBMAP_SHARE.captures(line) else { continue };
        let perms = strip(&group(&c, 2).to_uppercase()).to_string();
        let access = if perms.contains("NO ACCESS") {
            AccessLevel::NoAccess
        } else if perms.contains("WRITE") {
            AccessLevel::ReadWrite
        } else if perms.contains("READ") {
            AccessLevel::Read
        } else {
            AccessLevel::Unknown
        };
        let mut share = ShareInfo::new(group(&c, 1), ShareType::Smb, access);
        share.comment = strip(group(&c, 3)).to_string();
        share.host_ip = current_ip.clone();
        share.extra_data.insert("hostname".into(), json!(current_host));
        shares.push(share);
    }
    shares
}

static NXC_LINE: LazyLock<Regex> = LazyLock::new(|| rx(r"^SMB\s+([0-9.]+)\s+[0-9]+\s+(\S+)\s+(.*)$", false, false));
static NXC_STATUS: LazyLock<Regex> = LazyLock::new(|| rx(r"^(?:\[\*\]|\[\+\]|\[-\])", false, false));
static NXC_SHARE: LazyLock<Regex> =
    LazyLock::new(|| rx(r"^(.+?)(?:\s{2,}(READ,?\s*WRITE|READ|WRITE))?(?:\s{2,}(.*))?\s*$", true, false));

/// netexec / crackmapexec: only `SMB` protocol lines; the table starts at the
/// `Share ... Permissions` header (or `[*] Enumerated shares`) and ends at the
/// next status line. The section flag persists across hosts.
fn parse_netexec(output: &str) -> Vec<ShareInfo> {
    let mut shares = Vec::new();
    let mut in_share_section = false;

    for line in output.split('\n') {
        if strip(line).is_empty() {
            continue;
        }
        let Some(m) = NXC_LINE.captures(line) else { continue };
        let (ip, hostname) = (group(&m, 1), group(&m, 2));
        let content = strip(group(&m, 3));

        if NXC_STATUS.is_match(content) {
            in_share_section = content.contains("[*] Enumerated shares");
            continue;
        }
        if content.starts_with("Share") && content.contains("Permissions") {
            in_share_section = true;
            continue;
        }
        if content.starts_with("-----") {
            continue;
        }
        if !in_share_section || content.is_empty() {
            continue;
        }
        let Some(c) = NXC_SHARE.captures(content) else { continue };
        let name = group(&c, 1);
        if matches!(name.to_lowercase().as_str(), "share" | "-----" | "----" | "-----------") {
            continue;
        }
        let perms = strip(&group(&c, 2).to_uppercase()).to_string();
        let access = if perms.is_empty() {
            AccessLevel::NoAccess
        } else if perms.contains("WRITE") {
            AccessLevel::ReadWrite
        } else if perms.contains("READ") {
            AccessLevel::Read
        } else {
            AccessLevel::Unknown
        };
        let mut share = ShareInfo::new(name, ShareType::Smb, access);
        share.comment = strip(group(&c, 3)).to_string();
        share.host_ip = ip.to_string();
        share.extra_data.insert("hostname".into(), json!(hostname));
        shares.push(share);
    }
    shares
}

static SMBCLIENT_SHARE: LazyLock<Regex> =
    LazyLock::new(|| rx(r"^\s*(.+?)\s{2,}(Disk|IPC|Printer)(?:\s{2,}(.*))?\s*$", false, true));

/// smbclient -L and enum4linux (which wraps it): `name  Disk|IPC|Printer  comment`.
fn parse_smbclient_shares(output: &str) -> Vec<ShareInfo> {
    SMBCLIENT_SHARE
        .captures_iter(output)
        .filter_map(|c| {
            let name = group(&c, 1);
            if matches!(name.to_lowercase().as_str(), "sharename" | "---------") {
                return None;
            }
            let mut share = ShareInfo::new(name, ShareType::Smb, AccessLevel::Unknown);
            share.comment = strip(group(&c, 3)).to_string();
            share.extra_data.insert("share_class".into(), json!(group(&c, 2).to_lowercase()));
            Some(share)
        })
        .collect()
}

static SHOWMOUNT_HEADER: LazyLock<Regex> = LazyLock::new(|| rx(r"Export list for ([0-9.]+):", false, false));
static SHOWMOUNT_EXPORT: LazyLock<Regex> = LazyLock::new(|| rx(r"^(/\S+)(?:\s+(.+))?\s*$", false, true));

/// showmount -e: every line starting with `/` is an export; the optional client
/// column is `allowed_hosts`. (`\s+` may span a newline, so a bare path followed
/// by another line swallows it, exactly as in Python.)
fn parse_showmount(output: &str) -> Vec<ShareInfo> {
    let host_ip = SHOWMOUNT_HEADER.captures(output).map_or("", |c| group(&c, 1));
    SHOWMOUNT_EXPORT
        .captures_iter(output)
        .map(|c| {
            let mut share = ShareInfo::new(group(&c, 1), ShareType::Nfs, AccessLevel::Unknown);
            share.allowed_hosts = strip(group(&c, 2)).to_string();
            share.host_ip = host_ip.to_string();
            share
        })
        .collect()
}

// ------------------------------------------------------------------ files

/// Parse a file listing. smbclient has its own format; every other tool
/// (ftp, nfs, unknown, ...) is read as `ls -l` output.
pub fn parse_files(output: &str, tool: Option<&str>) -> Vec<FileEntry> {
    let output = strip_ansi(output);
    let tool = match tool {
        Some(t) if !t.is_empty() => t,
        _ => detect_tool(&output),
    };
    if tool == "smbclient" { parse_smbclient_files(&output) } else { parse_ls_files(&output) }
}

static SMBMAP_PATH: LazyLock<Regex> = LazyLock::new(|| rx(r"^\s*\./(.+?)(?://(.+))?$", false, false));
static SMBMAP_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    rx(r"^\s+([df][-rwx]{9})\s+([0-9]+)\s+(\w+\s+\w+\s+[0-9]+\s+[0-9]+:[0-9]+:[0-9]+\s+[0-9]+)\s+(.+)$", false, false)
});

/// smbmap `-r` listings: `./Share[//sub/path]` headers followed by
/// `perms size date name` rows. Shares are keyed in order of first appearance.
pub fn parse_smbmap_files(output: &str) -> FilesByShare {
    let mut files: FilesByShare = Vec::new();
    let mut current: Option<usize> = None;
    let mut current_path = String::from("/");

    for line in strip_ansi(output).split('\n') {
        if let Some(c) = SMBMAP_PATH.captures(line) {
            let share = group(&c, 1);
            current_path = c.get(2).map_or("/".to_string(), |m| format!("/{}", m.as_str()));
            current = Some(files.iter().position(|(k, _)| k == share).unwrap_or_else(|| {
                files.push((share.to_string(), Vec::new()));
                files.len() - 1
            }));
            continue;
        }
        let (Some(c), Some(idx)) = (SMBMAP_ENTRY.captures(line), current) else { continue };
        let perms = group(&c, 1);
        let name = strip(group(&c, 4));
        if name == "." || name == ".." {
            continue;
        }
        let size = int(group(&c, 2));
        let owner_bits = &perms[1..4];
        let mut entry = FileEntry::new(name.to_string(), if perms.starts_with('d') { "directory" } else { "file" });
        entry.size = (size > 0).then_some(size);
        entry.permissions = perms.to_string();
        entry.date = strip(group(&c, 3)).to_string();
        entry.is_hidden = name.starts_with('.');
        entry.is_readable = owner_bits.contains('r');
        entry.is_writable = owner_bits.contains('w');
        entry.extra_data.insert("share_path".into(), json!(current_path));
        files[idx].1.push(entry);
    }
    files
}

static SMBCLIENT_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    rx(r"^\s+(.+?)\s{2,}([DAHRSN]+)\s+([0-9]+)\s+(\w+\s+\w+\s+[0-9]+\s+[0-9]+:[0-9]+:[0-9]+\s+[0-9]+)", false, true)
});

/// smbclient directory listing: `name  ATTRS  size  date`, columns padded with
/// two or more spaces.
fn parse_smbclient_files(output: &str) -> Vec<FileEntry> {
    SMBCLIENT_ENTRY
        .captures_iter(output)
        .filter_map(|c| {
            let name = strip(group(&c, 1));
            if name == "." || name == ".." {
                return None;
            }
            let attrs = group(&c, 2);
            let mut entry = FileEntry::new(name.to_string(), if attrs.contains('D') { "directory" } else { "file" });
            entry.size = Some(int(group(&c, 3)));
            entry.permissions = attrs.to_string();
            entry.date = strip(group(&c, 4)).to_string();
            entry.is_hidden = attrs.contains('H');
            entry.extra_data.insert("system".into(), json!(attrs.contains('S')));
            entry.extra_data.insert("archive".into(), json!(attrs.contains('A')));
            entry.extra_data.insert("readonly".into(), json!(attrs.contains('R')));
            Some(entry)
        })
        .collect()
}

static LS_ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    rx(
        r"^([dlcbps-][rwxsStT-]{9})[.+@]?\s+([0-9]+)\s+(\S+)\s+(\S+)\s+([0-9]+)\s+(\w+\s+[0-9]+\s+[0-9:]+)\s+(.+)$",
        false,
        true,
    )
});

/// `ls -l` / ftp listing, including the SELinux (`.`), ACL (`+`) and xattr (`@`)
/// suffix after the permission string.
fn parse_ls_files(output: &str) -> Vec<FileEntry> {
    LS_ENTRY
        .captures_iter(output)
        .filter_map(|c| {
            let name = strip(group(&c, 7));
            if name == "." || name == ".." {
                return None;
            }
            let perms = group(&c, 1);
            let file_type = match perms.as_bytes()[0] {
                b'd' => "directory",
                b'l' => "link",
                _ => "file",
            };
            let mut entry = FileEntry::new(name.to_string(), file_type);
            entry.size = Some(int(group(&c, 5)));
            entry.permissions = perms.to_string();
            entry.owner = group(&c, 3).to_string();
            entry.group = group(&c, 4).to_string();
            entry.date = group(&c, 6).to_string();
            entry.is_hidden = name.starts_with('.');
            entry.is_readable = perms.as_bytes()[1] == b'r';
            entry.is_writable = perms.as_bytes()[2] == b'w';
            Some(entry)
        })
        .collect()
}

// ------------------------------------------------------------------ conversion

/// `DiscoveredFile.is_interesting_file`: `(true, reason)` for the first matching
/// rule. `.key` resolves to `password_file` because the substring `key` is
/// checked first.
pub fn is_interesting_file(filename: &str) -> (bool, Option<&'static str>) {
    let f = filename.to_lowercase();
    let ends = |exts: &[&str]| exts.iter().any(|e| f.ends_with(e));
    let has = |kws: &[&str]| kws.iter().any(|k| f.contains(k));
    let reason = if has(&["password", "passwd", "credentials", "secret", "key"]) {
        "password_file"
    } else if ends(&[".conf", ".config", ".ini", ".cfg", ".xml", ".yaml", ".yml"]) {
        "config_file"
    } else if ends(&[".bak", ".backup", ".old", ".orig"]) {
        "backup"
    } else if ends(&[".db", ".sqlite", ".sql", ".mdb"]) {
        "database"
    } else if has(&["id_rsa", "id_dsa", "id_ecdsa", ".pem", ".key", ".crt", ".cer"]) {
        "crypto_key"
    } else if matches!(f.as_str(), "sam" | "system" | "ntds.dit" | "security") {
        "windows_secrets"
    } else {
        return (false, None);
    };
    (true, Some(reason))
}

/// The dict `DiscoveredFile` rows are built from.
pub fn to_discovered_file_data(entry: &FileEntry, share_name: &str, path: &str) -> DiscoveredFileData {
    let (is_interesting, interest_reason) = is_interesting_file(&entry.name);
    let mut extra_data = entry.extra_data.clone();
    extra_data.insert("date".into(), json!(entry.date));
    extra_data.insert("hidden".into(), json!(entry.is_hidden));
    DiscoveredFileData {
        share_name: share_name.to_string(),
        path: path.to_string(),
        name: entry.name.clone(),
        file_type: entry.file_type.clone(),
        size: entry.size,
        permissions: RawPermissions {
            raw: entry.permissions.clone(),
            owner: entry.owner.clone(),
            group: entry.group.clone(),
        },
        is_readable: entry.is_readable,
        is_writable: entry.is_writable,
        is_interesting,
        interest_reason,
        extra_data,
    }
}

// ------------------------------------------------------------------ routing

const SHARE_TOOLS: [&str; 6] = ["smbmap", "nxc", "netexec", "crackmapexec", "showmount", "enum4linux"];
const FILE_LISTING_TOOLS: [&str; 3] = ["ls", "ftp", "dir"];
const WRAPPERS: [&str; 12] =
    ["sudo", "env", "proxychains", "proxychains4", "proxychains-ng", "nohup", "time", "timeout", "stdbuf", "nice", "command", "exec"];
const SHELLS: [&str; 4] = ["sh", "bash", "zsh", "dash"];

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| rx(r"^[A-Za-z_]\w*=", false, false));
static DURATION: LazyLock<Regex> = LazyLock::new(|| rx(r"^[0-9]+[smhd]?$", false, false));

fn basename_lower(token: &str) -> String {
    token.rsplit('/').next().unwrap_or("").to_lowercase()
}

/// Basenames of the programs a shell command line runs (`service_parser.py:
/// _command_executables`): splits on `&& || ; |`, skips `VAR=val`, flags and
/// wrapper words (sudo, proxychains, ...), and looks inside `sh -c '...'`.
fn command_executables(command: &str) -> HashSet<String> {
    let tokens: Vec<String> = shlex_split(command).unwrap_or_else(|_| split_ws(command).into_iter().map(String::from).collect());
    let mut exes = HashSet::new();
    let mut segment: Vec<&str> = Vec::new();
    let boundary = ";".to_string();
    for tok in tokens.iter().chain(std::iter::once(&boundary)) {
        if tok.is_empty() || !tok.chars().all(|c| "();<>|&".contains(c)) {
            segment.push(tok);
            continue;
        }
        let skip = |t: &str| {
            ASSIGNMENT.is_match(t) || t.starts_with('-') || DURATION.is_match(t) || WRAPPERS.contains(&basename_lower(t).as_str())
        };
        if let Some(i) = segment.iter().position(|t| !skip(t)) {
            let exe = basename_lower(segment[i]);
            let c_flag = segment[i + 1..].iter().position(|t| *t == "-c").map(|p| i + 1 + p);
            match c_flag {
                Some(j) if SHELLS.contains(&exe.as_str()) => {
                    if let Some(script) = segment.get(j + 1) {
                        exes.extend(command_executables(script));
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

/// Parse one execution's output for shares and files, routing by the
/// executable in `command` (F17; Python matched substrings of the whole line):
/// share tools (smbmap, nxc, netexec, crackmapexec, showmount, enum4linux, and
/// `smbclient -L`) give `shares`; `smbmap` with `-r`/`--depth` also gives
/// `files_by_share`; otherwise smbclient (no `-L`), ls, ftp and dir give `files`.
/// Share host IPs are left empty for shares without their own IP; the caller
/// attributes them to the execution host.
pub fn parse(command: &str, output: &str) -> ShareParse {
    let stdout = strip_ansi(output);
    let lower = command.to_lowercase();
    let exes = command_executables(command);
    let runs = |tools: &[&str]| tools.iter().any(|t| exes.contains(*t));

    let smbclient = runs(&["smbclient"]);
    let smbclient_share_listing = smbclient && lower.contains("-l");
    let is_share_discovery = runs(&SHARE_TOOLS) || smbclient_share_listing;
    let is_smbmap_recursive = runs(&["smbmap"]) && (lower.contains("-r") || lower.contains("--depth"));
    let is_file_listing = (smbclient && !smbclient_share_listing) || runs(&FILE_LISTING_TOOLS);

    let tool = detect_tool(&stdout);
    let mut result = ShareParse { tool: tool.to_string(), shares: Vec::new(), files_by_share: Vec::new(), files: Vec::new() };
    if is_share_discovery {
        result.shares = parse_shares(&stdout, Some(tool), "");
    }
    if is_smbmap_recursive {
        result.files_by_share = parse_smbmap_files(&stdout);
    } else if is_file_listing && !is_share_discovery {
        result.files = parse_files(&stdout, Some(tool));
    }
    result
}
