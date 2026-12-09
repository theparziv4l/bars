-- Hand-written Bars (Python) database: the last SQLAlchemy schema, with sync, auth, claims and
-- findings tables, upper-case enum names and microsecond timestamps. Data is made up.
CREATE TABLE users (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, username VARCHAR(80) NOT NULL,
    email VARCHAR(255) NOT NULL, password_hash VARCHAR(255) NOT NULL, is_active BOOLEAN NOT NULL,
    role VARCHAR(20) NOT NULL, must_change_password BOOLEAN NOT NULL, created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL, last_login_at DATETIME, PRIMARY KEY (id));
CREATE TABLE sync_events (id INTEGER NOT NULL, event_id VARCHAR(36) NOT NULL, entity_type VARCHAR(80) NOT NULL,
    entity_public_id VARCHAR(36) NOT NULL, operation VARCHAR(24) NOT NULL, payload JSON NOT NULL,
    logical_ts INTEGER NOT NULL, source_node_id VARCHAR(120) NOT NULL, created_at DATETIME NOT NULL,
    applied_at DATETIME NOT NULL, PRIMARY KEY (id));
CREATE TABLE sync_cursors (id INTEGER NOT NULL, peer_node_id VARCHAR(120) NOT NULL, direction VARCHAR(16) NOT NULL,
    last_logical_ts INTEGER NOT NULL, updated_at DATETIME NOT NULL, PRIMARY KEY (id));
CREATE TABLE sync_peers (id INTEGER NOT NULL, base_url VARCHAR(512) NOT NULL, label VARCHAR(120),
    created_at DATETIME NOT NULL, PRIMARY KEY (id));
CREATE TABLE library_variables (id INTEGER NOT NULL, "key" VARCHAR(255) NOT NULL, value JSON NOT NULL,
    var_type VARCHAR(50) NOT NULL, description VARCHAR(500), is_default_import BOOLEAN DEFAULT 0 NOT NULL,
    created_at DATETIME DEFAULT (CURRENT_TIMESTAMP) NOT NULL, PRIMARY KEY (id), UNIQUE ("key"));
CREATE TABLE projects (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, name VARCHAR(255) NOT NULL,
    description TEXT, scope JSON NOT NULL, status VARCHAR(9) NOT NULL, created_at DATETIME NOT NULL,
    start_date DATETIME, end_date DATETIME, updated_at DATETIME NOT NULL, deleted_at DATETIME,
    created_by_user_id INTEGER, extra_data JSON NOT NULL, PRIMARY KEY (id),
    FOREIGN KEY(created_by_user_id) REFERENCES users (id) ON DELETE SET NULL);
CREATE TABLE project_members (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME,
    PRIMARY KEY (id));
CREATE TABLE ad_domains (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    name VARCHAR(255) NOT NULL, netbios_name VARCHAR(50), dc_ip VARCHAR(45), dc_fqdn VARCHAR(255),
    description TEXT, trust_type VARCHAR(50), parent_domain_id INTEGER, extra_data JSON NOT NULL,
    created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME, PRIMARY KEY (id));
CREATE TABLE hosts (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    ip_address VARCHAR(45), hostname VARCHAR(255), fqdn VARCHAR(255), os_info VARCHAR(255),
    status VARCHAR(50) NOT NULL, notes TEXT, extra_data JSON NOT NULL, tags JSON,
    discovered_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME, PRIMARY KEY (id));
CREATE TABLE services (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, host_id INTEGER NOT NULL,
    port INTEGER NOT NULL, protocol VARCHAR(10) NOT NULL, name VARCHAR(100), version VARCHAR(255),
    product VARCHAR(255), state VARCHAR(50) NOT NULL, banner TEXT, ssl BOOLEAN NOT NULL,
    extra_data JSON NOT NULL, discovered_at DATETIME NOT NULL, PRIMARY KEY (id));
