-- Rustabars schema. Applied on every open (all statements are IF NOT EXISTS).
-- Enums are stored lower-case. Timestamps are UTC text 'YYYY-MM-DD HH:MM:SS.SSS'.
-- JSON columns are TEXT checked with json_valid().

-- ---------------------------------------------------------------- projects
CREATE TABLE IF NOT EXISTS projects (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    description   TEXT,
    scope         TEXT NOT NULL DEFAULT '{"ips": [], "hostnames": [], "fqdns": [], "cidrs": [], "exclusions": []}'
                  CHECK (json_valid(scope)),
    status        TEXT NOT NULL DEFAULT 'planning'
                  CHECK (status IN ('planning','active','paused','completed','archived')),
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    start_date    TEXT,
    end_date      TEXT,
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    deleted_at    TEXT,
    extra_data    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra_data))   -- known key: project_path
);
CREATE INDEX IF NOT EXISTS ix_projects_name       ON projects(name);
CREATE INDEX IF NOT EXISTS ix_projects_deleted_at ON projects(deleted_at);

-- ---------------------------------------------------------------- ad_domains
CREATE TABLE IF NOT EXISTS ad_domains (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id       INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name             TEXT NOT NULL,
    netbios_name     TEXT,
    dc_ip            TEXT,
    dc_fqdn          TEXT,
    description      TEXT,
    trust_type       TEXT,   -- parent | child | forest_trust | external | shortcut (free text in old DB; '' and NULL both occur)
    parent_domain_id INTEGER REFERENCES ad_domains(id) ON DELETE SET NULL,
    extra_data       TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra_data)),
    created_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    deleted_at       TEXT
);
CREATE INDEX IF NOT EXISTS ix_ad_domains_project_id       ON ad_domains(project_id);
CREATE INDEX IF NOT EXISTS ix_ad_domains_parent_domain_id ON ad_domains(parent_domain_id);
CREATE INDEX IF NOT EXISTS ix_ad_domains_deleted_at       ON ad_domains(deleted_at);

-- ---------------------------------------------------------------- hosts
CREATE TABLE IF NOT EXISTS hosts (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id    INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    ip_address    TEXT,
    hostname      TEXT,
    fqdn          TEXT,
    os_info       TEXT,
    status        TEXT NOT NULL DEFAULT 'unknown',          -- up | down | unknown
    notes         TEXT,
    extra_data    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra_data)),   -- mac_address, ttl, hops, discovery_method, smb_signing, domain
    tags          TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
    excluded      INTEGER NOT NULL DEFAULT 0 CHECK (excluded IN (0,1)),
    discovered_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    deleted_at    TEXT
);
CREATE INDEX IF NOT EXISTS ix_hosts_project_id ON hosts(project_id);
CREATE INDEX IF NOT EXISTS ix_hosts_ip_address ON hosts(ip_address);
CREATE INDEX IF NOT EXISTS ix_hosts_hostname   ON hosts(hostname);
CREATE INDEX IF NOT EXISTS ix_hosts_fqdn       ON hosts(fqdn);
CREATE INDEX IF NOT EXISTS ix_hosts_excluded   ON hosts(excluded);
CREATE INDEX IF NOT EXISTS ix_hosts_deleted_at ON hosts(deleted_at);
CREATE INDEX IF NOT EXISTS ix_hosts_project_ip ON hosts(project_id, ip_address);
CREATE UNIQUE INDEX IF NOT EXISTS ux_hosts_project_ip_live ON hosts(project_id, ip_address)
    WHERE deleted_at IS NULL AND ip_address IS NOT NULL;

-- ---------------------------------------------------------------- services
CREATE TABLE IF NOT EXISTS services (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    host_id       INTEGER NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    port          INTEGER NOT NULL,
    protocol      TEXT NOT NULL DEFAULT 'tcp' CHECK (protocol IN ('tcp','udp')),
    name          TEXT,
    version       TEXT,
    product       TEXT,
    state         TEXT NOT NULL DEFAULT 'open',             -- open | closed | filtered
    banner        TEXT,
    ssl           INTEGER NOT NULL DEFAULT 0 CHECK (ssl IN (0,1)),
    extra_data    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra_data)),
    discovered_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_services_host_id         ON services(host_id);
