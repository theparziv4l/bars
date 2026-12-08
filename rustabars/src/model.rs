//! Plain row structs and enums shared by every module. Owned by the orchestrator.

use rusqlite::Row;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::Serialize;
use serde_json::Value;

/// Lower-case string enums stored as TEXT.
macro_rules! text_enum {
    ($name:ident { $($var:ident = $s:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        pub enum $name { $(#[serde(rename = $s)] $var),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$var),+];
            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $s),+ }
            }
        }

        impl std::str::FromStr for $name {
            type Err = anyhow::Error;
            fn from_str(s: &str) -> anyhow::Result<Self> {
                match s {
                    $($s => Ok($name::$var),)+
                    _ => anyhow::bail!(concat!("invalid ", stringify!($name), ": {}"), s),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::from(self.as_str()))
            }
        }

        impl FromSql for $name {
            fn column_result(v: ValueRef<'_>) -> FromSqlResult<Self> {
                v.as_str()?.parse().map_err(|e: anyhow::Error| FromSqlError::Other(e.into()))
            }
        }
    };
}

text_enum!(ExecStatus { Pending = "pending", Running = "running", Completed = "completed", Failed = "failed", Timeout = "timeout", Cancelled = "cancelled" });
text_enum!(FlowStatus { Pending = "pending", Running = "running", Paused = "paused", Completed = "completed", Failed = "failed", Cancelled = "cancelled" });
text_enum!(ProjectStatus { Planning = "planning", Active = "active", Paused = "paused", Completed = "completed", Archived = "archived" });
// Declaration order is severity rank: derived Ord gives Info < ... < Critical.
text_enum!(Severity { Info = "info", Low = "low", Medium = "medium", High = "high", Critical = "critical" });
text_enum!(FindingStatus { Open = "open", Confirmed = "confirmed", Remediated = "remediated", Accepted = "accepted", FalsePositive = "false_positive" });
text_enum!(OnFailure { Stop = "stop", Continue = "continue", SkipRemaining = "skip_remaining" });
text_enum!(TargetMode { Inherit = "inherit", All = "all", Filtered = "filtered", Single = "single" });

impl ExecStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, ExecStatus::Pending | ExecStatus::Running)
    }
}

impl FlowStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, FlowStatus::Completed | FlowStatus::Failed | FlowStatus::Cancelled)
    }
}

/// One alert pattern hit in a command's stdout.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alert {
    pub severity: Severity,
    pub pattern: String,
    /// The match (first group when the pattern has groups); may be empty.
    pub matched_text: String,
    /// The stripped line containing `matched_text`; `None` when the match spans a newline.
    pub context_line: Option<String>,
}

/// Sort key for IP-ish strings (F22): IPv4 first, then IPv6, numerically; anything else after, as text.
pub fn ip_sort_key(s: &str) -> (u8, u128, String) {
    match s.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(a)) => (0, u32::from(a) as u128, String::new()),
        Ok(std::net::IpAddr::V6(a)) => (1, u128::from(a), String::new()),
        Err(_) => (2, 0, s.to_lowercase()),
    }
}

/// Reads a JSON TEXT column; NULL or invalid JSON becomes Value::Null.
fn json(r: &Row, col: &str) -> rusqlite::Result<Value> {
    let s: Option<String> = r.get(col)?;
    Ok(s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null))
}

macro_rules! row_struct {
    ($name:ident { $($field:ident : $ty:ty = $how:tt $col:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Serialize)]
        pub struct $name { $(pub $field: $ty),+ }

        impl $name {
            pub fn from_row(r: &Row) -> rusqlite::Result<Self> {
                Ok($name { $($field: row_struct!(@get r, $how, $col)),+ })
            }
        }
    };
    (@get $r:ident, col, $col:literal) => { $r.get($col)? };
    (@get $r:ident, json, $col:literal) => { json($r, $col)? };
}

row_struct!(Project {
    id: i64 = col "id", name: String = col "name", description: Option<String> = col "description",
    scope: Value = json "scope", status: ProjectStatus = col "status", created_at: String = col "created_at",
    start_date: Option<String> = col "start_date", end_date: Option<String> = col "end_date",
    updated_at: String = col "updated_at", deleted_at: Option<String> = col "deleted_at",
    extra_data: Value = json "extra_data",
});