CREATE TABLE checklist_groups (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER,
    ad_domain_id INTEGER, name VARCHAR(255) NOT NULL, description TEXT, order_index INTEGER NOT NULL,
    icon VARCHAR(50), color VARCHAR(20), collapsed BOOLEAN NOT NULL, is_trashed BOOLEAN NOT NULL,
    is_template BOOLEAN NOT NULL, is_default_import BOOLEAN DEFAULT 0 NOT NULL,
    requires_auth BOOLEAN DEFAULT 0 NOT NULL, speed_profile VARCHAR(20) DEFAULT 'default' NOT NULL,
    created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME, PRIMARY KEY (id));
CREATE TABLE checklist_items (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, group_id INTEGER NOT NULL,
    name VARCHAR(255) NOT NULL, description TEXT, command_template TEXT NOT NULL, output_regex JSON NOT NULL,
    variables JSON NOT NULL, order_index INTEGER NOT NULL, enabled BOOLEAN NOT NULL, is_trashed BOOLEAN NOT NULL,
    timeout INTEGER NOT NULL, alert_patterns JSON NOT NULL, finding_template JSON NOT NULL,
    input_definitions JSON NOT NULL, storage_policy JSON NOT NULL, parameter_schema JSON NOT NULL,
    target_filter JSON NOT NULL, tags JSON NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL,
    deleted_at DATETIME, PRIMARY KEY (id));
CREATE TABLE flows (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER,
    name VARCHAR(255) NOT NULL, description TEXT, is_template BOOLEAN NOT NULL,
    is_default_import BOOLEAN DEFAULT 0 NOT NULL, requires_auth BOOLEAN DEFAULT 0 NOT NULL, ad_domain_id INTEGER,
    flow_definition JSON NOT NULL, tags JSON NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL,
    PRIMARY KEY (id));
CREATE TABLE project_variables (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    "key" VARCHAR(255) NOT NULL, value JSON NOT NULL, var_type VARCHAR(50) NOT NULL, host_id INTEGER,
    ad_domain_id INTEGER, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME,
    PRIMARY KEY (id));
CREATE TABLE flow_executions (id VARCHAR(36) NOT NULL, flow_id INTEGER NOT NULL, status VARCHAR(20) NOT NULL,
    variables JSON NOT NULL, target TEXT, targets JSON NOT NULL, host_id INTEGER, started_at DATETIME,
    completed_at DATETIME, created_at DATETIME NOT NULL, started_by_user_id INTEGER, error TEXT,
    paused_at_step INTEGER, PRIMARY KEY (id));
CREATE TABLE executions (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, item_id INTEGER NOT NULL,
    host_id INTEGER, version INTEGER NOT NULL, status VARCHAR(9) NOT NULL, command TEXT NOT NULL,
    variables_used JSON NOT NULL, stdout TEXT, stderr TEXT, exit_code INTEGER, parsed_output JSON NOT NULL,
    alerts_triggered JSON NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL,
    started_at DATETIME, completed_at DATETIME, deleted_at DATETIME, started_by_user_id INTEGER,
    flow_execution_id VARCHAR(50), flow_step_index INTEGER, PRIMARY KEY (id));
CREATE TABLE flow_steps (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, flow_id INTEGER NOT NULL,
    checklist_item_id INTEGER NOT NULL, order_index INTEGER NOT NULL, input_mapping JSON NOT NULL,
    condition TEXT, on_failure VARCHAR(50) NOT NULL, timeout_override INTEGER, target_mode VARCHAR(20) NOT NULL,
    target_filter JSON NOT NULL, ui_position JSON NOT NULL, PRIMARY KEY (id));
CREATE TABLE checklist_claims (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL, host_id INTEGER, host_scope_key VARCHAR(64) NOT NULL, claimed_by_user_id INTEGER,
    claimed_at DATETIME, lease_expires_at DATETIME, is_active BOOLEAN NOT NULL, version INTEGER NOT NULL,
    created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, deleted_at DATETIME, PRIMARY KEY (id));
CREATE TABLE execution_outputs (id INTEGER NOT NULL, execution_id INTEGER NOT NULL, "key" VARCHAR(255) NOT NULL,
    value TEXT NOT NULL, data_type VARCHAR(50) NOT NULL, PRIMARY KEY (id));