CREATE INDEX IF NOT EXISTS ix_services_host_port_proto ON services(host_id, port, protocol);

-- ---------------------------------------------------------------- checklist_groups (project_id NULL = library template)
CREATE TABLE IF NOT EXISTS checklist_groups (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id        INTEGER REFERENCES projects(id) ON DELETE CASCADE,
    ad_domain_id      INTEGER REFERENCES ad_domains(id) ON DELETE SET NULL,
    name              TEXT NOT NULL,
    description       TEXT,
    order_index       INTEGER NOT NULL DEFAULT 0,
    icon              TEXT,
    color             TEXT,
    collapsed         INTEGER NOT NULL DEFAULT 0 CHECK (collapsed IN (0,1)),
    is_trashed        INTEGER NOT NULL DEFAULT 0 CHECK (is_trashed IN (0,1)),
    is_template       INTEGER NOT NULL DEFAULT 0 CHECK (is_template IN (0,1)),
    is_default_import INTEGER NOT NULL DEFAULT 0 CHECK (is_default_import IN (0,1)),
    requires_auth     INTEGER NOT NULL DEFAULT 0 CHECK (requires_auth IN (0,1)),
    speed_profile     TEXT NOT NULL DEFAULT 'default' CHECK (speed_profile IN ('stealth','default','fast')),
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_checklist_groups_project_id   ON checklist_groups(project_id);
CREATE INDEX IF NOT EXISTS ix_checklist_groups_ad_domain_id ON checklist_groups(ad_domain_id);

-- ---------------------------------------------------------------- checklist_items
CREATE TABLE IF NOT EXISTS checklist_items (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id          INTEGER NOT NULL REFERENCES checklist_groups(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    description       TEXT,
    command_template  TEXT NOT NULL,
    output_regex      TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(output_regex)),       -- {name: regex}
    variables         TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(variables)),
    order_index       INTEGER NOT NULL DEFAULT 0,
    enabled           INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
    is_trashed        INTEGER NOT NULL DEFAULT 0 CHECK (is_trashed IN (0,1)),
    timeout           INTEGER NOT NULL DEFAULT 3600,
    alert_patterns    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(alert_patterns)),    -- {severity: [regex]}
    finding_template  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(finding_template)),
    input_definitions TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(input_definitions)),
    storage_policy    TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(storage_policy)),
    parameter_schema  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(parameter_schema)),
    target_filter     TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(target_filter)),
    tags              TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_checklist_items_group_id   ON checklist_items(group_id);

-- ---------------------------------------------------------------- flows (project_id NULL = library template)
CREATE TABLE IF NOT EXISTS flows (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id        INTEGER REFERENCES projects(id) ON DELETE CASCADE,
    ad_domain_id      INTEGER REFERENCES ad_domains(id) ON DELETE SET NULL,
    name              TEXT NOT NULL,
    description       TEXT,
    is_template       INTEGER NOT NULL DEFAULT 0 CHECK (is_template IN (0,1)),
    is_default_import INTEGER NOT NULL DEFAULT 0 CHECK (is_default_import IN (0,1)),
    requires_auth     INTEGER NOT NULL DEFAULT 0 CHECK (requires_auth IN (0,1)),
    flow_definition   TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(flow_definition)),  -- {"edges":[{"source":i,"target":j}]}
    tags              TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags)),
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_flows_project_id   ON flows(project_id);
CREATE INDEX IF NOT EXISTS ix_flows_ad_domain_id ON flows(ad_domain_id);

