//! Reporting MCP server: HTTP guards, JSON-RPC lifecycle and the tools, end to end.
mod common;

use rusqlite::params;
use rustabars::db::{self, Paths};
use rustabars::mcp::Server;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn http(port: u16, method: &str, host: &str, auth: Option<&str>, origin: Option<&str>, body: &str) -> (u16, String) {
    let (code, out) = http_path(port, method, "/mcp", host, auth, origin, body);
    (code, String::from_utf8(out).unwrap())
}

fn http_path(port: u16, method: &str, path: &str, host: &str, auth: Option<&str>, origin: Option<&str>, body: &str) -> (u16, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len());
    if let Some(a) = auth {
        req += &format!("Authorization: Bearer {a}\r\n");
    }
    if let Some(o) = origin {
        req += &format!("Origin: {o}\r\n");
    }
    req += "\r\n";
    req += body;
    s.write_all(req.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    let code = std::str::from_utf8(&out[9..12]).unwrap().parse().unwrap();
    let at = out.windows(4).position(|w| w == b"\r\n\r\n").map_or(out.len(), |i| i + 4);
    (code, out[at..].to_vec())
}

/// GET of a download URL handed out by a tool (no token).
fn download(url: &str, host: &str) -> (u16, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (hostport, path) = rest.split_once('/').unwrap();
    let port: u16 = hostport.rsplit(':').next().unwrap().parse().unwrap();
    http_path(port, "GET", &format!("/{path}"), host, None, None, "")
}

struct Fixture {
    server: Server,
    pid: i64,
    exec: i64,
    folder: std::path::PathBuf,
}

fn setup() -> Fixture {
    setup_with(false)
}

fn setup_with(lan: bool) -> Fixture {
    let root = common::tmp("mcp");
    let paths = Paths::under(&root);
    paths.ensure().unwrap();
    let folder = root.join("projects/acme");
    std::fs::create_dir_all(folder.join("scans")).unwrap();
    std::fs::write(folder.join("scans/nmap.txt"), "Nmap scan report for 10.0.0.5\n445/tcp open microsoft-ds\n").unwrap();
    let c = db::open(&paths.db_file()).unwrap();
    c.execute(
        "INSERT INTO projects (name, extra_data) VALUES ('Acme', ?1)",
        [json!({"project_path": folder}).to_string()],
    )
    .unwrap();
    let pid = c.last_insert_rowid();
    let host = common::seed_host(&c, pid, "10.0.0.5");
    c.execute("INSERT INTO services (host_id, port, name, product) VALUES (?1, 445, 'microsoft-ds', 'Samba')", [host]).unwrap();
    let item = common::seed_item(&c, Some(pid), "nxc smb {target}");
    c.execute(
        "INSERT INTO executions (item_id, host_id, status, command, stdout, stderr, exit_code) VALUES (?1, ?2, 'completed', ?3, ?4, '', 0)",
        params![item, host, "nxc smb 10.0.0.5", "SMB 10.0.0.5 445 DC01 [*] Windows Server\nSMB 10.0.0.5 445 DC01 (signing:False)\nline three\n"],
    )
    .unwrap();
    let exec = c.last_insert_rowid();
    c.execute("INSERT INTO project_variables (project_id, \"key\", value) VALUES (?1, 'domain', '\"corp.local\"')", [pid]).unwrap();
    let server = Server::start(&paths, 0, TOKEN, lan).unwrap();
    Fixture { server, pid, exec, folder }
}

fn rpc(f: &Fixture, method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string();
    let host = format!("127.0.0.1:{}", f.server.port);
    let (code, out) = http(f.server.port, "POST", &host, Some(TOKEN), None, &body);
    assert_eq!(code, 200, "{out}");
    serde_json::from_str(&out).unwrap()
}

fn tool(f: &Fixture, name: &str, args: Value) -> Value {
    rpc(f, "tools/call", json!({"name": name, "arguments": args}))["result"].clone()
}