CREATE TABLE discovered_files (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, host_id INTEGER NOT NULL,
    execution_id INTEGER, share_name VARCHAR(255) NOT NULL, path TEXT NOT NULL, name VARCHAR(255) NOT NULL,
    file_type VARCHAR(50) NOT NULL, size BIGINT, permissions JSON NOT NULL, is_readable BOOLEAN NOT NULL,
    is_writable BOOLEAN NOT NULL, is_executable BOOLEAN NOT NULL, is_interesting BOOLEAN NOT NULL,
    interest_reason VARCHAR(255), content_preview TEXT, local_path TEXT, downloaded_at DATETIME,
    extra_data JSON NOT NULL, discovered_at DATETIME NOT NULL, PRIMARY KEY (id));
CREATE TABLE findings (id INTEGER NOT NULL, public_id VARCHAR(36) NOT NULL, project_id INTEGER NOT NULL,
    title VARCHAR(500) NOT NULL, severity VARCHAR(8) NOT NULL, PRIMARY KEY (id));

INSERT INTO users VALUES (1, 'u-1', 'admin', 'admin@example.test', 'x', 1, 'ADMIN', 0,
    '2026-01-01 00:00:00.000000', '2026-01-01 00:00:00.000000', NULL);
INSERT INTO sync_events VALUES (1, 'e-1', 'project', 'p-7', 'upsert', '{}', 1, 'node-a',
    '2026-01-01 00:00:00.000000', '2026-01-01 00:00:00.000000');
INSERT INTO sync_cursors VALUES (1, 'node-b', 'pull', 1, '2026-01-01 00:00:00.000000');
INSERT INTO sync_peers VALUES (1, 'http://peer.example.test', 'peer', '2026-01-01 00:00:00.000000');
INSERT INTO library_variables VALUES (1, 'wordlist', '"/usr/share/wordlists/rockyou.txt"', 'string', 'wl', 1,
    '2026-01-01 00:00:00');
INSERT INTO projects VALUES (7, 'p-7', 'Old Engagement', 'made up', '{"ips": ["10.0.0.0/24"]}', 'ACTIVE',
    '2026-05-13 20:49:49.129487', NULL, NULL, '2026-05-13 20:49:49.129487', NULL, 1, '{}');
INSERT INTO project_members VALUES (1, 'm-1', 7, 1, '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO ad_domains VALUES (3, 'd-3', 7, 'corp.local', 'CORP', '10.0.0.1', 'dc1.corp.local', NULL, '', NULL, '{}',
    '2026-05-13 20:49:49.129487', '2026-05-13 20:49:49.129487', NULL);
-- Host 12 repeats host 11's live IP: Rustabars keeps one live host per IP.
INSERT INTO hosts VALUES (11, 'h-11', 7, '10.0.0.1', 'dc1', NULL, NULL, 'up', NULL, '{}', '[]',
    '2026-05-13 20:49:49.129487', '2026-05-13 20:49:49.129487', NULL);
INSERT INTO hosts VALUES (12, 'h-12', 7, '10.0.0.1', 'dc1-again', NULL, NULL, 'up', NULL, '{}', NULL,
    '2026-05-13 20:49:49.129487', '2026-05-13 20:49:49.129487', NULL);
INSERT INTO services VALUES (1, 's-1', 11, 445, 'tcp', 'microsoft-ds', NULL, NULL, 'open', NULL, 0, '{}',
    '2026-05-13 20:49:49.129487');
INSERT INTO services VALUES (2, 's-2', 12, 80, 'tcp', 'http', NULL, NULL, 'open', NULL, 0, '{}',
    '2026-05-13 20:49:49.129487');
INSERT INTO checklist_groups VALUES (5, 'g-5', NULL, NULL, 'Library Recon', NULL, 0, NULL, NULL, 0, 0, 1, 1, 0,
    'default', '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO checklist_groups VALUES (6, 'g-6', 7, 3, 'Recon', NULL, 0, NULL, NULL, 0, 0, 0, 0, 0, 'default',
    '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO checklist_groups VALUES (9, 'g-9', 7, NULL, 'Deleted group', NULL, 1, NULL, NULL, 0, 0, 0, 0, 0,
    'default', '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-02-01 00:00:00');