-- ---------------------------------------------------------------- flow_steps
CREATE TABLE IF NOT EXISTS flow_steps (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    flow_id           INTEGER NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    checklist_item_id INTEGER NOT NULL REFERENCES checklist_items(id) ON DELETE CASCADE,
    order_index       INTEGER NOT NULL DEFAULT 0,
    input_mapping     TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(input_mapping)),
    condition         TEXT,
    on_failure        TEXT NOT NULL DEFAULT 'stop' CHECK (on_failure IN ('stop','continue','skip_remaining')),
    timeout_override  INTEGER,
    target_mode       TEXT NOT NULL DEFAULT 'inherit' CHECK (target_mode IN ('inherit','all','filtered','single')),
    target_filter     TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(target_filter)),
    ui_position       TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(ui_position))
);
CREATE INDEX IF NOT EXISTS ix_flow_steps_flow_id           ON flow_steps(flow_id);
CREATE INDEX IF NOT EXISTS ix_flow_steps_checklist_item_id ON flow_steps(checklist_item_id);

-- ---------------------------------------------------------------- flow_executions (TEXT uuid PK)
CREATE TABLE IF NOT EXISTS flow_executions (
    id             TEXT PRIMARY KEY,                 -- uuid4 string generated by the app
    flow_id        INTEGER NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    status         TEXT NOT NULL DEFAULT 'pending'
                   CHECK (status IN ('pending','running','paused','completed','failed','cancelled')),
    variables      TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(variables)),
    target         TEXT,
    targets        TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(targets)),
    host_id        INTEGER REFERENCES hosts(id) ON DELETE SET NULL,
    started_at     TEXT,
    completed_at   TEXT,
    created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    error          TEXT,
    paused_at_step INTEGER
);
CREATE INDEX IF NOT EXISTS ix_flow_executions_flow_id ON flow_executions(flow_id);
CREATE INDEX IF NOT EXISTS ix_flow_executions_host_id ON flow_executions(host_id);

-- ---------------------------------------------------------------- executions
CREATE TABLE IF NOT EXISTS executions (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id            INTEGER NOT NULL REFERENCES checklist_items(id) ON DELETE CASCADE,
    host_id            INTEGER REFERENCES hosts(id) ON DELETE SET NULL,
    version            INTEGER NOT NULL DEFAULT 1,
    status             TEXT NOT NULL DEFAULT 'pending'
                       CHECK (status IN ('pending','running','completed','failed','timeout','cancelled')),
    command            TEXT NOT NULL,
    variables_used     TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(variables_used)),
    stdout             TEXT,
    stderr             TEXT,
    exit_code          INTEGER,
    parsed_output      TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(parsed_output)),
    alerts_triggered   TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(alerts_triggered)),
    created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    started_at         TEXT,
    completed_at       TEXT,
    deleted_at         TEXT,
    flow_execution_id  TEXT,   -- flow run id, or batch parent execution id (no FK)
    flow_step_index    INTEGER
);
CREATE INDEX IF NOT EXISTS ix_executions_item_id          ON executions(item_id);
CREATE INDEX IF NOT EXISTS ix_executions_host_id          ON executions(host_id);
CREATE INDEX IF NOT EXISTS ix_executions_deleted_at       ON executions(deleted_at);
CREATE INDEX IF NOT EXISTS ix_executions_flow_execution_id ON executions(flow_execution_id);
CREATE INDEX IF NOT EXISTS ix_executions_item_host_status ON executions(item_id, host_id, status);
CREATE INDEX IF NOT EXISTS ix_executions_flow_status      ON executions(flow_execution_id, status);
CREATE INDEX IF NOT EXISTS ix_executions_item_version     ON executions(item_id, version);

-- ---------------------------------------------------------------- execution_outputs
CREATE TABLE IF NOT EXISTS execution_outputs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    execution_id INTEGER NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
    "key"        TEXT NOT NULL,
    value        TEXT NOT NULL,
    data_type    TEXT NOT NULL DEFAULT 'string'      -- string | int | float | bool | list | json | dict
);
CREATE INDEX IF NOT EXISTS ix_execution_outputs_execution_id ON execution_outputs(execution_id);
CREATE INDEX IF NOT EXISTS ix_execution_outputs_exec_key     ON execution_outputs(execution_id, "key");