row_struct!(AdDomain {
    id: i64 = col "id", project_id: i64 = col "project_id", name: String = col "name",
    netbios_name: Option<String> = col "netbios_name", dc_ip: Option<String> = col "dc_ip",
    dc_fqdn: Option<String> = col "dc_fqdn", description: Option<String> = col "description",
    trust_type: Option<String> = col "trust_type", parent_domain_id: Option<i64> = col "parent_domain_id",
    extra_data: Value = json "extra_data", created_at: String = col "created_at",
    updated_at: String = col "updated_at", deleted_at: Option<String> = col "deleted_at",
});

row_struct!(Host {
    id: i64 = col "id", project_id: i64 = col "project_id", ip_address: Option<String> = col "ip_address",
    hostname: Option<String> = col "hostname", fqdn: Option<String> = col "fqdn",
    os_info: Option<String> = col "os_info", status: String = col "status", notes: Option<String> = col "notes",
    extra_data: Value = json "extra_data", tags: Value = json "tags", excluded: bool = col "excluded",
    discovered_at: String = col "discovered_at", updated_at: String = col "updated_at",
    deleted_at: Option<String> = col "deleted_at",
});

row_struct!(Service {
    id: i64 = col "id", host_id: i64 = col "host_id", port: i64 = col "port", protocol: String = col "protocol",
    name: Option<String> = col "name", version: Option<String> = col "version", product: Option<String> = col "product",
    state: String = col "state", banner: Option<String> = col "banner", ssl: bool = col "ssl",
    extra_data: Value = json "extra_data", discovered_at: String = col "discovered_at",
});

row_struct!(ChecklistGroup {
    id: i64 = col "id", project_id: Option<i64> = col "project_id", ad_domain_id: Option<i64> = col "ad_domain_id",
    name: String = col "name", description: Option<String> = col "description", order_index: i64 = col "order_index",
    icon: Option<String> = col "icon", color: Option<String> = col "color", collapsed: bool = col "collapsed",
    is_trashed: bool = col "is_trashed", is_template: bool = col "is_template",
    is_default_import: bool = col "is_default_import", requires_auth: bool = col "requires_auth",
    speed_profile: String = col "speed_profile", created_at: String = col "created_at",
    updated_at: String = col "updated_at",
});

row_struct!(ChecklistItem {
    id: i64 = col "id", group_id: i64 = col "group_id", name: String = col "name",
    description: Option<String> = col "description", command_template: String = col "command_template",
    output_regex: Value = json "output_regex", variables: Value = json "variables",
    order_index: i64 = col "order_index", enabled: bool = col "enabled", is_trashed: bool = col "is_trashed",
    timeout: i64 = col "timeout", alert_patterns: Value = json "alert_patterns",
    finding_template: Value = json "finding_template", input_definitions: Value = json "input_definitions",
    storage_policy: Value = json "storage_policy", parameter_schema: Value = json "parameter_schema",
    target_filter: Value = json "target_filter", tags: Value = json "tags",
    created_at: String = col "created_at", updated_at: String = col "updated_at",
});

row_struct!(Flow {
    id: i64 = col "id", project_id: Option<i64> = col "project_id", ad_domain_id: Option<i64> = col "ad_domain_id",
    name: String = col "name", description: Option<String> = col "description", is_template: bool = col "is_template",
    is_default_import: bool = col "is_default_import", requires_auth: bool = col "requires_auth",
    flow_definition: Value = json "flow_definition", tags: Value = json "tags",
    created_at: String = col "created_at", updated_at: String = col "updated_at",
});

row_struct!(FlowStep {
    id: i64 = col "id", flow_id: i64 = col "flow_id", checklist_item_id: i64 = col "checklist_item_id",
    order_index: i64 = col "order_index", input_mapping: Value = json "input_mapping",
    condition: Option<String> = col "condition", on_failure: OnFailure = col "on_failure",
    timeout_override: Option<i64> = col "timeout_override", target_mode: TargetMode = col "target_mode",
    target_filter: Value = json "target_filter", ui_position: Value = json "ui_position",
});