fn text(r: &Value, i: usize) -> String {
    r["content"][i]["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn http_guards() {
    let f = setup();
    let port = f.server.port;
    let host = format!("127.0.0.1:{port}");
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    assert_eq!(http(port, "POST", &host, None, None, ping).0, 401);
    assert_eq!(http(port, "POST", &host, Some("wrong-token-wrong-token-wrong-tok"), None, ping).0, 401);
    assert_eq!(http(port, "POST", "evil.example:80", Some(TOKEN), None, ping).0, 403);
    assert_eq!(http(port, "POST", &host, Some(TOKEN), Some("https://evil.example"), ping).0, 403);
    assert_eq!(http(port, "GET", &host, Some(TOKEN), None, "").0, 405);
    assert_eq!(http(port, "POST", &host, Some(TOKEN), Some("http://localhost:3000"), ping).0, 200);
    // Notifications get 202 and no body.
    let (code, body) = http(port, "POST", &host, Some(TOKEN), None, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    assert_eq!((code, body.as_str()), (202, ""));
}

#[test]
fn initialize_and_list_tools() {
    let f = setup();
    let r = rpc(&f, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert!(r["result"]["capabilities"]["tools"].is_object());
    let tools = rpc(&f, "tools/list", json!({}))["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for n in ["list_projects", "get_execution", "search", "screenshot_output", "list_variables", "read_project_file"] {
        assert!(names.contains(&n), "{n} missing");
    }
    assert!(names.iter().all(|n| !n.contains("run") || *n == "list_executions"), "no tool may run commands: {names:?}");
    assert_eq!(rpc(&f, "nope", json!({}))["error"]["code"], -32601);
}

#[test]
fn reading_tools() {
    let f = setup();
    let projects: Value = serde_json::from_str(&text(&tool(&f, "list_projects", json!({})), 0)).unwrap();
    assert_eq!(projects[0]["name"], "Acme");
    let p: Value = serde_json::from_str(&text(&tool(&f, "get_project", json!({"project_id": f.pid})), 0)).unwrap();
    assert_eq!(p["counts"]["services"], 1);
    let vars = text(&tool(&f, "list_variables", json!({"project_id": f.pid})), 0);
    assert!(vars.contains("corp.local"));
    let svc = text(&tool(&f, "list_services", json!({"project_id": f.pid, "service": "samba"})), 0);
    assert!(svc.contains("\"port\": 445"));
    let runs = text(&tool(&f, "list_executions", json!({"project_id": f.pid, "command": "NXC"})), 0);
    assert!(runs.contains(&format!("\"execution_id\": {}", f.exec)));

    let r = tool(&f, "get_execution", json!({"execution_id": f.exec, "grep": "signing"}));
    let out = text(&r, 1);
    assert!(out.contains("2> SMB 10.0.0.5 445 DC01 (signing:False)"), "{out}");
    assert!(!out.contains("line three"));

    let s = text(&tool(&f, "search", json!({"project_id": f.pid, "query": "signing:False"})), 0);
    assert!(s.contains(&format!("\"execution_id\": {}", f.exec)));

    let ls = text(&tool(&f, "list_project_files", json!({"project_id": f.pid, "path": "scans"})), 0);
    assert!(ls.contains("scans/nmap.txt"));
    let rd = tool(&f, "read_project_file", json!({"project_id": f.pid, "path": "scans/nmap.txt", "grep": "445"}));
    assert!(text(&rd, 1).contains("445/tcp open"));
    let bad = tool(&f, "read_project_file", json!({"project_id": f.pid, "path": "../../data/rustabars.db"}));
    assert_eq!(bad["isError"], true);
    assert_eq!(tool(&f, "get_execution", json!({"execution_id": 999}))["isError"], true);
}

#[test]
fn screenshot_saves_evidence() {
    let f = setup();
    let r = tool(&f, "screenshot_output", json!({"execution_id": f.exec, "highlight": "signing"}));
    assert_eq!(r["content"][0]["type"], "image", "{r}");
    assert_eq!(r["content"][0]["mimeType"], "image/png");
    let info: Value = serde_json::from_str(&text(&r, 1)).unwrap();
    let saved = std::path::PathBuf::from(info["saved_to"].as_str().unwrap());
    assert!(saved.starts_with(f.folder.join("evidence")) && saved.exists(), "{info}");
    // A saved screenshot can be read back as an image.
    let rel = saved.strip_prefix(&f.folder).unwrap().to_string_lossy().into_owned();
    let back = tool(&f, "read_project_file", json!({"project_id": f.pid, "path": rel}));
    assert_eq!(back["content"][1]["type"], "image");
    // From a project file, not saved.
    let r = tool(&f, "screenshot_output", json!({"project_id": f.pid, "file": "scans/nmap.txt", "save": false}));
    assert_eq!(r["content"][0]["type"], "image", "{r}");
    assert!(text(&r, 1).find("saved_to").is_none());
}

#[test]
fn server_is_read_only() {
    let f = setup();
    // The server's connection refuses writes even if a tool tried one.
    let root = f.folder.parent().unwrap().parent().unwrap();
    let c = rustabars::mcp::open_read_only(&Paths::under(root).db_file()).unwrap();
    assert!(c.execute("DELETE FROM projects", []).is_err());
}

#[test]
fn screenshots_and_files_download_by_link() {
    let f = setup();
    let host = format!("127.0.0.1:{}", f.server.port);
    let r = tool(&f, "screenshot_output", json!({"execution_id": f.exec, "grep": "signing", "name": "smb-signing-dc01"}));
    let info: Value = serde_json::from_str(&text(&r, 1)).unwrap();
    assert!(info["saved_to"].as_str().unwrap().contains("/evidence/smb-signing-dc01-"), "{info}");
    let url = info["download"]["download_url"].as_str().unwrap();
    assert!(url.starts_with(&format!("http://{host}/files/")), "{url}");
    let (code, png) = download(url, &host);
    assert_eq!(code, 200);
    assert_eq!(png, std::fs::read(info["saved_to"].as_str().unwrap()).unwrap());

    let link: Value = serde_json::from_str(&text(&tool(&f, "get_file_link", json!({"project_id": f.pid, "path": "scans/nmap.txt"})), 0)).unwrap();
    let (code, body) = download(link["download_url"].as_str().unwrap(), &host);
    assert_eq!((code, String::from_utf8(body).unwrap().contains("445/tcp open")), (200, true));
    assert_eq!(tool(&f, "get_file_link", json!({"project_id": f.pid, "path": "../../data/rustabars.db"}))["isError"], true);

    // Unknown keys and other methods get nothing.
    assert_eq!(http_path(f.server.port, "GET", "/files/deadbeef/x.png", &host, None, None, "").0, 404);
    let path = format!("/{}", url.splitn(4, '/').nth(3).unwrap());
    assert_eq!(http_path(f.server.port, "POST", &path, &host, None, None, "").0, 405);
    // A download link from a remote Host still needs a local Host when LAN access is off.
    assert_eq!(http_path(f.server.port, "GET", &path, "192.168.1.50:1", None, None, "").0, 403);
}

#[test]
fn lan_mode_accepts_other_hosts_with_token() {
    let f = setup_with(true);
    let port = f.server.port;
    let lan = format!("192.168.1.50:{port}");
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    assert_eq!(http(port, "POST", &lan, Some(TOKEN), None, ping).0, 200);
    assert_eq!(http(port, "POST", &lan, None, None, ping).0, 401);
    assert_eq!(http(port, "POST", &lan, Some(TOKEN), Some(&format!("http://{lan}")), ping).0, 200);
    assert_eq!(http(port, "POST", &lan, Some(TOKEN), Some("https://evil.example"), ping).0, 403);
    // Links point back at the address the client used.
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": "get_file_link", "arguments": {"project_id": f.pid, "path": "scans/nmap.txt"}}}).to_string();
    let (code, out) = http(port, "POST", &lan, Some(TOKEN), None, &body);
    assert_eq!(code, 200);
    let r: Value = serde_json::from_str(&out).unwrap();
    let link: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let url = link["download_url"].as_str().unwrap();
    assert!(url.starts_with(&format!("http://{lan}/files/")), "{url}");
    assert_eq!(download(url, &lan).0, 200);
}