-- ---------------------------------------------------------------- discovered_files
CREATE TABLE IF NOT EXISTS discovered_files (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    host_id          INTEGER NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    execution_id     INTEGER REFERENCES executions(id) ON DELETE CASCADE,   -- Python ORM deleted files with the execution
    share_name       TEXT NOT NULL,
    path             TEXT NOT NULL,
    name             TEXT NOT NULL,
    file_type        TEXT NOT NULL DEFAULT 'file',   -- file | directory | link | special
    size             INTEGER,
    permissions      TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(permissions)),
    is_readable      INTEGER NOT NULL DEFAULT 1 CHECK (is_readable IN (0,1)),
    is_writable      INTEGER NOT NULL DEFAULT 0 CHECK (is_writable IN (0,1)),
    is_executable    INTEGER NOT NULL DEFAULT 0 CHECK (is_executable IN (0,1)),
    is_interesting   INTEGER NOT NULL DEFAULT 0 CHECK (is_interesting IN (0,1)),
    interest_reason  TEXT,
    content_preview  TEXT,
    local_path       TEXT,
    downloaded_at    TEXT,
    extra_data       TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra_data)),
    discovered_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_discovered_files_host_id         ON discovered_files(host_id);
CREATE INDEX IF NOT EXISTS ix_discovered_files_execution_id    ON discovered_files(execution_id);
CREATE INDEX IF NOT EXISTS ix_discovered_files_share_name      ON discovered_files(share_name);
CREATE INDEX IF NOT EXISTS ix_discovered_files_name            ON discovered_files(name);
CREATE INDEX IF NOT EXISTS ix_discovered_files_host_share_path ON discovered_files(host_id, share_name, path);

-- ---------------------------------------------------------------- project_variables
CREATE TABLE IF NOT EXISTS project_variables (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    "key"        TEXT NOT NULL,
    value        TEXT NOT NULL CHECK (json_valid(value)),        -- JSON text (old rows: JSON-encoded string)
    var_type     TEXT NOT NULL DEFAULT 'string',                 -- string | json | file
    host_id      INTEGER REFERENCES hosts(id) ON DELETE CASCADE,
    ad_domain_id INTEGER REFERENCES ad_domains(id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);
CREATE INDEX IF NOT EXISTS ix_project_variables_project_id   ON project_variables(project_id);
CREATE INDEX IF NOT EXISTS ix_project_variables_host_id      ON project_variables(host_id);
CREATE INDEX IF NOT EXISTS ix_project_variables_ad_domain_id ON project_variables(ad_domain_id);
CREATE UNIQUE INDEX IF NOT EXISTS ux_vars_global ON project_variables(project_id, "key")
    WHERE host_id IS NULL AND ad_domain_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_vars_host   ON project_variables(project_id, host_id, "key")
    WHERE host_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_vars_domain ON project_variables(project_id, ad_domain_id, "key")
    WHERE ad_domain_id IS NOT NULL AND host_id IS NULL;

-- ---------------------------------------------------------------- library_variables (global templates)
CREATE TABLE IF NOT EXISTS library_variables (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    "key"             TEXT NOT NULL UNIQUE,
    value             TEXT NOT NULL CHECK (json_valid(value)),
    var_type          TEXT NOT NULL DEFAULT 'string',
    description       TEXT,
    is_default_import INTEGER NOT NULL DEFAULT 0 CHECK (is_default_import IN (0,1)),
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
);

-- ---------------------------------------------------------------- findings
CREATE TABLE IF NOT EXISTS findings (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id    INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title         TEXT NOT NULL,
    description   TEXT,
    severity      TEXT NOT NULL DEFAULT 'info'
                  CHECK (severity IN ('info','low','medium','high','critical')),
    status        TEXT NOT NULL DEFAULT 'open'
                  CHECK (status IN ('open','confirmed','remediated','accepted','false_positive')),
    cvss_vector   TEXT,
    cvss_score    REAL,
    cwe           TEXT,
    cve           TEXT,
    remediation   TEXT,
    notes         TEXT,
    "references"  TEXT NOT NULL DEFAULT '[]' CHECK (json_valid("references")),
    host_id       INTEGER REFERENCES hosts(id) ON DELETE SET NULL,
    service_id    INTEGER REFERENCES services(id) ON DELETE SET NULL,
    item_id       INTEGER REFERENCES checklist_items(id) ON DELETE SET NULL,
    execution_id  INTEGER REFERENCES executions(id) ON DELETE SET NULL,
    source        TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('alert','manual')),
    evidence_text TEXT,
    occurrences   INTEGER NOT NULL DEFAULT 1,
    discovered_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    updated_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    deleted_at    TEXT
);
CREATE INDEX IF NOT EXISTS ix_findings_project_id   ON findings(project_id);
CREATE INDEX IF NOT EXISTS ix_findings_severity     ON findings(severity);
CREATE INDEX IF NOT EXISTS ix_findings_status       ON findings(status);
CREATE INDEX IF NOT EXISTS ix_findings_host_id      ON findings(host_id);
CREATE INDEX IF NOT EXISTS ix_findings_service_id   ON findings(service_id);     -- added: FK cascade scans
CREATE INDEX IF NOT EXISTS ix_findings_item_id      ON findings(item_id);        -- added
CREATE INDEX IF NOT EXISTS ix_findings_execution_id ON findings(execution_id);   -- added
CREATE INDEX IF NOT EXISTS ix_findings_deleted_at   ON findings(deleted_at);