row_struct!(FlowExecution {
    id: String = col "id", flow_id: i64 = col "flow_id", status: FlowStatus = col "status",
    variables: Value = json "variables", target: Option<String> = col "target", targets: Value = json "targets",
    host_id: Option<i64> = col "host_id", started_at: Option<String> = col "started_at",
    completed_at: Option<String> = col "completed_at", created_at: String = col "created_at",
    error: Option<String> = col "error", paused_at_step: Option<i64> = col "paused_at_step",
});

row_struct!(Execution {
    id: i64 = col "id", item_id: i64 = col "item_id", host_id: Option<i64> = col "host_id",
    version: i64 = col "version", status: ExecStatus = col "status", command: String = col "command",
    variables_used: Value = json "variables_used", stdout: Option<String> = col "stdout",
    stderr: Option<String> = col "stderr", exit_code: Option<i64> = col "exit_code",
    parsed_output: Value = json "parsed_output", alerts_triggered: Value = json "alerts_triggered",
    created_at: String = col "created_at", updated_at: String = col "updated_at",
    started_at: Option<String> = col "started_at", completed_at: Option<String> = col "completed_at",
    deleted_at: Option<String> = col "deleted_at", flow_execution_id: Option<String> = col "flow_execution_id",
    flow_step_index: Option<i64> = col "flow_step_index",
});

row_struct!(DiscoveredFile {
    id: i64 = col "id", host_id: i64 = col "host_id", execution_id: Option<i64> = col "execution_id",
    share_name: String = col "share_name", path: String = col "path", name: String = col "name",
    file_type: String = col "file_type", size: Option<i64> = col "size", permissions: Value = json "permissions",
    is_readable: bool = col "is_readable", is_writable: bool = col "is_writable",
    is_executable: bool = col "is_executable", is_interesting: bool = col "is_interesting",
    interest_reason: Option<String> = col "interest_reason", content_preview: Option<String> = col "content_preview",
    local_path: Option<String> = col "local_path", downloaded_at: Option<String> = col "downloaded_at",
    extra_data: Value = json "extra_data", discovered_at: String = col "discovered_at",
});

row_struct!(ProjectVariable {
    id: i64 = col "id", project_id: i64 = col "project_id", key: String = col "key", value: Value = json "value",
    var_type: String = col "var_type", host_id: Option<i64> = col "host_id",
    ad_domain_id: Option<i64> = col "ad_domain_id", created_at: String = col "created_at",
    updated_at: String = col "updated_at",
});

row_struct!(LibraryVariable {
    id: i64 = col "id", key: String = col "key", value: Value = json "value", var_type: String = col "var_type",
    description: Option<String> = col "description", is_default_import: bool = col "is_default_import",
    created_at: String = col "created_at",
});

row_struct!(Finding {
    id: i64 = col "id", project_id: i64 = col "project_id", title: String = col "title",
    description: Option<String> = col "description", severity: Severity = col "severity",
    status: FindingStatus = col "status", cvss_vector: Option<String> = col "cvss_vector",
    cvss_score: Option<f64> = col "cvss_score", cwe: Option<String> = col "cwe", cve: Option<String> = col "cve",
    remediation: Option<String> = col "remediation", notes: Option<String> = col "notes",
    references: Value = json "references", host_id: Option<i64> = col "host_id",
    service_id: Option<i64> = col "service_id", item_id: Option<i64> = col "item_id",
    execution_id: Option<i64> = col "execution_id", source: String = col "source",
    evidence_text: Option<String> = col "evidence_text", occurrences: i64 = col "occurrences",
    discovered_at: String = col "discovered_at", created_at: String = col "created_at",
    updated_at: String = col "updated_at", deleted_at: Option<String> = col "deleted_at",
});

row_struct!(Evidence {
    id: i64 = col "id", project_id: Option<i64> = col "project_id", finding_id: Option<i64> = col "finding_id",
    host_id: Option<i64> = col "host_id", execution_id: Option<i64> = col "execution_id", kind: String = col "kind",
    caption: Option<String> = col "caption", local_path: Option<String> = col "local_path",
    content: Option<String> = col "content", mime: Option<String> = col "mime",
    filename: Option<String> = col "filename", created_at: String = col "created_at",
    deleted_at: Option<String> = col "deleted_at",
});