INSERT INTO checklist_items VALUES (20, 'i-20', 6, 'nmap', NULL, 'nmap {target}', '{}', '{}', 0, 1, 0, 3600, '{}',
    '{}', '{}', '{}', '{}', '{}', '[]', '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO checklist_items VALUES (21, 'i-21', 6, 'gone', NULL, 'echo gone', '{}', '{}', 1, 1, 0, 3600, '{}',
    '{}', '{}', '{}', '{}', '{}', '[]', '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-02-01 00:00:00');
INSERT INTO checklist_items VALUES (30, 'i-30', 9, 'in deleted group', NULL, 'echo x', '{}', '{}', 0, 1, 0, 3600,
    '{}', '{}', '{}', '{}', '{}', '{}', '[]', '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO flows VALUES (4, 'f-4', 7, 'Pipeline', NULL, 0, 0, 0, NULL, '{"edges": [{"source": 0, "target": 1}]}',
    '[]', '2026-01-01 00:00:00', '2026-01-01 00:00:00');
INSERT INTO flow_steps VALUES (1, 'fs-1', 4, 20, 0, '{}', NULL, 'stop', NULL, 'inherit', '{}', '{}');
INSERT INTO flow_steps VALUES (2, 'fs-2', 4, 21, 1, '{}', NULL, 'continue', NULL, 'all', '{}', '{}');
INSERT INTO flow_executions VALUES ('11111111-2222-3333-4444-555555555555', 4, 'completed', '{}', NULL, '[]', 11,
    '2026-05-13 21:00:00.000001', '2026-05-13 21:05:00.000001', '2026-05-13 21:00:00.000001', 1, NULL, NULL);
INSERT INTO executions VALUES (100, 'x-100', 20, 11, 1, 'COMPLETED', 'nmap 10.0.0.1', '{}',
    'open port 445 microsoft-ds', '', 0, '{}', '[]', '2026-05-13 21:22:08.212834', '2026-05-13 21:22:08.212834',
    '2026-05-13 21:22:08.245679', NULL, NULL, 1, '11111111-2222-3333-4444-555555555555', 0);
INSERT INTO executions VALUES (101, 'x-101', 21, 11, 1, 'FAILED', 'echo gone', '{}', 'gone', '', 1, '{}', '[]',
    '2026-05-13 21:22:08.212834', '2026-05-13 21:22:08.212834', NULL, NULL, NULL, 1, NULL, NULL);
INSERT INTO executions VALUES (102, 'x-102', 20, 12, 2, 'CANCELLED', 'nmap 10.0.0.1', '{}', NULL, NULL, NULL, '{}',
    '[]', '2026-05-13 21:22:08.212834', '2026-05-13 21:22:08.212834', NULL, NULL, NULL, 1, NULL, NULL);
INSERT INTO execution_outputs VALUES (1, 100, 'ports', '["445"]', 'list');
INSERT INTO discovered_files VALUES (1, 'df-1', 11, 100, 'C$', '/Users', 'secret.txt', 'file', 12, '{}', 1, 0, 0, 1,
    'name', NULL, '/home/kali/old/secret.txt', NULL, '{}', '2026-05-13 21:22:08.212834');
-- A soft-deleted variable sharing the live one's key: Rustabars' unique index has no deleted_at.
INSERT INTO project_variables VALUES (1, 'v-1', 7, 'domain', '"corp.local"', 'string', NULL, NULL,
    '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO project_variables VALUES (2, 'v-2', 7, 'domain', '"old.local"', 'string', NULL, NULL,
    '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-02-01 00:00:00');
INSERT INTO checklist_claims VALUES (1, 'c-1', 7, 20, 11, '11', 1, NULL, NULL, 1, 1, '2026-01-01 00:00:00',
    '2026-01-01 00:00:00', NULL);
INSERT INTO findings VALUES (1, 'fi-1', 7, 'SMB signing off', 'HIGH');
-- Host-scoped variables: one on the duplicate host, one on a host that no longer exists.
INSERT INTO project_variables VALUES (3, 'v-3', 7, 'user', '"bob"', 'string', 12, NULL,
    '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
INSERT INTO project_variables VALUES (4, 'v-4', 7, 'pass', '"hunter2"', 'string', 99, NULL,
    '2026-01-01 00:00:00', '2026-01-01 00:00:00', NULL);