-- ---------------------------------------------------------------- evidence
CREATE TABLE IF NOT EXISTS evidence (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id   INTEGER REFERENCES projects(id) ON DELETE CASCADE,
    finding_id   INTEGER REFERENCES findings(id) ON DELETE CASCADE,
    host_id      INTEGER REFERENCES hosts(id) ON DELETE SET NULL,
    execution_id INTEGER REFERENCES executions(id) ON DELETE SET NULL,
    kind         TEXT NOT NULL DEFAULT 'file' CHECK (kind IN ('screenshot','file','text','output_excerpt')),
    caption      TEXT,
    local_path   TEXT,
    content      TEXT,
    mime         TEXT,
    filename     TEXT,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
    deleted_at   TEXT
);
CREATE INDEX IF NOT EXISTS ix_evidence_project_id   ON evidence(project_id);
CREATE INDEX IF NOT EXISTS ix_evidence_finding_id   ON evidence(finding_id);
CREATE INDEX IF NOT EXISTS ix_evidence_host_id      ON evidence(host_id);        -- added
CREATE INDEX IF NOT EXISTS ix_evidence_execution_id ON evidence(execution_id);   -- added
CREATE INDEX IF NOT EXISTS ix_evidence_deleted_at   ON evidence(deleted_at);

-- ---------------------------------------------------------------- updated_at maintenance (replaces ORM onupdate)
-- Fires only when the UPDATE did not itself change updated_at (guard also prevents recursion).
CREATE TRIGGER IF NOT EXISTS trg_projects_updated AFTER UPDATE ON projects
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE projects SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_ad_domains_updated AFTER UPDATE ON ad_domains
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE ad_domains SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_hosts_updated AFTER UPDATE ON hosts
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE hosts SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_checklist_groups_updated AFTER UPDATE ON checklist_groups
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE checklist_groups SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_checklist_items_updated AFTER UPDATE ON checklist_items
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE checklist_items SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_flows_updated AFTER UPDATE ON flows
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE flows SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_executions_updated AFTER UPDATE ON executions
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE executions SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_project_variables_updated AFTER UPDATE ON project_variables
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE project_variables SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;
CREATE TRIGGER IF NOT EXISTS trg_findings_updated AFTER UPDATE ON findings
WHEN NEW.updated_at IS OLD.updated_at BEGIN
    UPDATE findings SET updated_at = strftime('%Y-%m-%d %H:%M:%f','now') WHERE id = NEW.id; END;

-- ---------------------------------------------------------------- full-text search (trigram = substring match, 3+ chars)
CREATE VIRTUAL TABLE IF NOT EXISTS executions_fts USING fts5(
    command, stdout, stderr, content='executions', content_rowid='id', tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS trg_executions_fts_ai AFTER INSERT ON executions BEGIN
    INSERT INTO executions_fts(rowid, command, stdout, stderr) VALUES (NEW.id, NEW.command, NEW.stdout, NEW.stderr); END;
CREATE TRIGGER IF NOT EXISTS trg_executions_fts_ad AFTER DELETE ON executions BEGIN
    INSERT INTO executions_fts(executions_fts, rowid, command, stdout, stderr) VALUES ('delete', OLD.id, OLD.command, OLD.stdout, OLD.stderr); END;
CREATE TRIGGER IF NOT EXISTS trg_executions_fts_au AFTER UPDATE OF command, stdout, stderr ON executions BEGIN
    INSERT INTO executions_fts(executions_fts, rowid, command, stdout, stderr) VALUES ('delete', OLD.id, OLD.command, OLD.stdout, OLD.stderr);
    INSERT INTO executions_fts(rowid, command, stdout, stderr) VALUES (NEW.id, NEW.command, NEW.stdout, NEW.stderr); END;

CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
    name, path, content='discovered_files', content_rowid='id', tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS trg_files_fts_ai AFTER INSERT ON discovered_files BEGIN
    INSERT INTO files_fts(rowid, name, path) VALUES (NEW.id, NEW.name, NEW.path); END;
CREATE TRIGGER IF NOT EXISTS trg_files_fts_ad AFTER DELETE ON discovered_files BEGIN
    INSERT INTO files_fts(files_fts, rowid, name, path) VALUES ('delete', OLD.id, OLD.name, OLD.path); END;
CREATE TRIGGER IF NOT EXISTS trg_files_fts_au AFTER UPDATE OF name, path ON discovered_files BEGIN
    INSERT INTO files_fts(files_fts, rowid, name, path) VALUES ('delete', OLD.id, OLD.name, OLD.path);
    INSERT INTO files_fts(rowid, name, path) VALUES (NEW.id, NEW.name, NEW.path); END;

CREATE VIRTUAL TABLE IF NOT EXISTS hosts_fts USING fts5(
    ip_address, hostname, fqdn, notes, content='hosts', content_rowid='id', tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS trg_hosts_fts_ai AFTER INSERT ON hosts BEGIN
    INSERT INTO hosts_fts(rowid, ip_address, hostname, fqdn, notes) VALUES (NEW.id, NEW.ip_address, NEW.hostname, NEW.fqdn, NEW.notes); END;
CREATE TRIGGER IF NOT EXISTS trg_hosts_fts_ad AFTER DELETE ON hosts BEGIN
    INSERT INTO hosts_fts(hosts_fts, rowid, ip_address, hostname, fqdn, notes) VALUES ('delete', OLD.id, OLD.ip_address, OLD.hostname, OLD.fqdn, OLD.notes); END;
CREATE TRIGGER IF NOT EXISTS trg_hosts_fts_au AFTER UPDATE OF ip_address, hostname, fqdn, notes ON hosts BEGIN
    INSERT INTO hosts_fts(hosts_fts, rowid, ip_address, hostname, fqdn, notes) VALUES ('delete', OLD.id, OLD.ip_address, OLD.hostname, OLD.fqdn, OLD.notes);
    INSERT INTO hosts_fts(rowid, ip_address, hostname, fqdn, notes) VALUES (NEW.id, NEW.ip_address, NEW.hostname, NEW.fqdn, NEW.notes); END;
