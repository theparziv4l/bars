//! Project screen (`Nav::Project`). Owned by Task 29.
//!
//! Port of `ProjectDetail.jsx` minus sync, collaborators and claims: header with inline
//! rename, tabs Checklist / Flows / Assets / Variables, the checklist tab with the Execute
//! modal, import modal, delete dialogs and the output modal, and the embedded panels of
//! other tasks (assets, variables, AD domains, output viewer).
//!
//! The project, its groups, flows and batch progress are loaded on a blocking task with its
//! own connection and cached in `State`; they are reloaded whenever `cx.generation` changes.
//! Single-row writes (rename, delete, start a run) go straight through the UI connection.
//! F30: Escape closes every modal and the rename box.

use super::bulk_delete::{BulkDelete, BulkKind};
use super::hosts::AssetsState;
use super::{AppCtx, Nav, ad_domains, flow_run, hosts, output, variables, widgets};
use anyhow::Result;
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Size, StripBuilder};
use rusqlite::Connection;
use rustabars::checklists::{self, CompletionStats, ItemView};
use rustabars::exec::run::ExecRequest;
use rustabars::flows::engine::FlowStart;
use rustabars::hosts::{self as hosts_lib, HostFilter, HostRow};
use rustabars::model::{ChecklistGroup, ChecklistItem, ExecStatus, Flow, Project};
use rustabars::{ad_domains as ad_lib, flows, projects, script_scanner};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

const SUCCESS: Color32 = Color32::from_rgb(16, 185, 129);
const DANGER: Color32 = Color32::from_rgb(239, 68, 68);
const WARN: Color32 = Color32::from_rgb(245, 158, 11);
const INFO: Color32 = Color32::from_rgb(59, 130, 246);
const ORANGE: Color32 = Color32::from_rgb(251, 146, 60);
const PURPLE: Color32 = Color32::from_rgb(192, 132, 252);
const GRAY: Color32 = Color32::from_rgb(156, 163, 175);

const HOST_ROW_H: f32 = 24.0;

// ------------------------------------------------------------------ data

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Tab {
    #[default]
    Checklist,
    Flows,
    Assets,
    Variables,
}

impl Tab {
    /// The one-shot `cx.open_tab` hint.
    fn from_hint(h: &str) -> Option<Tab> {
        match h {
            "checklist" => Some(Tab::Checklist),
            "flows" => Some(Tab::Flows),
            "assets" => Some(Tab::Assets),
            "variables" => Some(Tab::Variables),
            _ => None,
        }
    }
}

struct GroupData {
    group: ChecklistGroup,
    items: Vec<ItemView>,
    domain: Option<String>,
    stats: CompletionStats,
}

struct FlowCard {
    flow: Flow,
    domain: Option<String>,
    steps: usize,
    /// Id of the newest run of this flow.
    latest_run: Option<String>,
}

/// Progress of the newest batch run of one item (the badge `completed/total`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct BatchInfo {
    parent_id: i64,
    running: bool,
    completed: i64,
    success: i64,
    total: i64,
}

struct Data {
    project: Project,
    progress: f64,
    groups: Vec<GroupData>,
    flows: Vec<FlowCard>,
    batch: HashMap<i64, BatchInfo>,
}

fn load(c: &Connection, pid: i64) -> Result<Data> {
    let summary = projects::summary(c, pid)?;
    let mut groups = Vec::new();
    for (group, items) in checklists::list_groups(c, Some(pid))? {
        let domain = checklists::ad_domain_name(c, group.ad_domain_id)?;
        let stats = checklists::completion_stats(&items);
        groups.push(GroupData { group, items, domain, stats });
    }
    let mut cards = Vec::new();
    for flow in flows::list(c, Some(pid))? {
        let domain = flows::ad_domain_name(c, &flow)?;
        let steps = flows::get(c, flow.id).map_or(0, |f| f.steps.len());
        let latest_run = flows::engine::list_runs(c, flow.id)?.first().map(|r| r.id.clone());
        cards.push(FlowCard { flow, domain, steps, latest_run });
    }
    Ok(Data { project: summary.project, progress: summary.progress, groups, flows: cards, batch: batch_progress(c, pid)? })
}

/// Newest batch parent of each item of the project, as long as no newer run (other than its
/// own children) exists. Children are the runs whose `variables_used.parent_execution_id` is
/// the parent; `completed` counts the ended ones, `success` those that completed.
fn batch_progress(c: &Connection, pid: i64) -> Result<HashMap<i64, BatchInfo>> {
    let mut st = c.prepare(
        "SELECT p.id, p.item_id, p.status,
                COALESCE(CAST(json_extract(p.variables_used, '$.target_count') AS INTEGER), 0),
                (SELECT COUNT(*) FROM executions k WHERE k.deleted_at IS NULL
                   AND json_extract(k.variables_used, '$.parent_execution_id') = p.id AND k.status NOT IN ('pending', 'running')),
                (SELECT COUNT(*) FROM executions k WHERE k.deleted_at IS NULL
                   AND json_extract(k.variables_used, '$.parent_execution_id') = p.id AND k.status = 'completed')
         FROM executions p
         JOIN checklist_items i ON i.id = p.item_id
         JOIN checklist_groups g ON g.id = i.group_id
         WHERE g.project_id = ?1 AND p.deleted_at IS NULL
           AND json_extract(p.variables_used, '$.is_batch_parent') = 1
           AND p.id = (SELECT MAX(q.id) FROM executions q WHERE q.item_id = p.item_id AND q.deleted_at IS NULL
                         AND json_extract(q.variables_used, '$.is_batch_parent') = 1)
           AND NOT EXISTS (SELECT 1 FROM executions n WHERE n.item_id = p.item_id AND n.deleted_at IS NULL AND n.id > p.id
                             AND COALESCE(json_extract(n.variables_used, '$.parent_execution_id'), 0) <> p.id)",
    )?;
    let rows = st.query_map([pid], |r| {
        let status: ExecStatus = r.get(2)?;
        Ok((
            r.get::<_, i64>(1)?,
            BatchInfo {
                parent_id: r.get(0)?,
                running: !status.is_terminal(),
                total: r.get(3)?,
                completed: r.get(4)?,
                success: r.get(5)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------------------------ pure helpers

/// The trimmed new name when it is worth saving: empty or unchanged is a no-op.
fn rename_value(current: &str, input: &str) -> Option<String> {
    let t = input.trim();
    (!t.is_empty() && t != current).then(|| t.to_string())
}

/// What the Stop button cancels: the batch parent while a batch runs (cancel-batch),
/// else the item's latest run.
fn stop_target(latest: Option<i64>, batch: Option<&BatchInfo>) -> Option<(i64, bool)> {
    match batch {
        Some(b) if b.running => Some((b.parent_id, true)),
        _ => latest.map(|id| (id, false)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum BatchTone {
    Blue,
    Green,
    Amber,
}

fn batch_tone(b: &BatchInfo) -> BatchTone {
    let all_done = b.completed >= b.total && b.total > 0;
    let has_fails = b.completed > b.success;
    if !b.running && all_done && !has_fails {
        BatchTone::Green
    } else if !b.running && has_fails {
        BatchTone::Amber
    } else {
        BatchTone::Blue
    }
}

fn speed_badge(profile: &str) -> Option<(&'static str, Color32)> {
    match profile {
        "" | "default" => None,
        "stealth" => Some(("Stealth", INFO)),
        _ => Some(("Fast", ORANGE)),
    }
}

/// `YYYY-MM-DD` of a stored timestamp.
fn date_part(ts: &str) -> &str {
    ts.get(..10).unwrap_or(ts)
}

/// Text of a variable value in an input box (a JS array shows comma-joined).
fn var_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(a) => a.iter().map(var_text).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

/// Variable that receives the chosen targets: the item's first variable whose key contains
/// "target" or "scope", else `target`.
fn target_var_key(item_vars: &Value) -> String {
    item_vars
        .as_object()
        .and_then(|m| m.keys().find(|k| k.contains("target") || k.contains("scope")))
        .cloned()
        .unwrap_or_else(|| "target".into())
}

/// A host of the Execute modal's picker (excluded hosts are never loaded).
#[derive(Debug, Clone, PartialEq)]
struct Pick {
    id: i64,
    display: String,
    ip: String,
    display_lc: String,
    ip_lc: String,
    domain: Option<String>,
    tags: Vec<String>,
}

impl Pick {
    fn new(id: i64, display: &str, ip: &str, domain: Option<&str>, tags: &[&str]) -> Self {
        Pick {
            id,
            display: display.into(),
            ip: ip.into(),
            display_lc: display.to_lowercase(),
            ip_lc: ip.to_lowercase(),
            domain: domain.map(String::from),
            tags: tags.iter().map(|t| t.to_string()).collect(),
        }
    }

    fn from_row(r: &HostRow) -> Self {
        let h = &r.host;
        let display = [&h.hostname, &h.fqdn, &h.ip_address]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Host #{}", h.id));
        let ip = h.ip_address.clone().unwrap_or_default();
        let domain = h.extra_data.get("domain").and_then(Value::as_str).filter(|d| !d.is_empty());
        let tags: Vec<&str> = h.tags.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        Pick::new(h.id, &display, &ip, domain, &tags)
    }

    /// The value written into the target variable: the ip, else the display name.
    fn target(&self) -> &str {
        if self.ip.is_empty() { &self.display } else { &self.ip }
    }
}

fn has_any_tag(p: &Pick, tags: &[String]) -> bool {
    p.tags.iter().any(|t| tags.contains(t))
}

/// Hosts the picker shows: tag filter (any selected tag), then domain filter, then the search
/// over display name and ip. Excluded hosts are not in `hosts` at all.
/// Returns indices into `hosts`.
fn shown_hosts(hosts: &[Pick], tags: &[String], domain: &str, search: &str) -> Vec<usize> {
    let q = search.to_lowercase();
    (0..hosts.len())
        .filter(|&i| {
            let h = &hosts[i];
            (tags.is_empty() || has_any_tag(h, tags))
                && (domain.is_empty() || h.domain.as_deref() == Some(domain))
                && (h.display_lc.contains(&q) || h.ip_lc.contains(&q))
        })
        .collect()
}

/// Cached result of `shown_hosts`, recomputed only when the filter inputs change.
#[derive(Default)]
struct HostView {
    key: Option<(Vec<String>, String, String)>,
    /// Hosts passing the tag and domain filters (the "Target Hosts (n)" count).
    list_len: usize,
    /// Those that also match the search.
    shown: Vec<usize>,
}

impl HostView {
    fn update(&mut self, hosts: &[Pick], tags: &[String], domain: &str, search: &str) {
        let key = (tags.to_vec(), domain.to_string(), search.to_string());
        if self.key.as_ref() == Some(&key) {
            return;
        }
        self.list_len = shown_hosts(hosts, tags, domain, "").len();
        self.shown = shown_hosts(hosts, tags, domain, search);
        self.key = Some(key);
    }
}

/// Sorted distinct tags and domains of the picker's hosts.
fn tag_and_domain_sets(hosts: &[Pick]) -> (Vec<String>, Vec<String>) {
    let tags: std::collections::BTreeSet<_> = hosts.iter().flat_map(|h| h.tags.iter().cloned()).collect();
    let domains: std::collections::BTreeSet<_> = hosts.iter().filter_map(|h| h.domain.clone()).collect();
    (tags.into_iter().collect(), domains.into_iter().collect())
}

fn match_count(hosts: &[Pick], tags: &[String]) -> usize {
    if tags.is_empty() { 0 } else { hosts.iter().filter(|h| has_any_tag(h, tags)).count() }
}

fn tag_hint(matching: usize, tags: usize) -> String {
    if tags == 0 {
        "Select tags to target hosts. Targets will be resolved at run time.".into()
    } else {
        format!(
            "{matching} host{} match selected tag{}. Targets resolved at run time.",
            if matching == 1 { "" } else { "s" },
            if tags == 1 { "" } else { "s" }
        )
    }
}

fn get_tags(vars: &Map<String, Value>) -> Vec<String> {
    vars.get("target_filter_tags").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
}

fn set_tags(vars: &mut Map<String, Value>, tags: Vec<String>) {
    vars.insert("target_filter_tags".into(), Value::Array(tags.into_iter().map(Value::String).collect()));
}

/// Targets of the selected hosts, in picker order.
fn target_values(hosts: &[Pick], selected: &[i64]) -> Vec<Value> {
    hosts.iter().filter(|h| selected.contains(&h.id)).map(|h| Value::String(h.target().into())).collect()
}

/// Writes the selected hosts' targets into the target variable.
fn inject_target(vars: &mut Map<String, Value>, key: &str, hosts: &[Pick], selected: &[i64]) {
    vars.insert(key.into(), Value::Array(target_values(hosts, selected)));
}

/// Select All: adds the shown hosts to the selection.
fn select_shown(selected: &mut Vec<i64>, shown: &[i64]) {
    for id in shown {
        if !selected.contains(id) {
            selected.push(*id);
        }
    }
}

/// Clear: removes only the shown hosts from the selection.
fn clear_shown(selected: &mut Vec<i64>, shown: &[i64]) {
    selected.retain(|id| !shown.contains(id));
}

/// A modified command is sent as override only when it differs from the template.
fn command_override(temp: &str, template: &str) -> Option<String> {
    (!temp.is_empty() && temp != template).then(|| temp.to_string())
}

/// The run the Execute button starts. Exactly one selected host links the run to it.
fn build_request(item_id: i64, vars: &Map<String, Value>, selected: &[i64], temp: &str, template: &str) -> ExecRequest {
    ExecRequest {
        item_id,
        host_id: if let [only] = selected { Some(*only) } else { None },
        variables: vars.clone(),
        stdin: None,
        flow_execution_id: None,
        flow_step_index: None,
        timeout_override: None,
        command_override: command_override(temp, template),
    }
}

/// Quick Run: no host, the item's own default variables.
fn quick_request(item: &ChecklistItem) -> ExecRequest {
    ExecRequest {
        item_id: item.id,
        host_id: None,
        variables: item.variables.as_object().cloned().unwrap_or_default(),
        stdin: None,
        flow_execution_id: None,
        flow_step_index: None,
        timeout_override: None,
        command_override: None,
    }
}

/// Run All: every selected item, no host, no variables.
fn bulk_requests(ids: &[i64]) -> Vec<ExecRequest> {
    ids.iter()
        .map(|&item_id| ExecRequest {
            item_id,
            host_id: None,
            variables: Map::new(),
            stdin: None,
            flow_execution_id: None,
            flow_step_index: None,
            timeout_override: None,
            command_override: None,
        })
        .collect()
}

// ------------------------------------------------------------------ state

struct Rename {
    buf: String,
    focused: bool,
}

/// The Execute Task modal.
struct ExecModal {
    item: ChecklistItem,
    vars: Map<String, Value>,
    selected: Vec<i64>,
    editing_cmd: bool,
    temp_cmd: String,
    vars_open: bool,
    search: String,
    domain: String,
    /// None while loading.
    hosts: Option<Vec<Pick>>,
    rx: Option<mpsc::Receiver<Result<Vec<Pick>>>>,
    /// Derived from `hosts` when they arrive.
    tags_all: Vec<String>,
    domains: Vec<String>,
    view: HostView,
}

impl ExecModal {
    fn new(item: &ChecklistItem) -> Self {
        let mut vars = item.variables.as_object().cloned().unwrap_or_default();
        let tags: Vec<String> = item.target_filter.get("tags").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
        if !tags.is_empty() {
            set_tags(&mut vars, tags);
        }
        ExecModal {
            temp_cmd: item.command_template.clone(),
            item: item.clone(),
            vars,
            selected: Vec::new(),
            editing_cmd: false,
            vars_open: false,
            search: String::new(),
            domain: String::new(),
            hosts: None,
            rx: None,
            tags_all: Vec::new(),
            domains: Vec::new(),
            view: HostView::default(),
        }
    }
}

struct DeleteDlg {
    group: bool,
    id: i64,
    name: String,
}

struct Template {
    id: i64,
    name: String,
    description: String,
    /// Item count (checklists only).
    items: Option<usize>,
}

struct ImportModal {
    flows: bool,
    templates: Vec<Template>,
    selected: Vec<i64>,
    domains: Vec<(i64, String)>,
    domain: Option<i64>,
}

struct OutModal {
    exec_id: i64,
    title: String,
}

#[derive(Default)]
pub struct State {
    pid: Option<i64>,
    /// Generation the cached data was requested at.
    loaded_gen: Option<u64>,
    /// Generation of the data in `data` (for the scroll-to-group hint).
    data_gen: u64,
    reload: bool,
    data: Option<Data>,
    failed: bool,
    rx: Option<mpsc::Receiver<Result<Data>>>,
    tab: Tab,
    rename: Option<Rename>,
    collapsed: HashSet<i64>,
    selected: Vec<i64>,
    /// (group id, generation it was requested at).
    scroll_to: Option<(i64, u64)>,
    /// Checklist filter: words to find, and which last-run status to show.
    query: String,
    status_filter: StatusFilter,
    exec: Option<ExecModal>,
    delete: Option<DeleteDlg>,
    flow_delete: Option<i64>,
    import: Option<ImportModal>,
    bulk: Option<(BulkDelete, bool)>,
    out: Option<OutModal>,
    bulk_runs: Vec<mpsc::Receiver<Result<usize>>>,
    scan_rx: Option<mpsc::Receiver<Result<script_scanner::ScanResult>>>,
    flow_run: Option<FlowRunModal>,
    flow_starts: Vec<mpsc::Receiver<Result<String>>>,
    /// Frame this screen was last drawn in; a gap means another screen was shown meanwhile.
    seen_frame: Option<u64>,
    variables: variables::State,
    ad: ad_domains::State,
    assets: AssetsState,
    output: output::State,
}

impl State {
    /// A different project: forget everything specific to the old one. Sub-panels reset
    /// themselves on their own; the assets filters stay per project.
    fn reset(&mut self, pid: i64) {
        self.pid = Some(pid);
        self.loaded_gen = None;
        self.reload = false;
        self.data = None;
        self.failed = false;
        self.rx = None;
        self.tab = Tab::Checklist;
        self.rename = None;
        self.collapsed.clear();
        self.selected.clear();
        self.scroll_to = None;
        self.query.clear();
        self.status_filter = StatusFilter::All;
        self.exec = None;
        self.delete = None;
        self.flow_delete = None;
        self.flow_run = None;
        self.import = None;
        self.bulk = None;
        self.out = None;
    }
}

// ------------------------------------------------------------------ screen

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::Project(pid) = cx.nav else { return };
    let ctx = ui.ctx().clone();
    // Coming back to the page (even to the same project) is a fresh mount: reload, reset
    // the selection, tab and modals.
    let frame = ctx.cumulative_frame_nr();
    let remounted = widgets::remounted(st.seen_frame, frame);
    st.seen_frame = Some(frame);
    if st.pid != Some(pid) || remounted {
        st.reset(pid);
    }
    if let Some(tab) = cx.open_tab.take().and_then(Tab::from_hint) {
        st.tab = tab;
        st.reload |= tab == Tab::Flows;
    }
    poll_bulk_runs(st, cx);
    poll_scan(st, cx);
    poll_flow_starts(st, cx);
    refresh(st, cx, &ctx, pid);

    if st.data.is_none() {
        if ui.button("< Back").on_hover_text("Back to the dashboard").clicked() {
            cx.nav = Nav::Dashboard;
        }
        if st.failed {
            ui.label("Project not found.");
        } else {
            ui.spinner();
        }
        return;
    }

    header(st, cx, ui, pid);
    ui.separator();
    match st.tab {
        Tab::Checklist => checklist_tab(st, cx, ui, &ctx, pid),
        Tab::Flows => flows_tab(st, cx, ui, &ctx, pid),
        // The assets panel lays out its own table; no outer scroll area.
        Tab::Assets => hosts::show_assets(&mut st.assets, cx, ui, pid),
        Tab::Variables => {
            egui::ScrollArea::vertical().id_salt("project_variables_tab").auto_shrink([false, false]).show(ui, |ui| {
                ad_domains::show(&mut st.ad, cx, ui, pid);
                ui.add_space(12.0);
                variables::show(&mut st.variables, cx, ui, pid);
            });
        }
    }
    modals(st, cx, &ctx, pid);
}

/// Starts a reload when the bus saw anything, and takes a finished one.
fn refresh(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    if st.reload || st.loaded_gen != Some(cx.generation) {
        st.reload = false;
        st.loaded_gen = Some(cx.generation);
        let (tx, rx) = mpsc::channel();
        let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
        cx.rt.spawn_blocking(move || {
            let r = rustabars::db::open(&db_file).and_then(|c| load(&c, pid));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        // A newer request replaces the old receiver; its result is dropped.
        st.rx = Some(rx);
    }
    let Some(rx) = &st.rx else { return };
    match rx.try_recv() {
        Ok(Ok(d)) => {
            // Deleted items must not stay selected (Run All would send them).
            st.selected.retain(|&id| find_item(&d, id).is_some());
            st.data = Some(d);
            st.data_gen = st.loaded_gen.unwrap_or(0);
            st.failed = false;
            st.rx = None;
        }
        Ok(Err(e)) => {
            cx.toasts.push(format!("Failed to load project: {e:#}"));
            st.failed = st.data.is_none();
            st.rx = None;
        }
        Err(mpsc::TryRecvError::Empty) => {}
        Err(mpsc::TryRecvError::Disconnected) => st.rx = None,
    }
}

fn poll_bulk_runs(st: &mut State, cx: &mut AppCtx) {
    st.bulk_runs.retain(|rx| match rx.try_recv() {
        Ok(Err(e)) => {
            cx.toasts.push(format!("Failed to start bulk execution: {e:#}"));
            false
        }
        Ok(Ok(_)) | Err(mpsc::TryRecvError::Disconnected) => false,
        Err(mpsc::TryRecvError::Empty) => true,
    });
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new().fill(color.gamma_multiply(0.18)).corner_radius(8.0).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
        ui.label(RichText::new(text).small().color(color));
    });
}

fn header(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, pid: i64) {
    let Some(data) = &st.data else { return };
    let (name, description) = (data.project.name.clone(), data.project.description.clone().unwrap_or_default());
    let mut commit: Option<String> = None;
    ui.horizontal(|ui| {
        if ui.button("< Back").on_hover_text("Back to the dashboard").clicked() {
            cx.nav = Nav::Dashboard;
        }
        // Tabs first (right to left), so a long name truncates instead of running under them.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Right to left: the last tab is added first.
            for (tab, label) in [(Tab::Variables, "Variables"), (Tab::Assets, "Assets"), (Tab::Flows, "Flows"), (Tab::Checklist, "Checklist")] {
                if ui.selectable_label(st.tab == tab, label).clicked() {
                    st.tab = tab;
                    // The Flows tab refetches the flows when opened.
                    st.reload |= tab == Tab::Flows;
                }
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.vertical(|ui| {
                    match &mut st.rename {
                        Some(r) => {
                            let edit = ui.add(egui::TextEdit::singleline(&mut r.buf).font(egui::TextStyle::Heading).char_limit(255).desired_width(ui.available_width().min(360.0)));
                            if !r.focused {
                                r.focused = true;
                                edit.request_focus();
                            }
                            if edit.lost_focus() {
                                let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                if !escaped {
                                    commit = Some(r.buf.clone());
                                }
                                st.rename = None;
                            }
                        }
                        None => {
                            let title = ui.add(egui::Label::new(RichText::new(&name).heading().strong()).truncate().sense(egui::Sense::click()));
                            if title.on_hover_text("Click to rename").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                st.rename = Some(Rename { buf: name.clone(), focused: false });
                            }
                        }
                    }
                    if !description.is_empty() {
                        ui.add(egui::Label::new(RichText::new(&description).weak()).truncate());
                    }
                });
            });
        });
    });
    if let Some(input) = commit
        && let Some(new_name) = rename_value(&name, &input)
        && cx.report(projects::rename(&cx.conn, pid, &new_name)).is_some()
    {
        cx.info("Project renamed");
        cx.generation += 1;
    }
}

// ------------------------------------------------------------------ checklist tab

enum Act {
    Toggle(i64),
    ToggleGroup(i64),
    QuickRun(i64),
    Configure(i64),
    Output(i64),
    Stop(i64, bool),
    DeleteItem(i64),
    DeleteGroup(i64),
    Generate,
    Import(bool),
    BulkDelete(bool),
    RunAll,
    ClearSelection,
    GoToGroup(i64),
}

/// Last-run status filter of the checklist panel.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum StatusFilter {
    #[default]
    All,
    NotStarted,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl StatusFilter {
    const ALL: [StatusFilter; 6] = [Self::All, Self::NotStarted, Self::Running, Self::Completed, Self::Failed, Self::Cancelled];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All statuses",
            Self::NotStarted => "Not started",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed => "Failed / timeout",
            Self::Cancelled => "Cancelled",
        }
    }

    fn matches(self, s: Option<ExecStatus>) -> bool {
        match self {
            Self::All => true,
            Self::NotStarted => s.is_none(),
            Self::Running => matches!(s, Some(ExecStatus::Pending | ExecStatus::Running)),
            Self::Completed => s == Some(ExecStatus::Completed),
            Self::Failed => matches!(s, Some(ExecStatus::Failed | ExecStatus::Timeout)),
            Self::Cancelled => s == Some(ExecStatus::Cancelled),
        }
    }
}

/// Lowercased search words of the filter box.
fn query_words(q: &str) -> Vec<String> {
    q.split_whitespace().map(str::to_lowercase).collect()
}

/// An item passes the filter when its status matches and every word is found (any case) in the
/// group name or the item's name, description or command.
fn item_matches(group: &str, v: &ItemView, words: &[String], status: StatusFilter) -> bool {
    if !status.matches(v.last_status) {
        return false;
    }
    if words.is_empty() {
        return true;
    }
    let hay = format!("{group}\n{}\n{}\n{}", v.item.name, v.item.description.as_deref().unwrap_or(""), v.item.command_template).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

fn checklist_tab(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, ctx: &egui::Context, pid: i64) {
    let Some(data) = st.data.take() else { return };
    let mut acts: Vec<Act> = Vec::new();
    // Two columns when there is room; a narrow window or large text stacks progress on top.
    let w = ui.available_width();
    if w >= 640.0 {
        let side = (w * 0.35).clamp(220.0, 300.0);
        StripBuilder::new(ui).size(Size::remainder()).size(Size::exact(side)).horizontal(|mut strip| {
            strip.cell(|ui| groups_panel(st, ui, &data, &mut acts));
            strip.cell(|ui| side_panel(st, ui, &data, &mut acts));
        });
    } else {
        selection_bar(st, ui, &mut acts);
        egui::CollapsingHeader::new("Progress").id_salt("project_progress_narrow").show(ui, |ui| progress_card(ui, &data, 200.0, &mut acts));
        groups_panel(st, ui, &data, &mut acts);
    }
    st.data = Some(data);
    for act in acts {
        apply(st, cx, ctx, pid, act);
    }
}

fn groups_panel(st: &mut State, ui: &mut egui::Ui, data: &Data, acts: &mut Vec<Act>) {
    ui.heading("Checklists");
    ui.horizontal(|ui| {
        if ui.button("Generate Service Scans").on_hover_text("Create NSE script scan items per service type (targets from host tags)").clicked() {
            acts.push(Act::Generate);
        }
        if ui.button("Import").clicked() {
            acts.push(Act::Import(false));
        }
        if ui.button("Delete...").clicked() {
            acts.push(Act::BulkDelete(false));
        }
    });
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut st.query).hint_text("Search name, description, command\u{2026}").desired_width(260.0));
        egui::ComboBox::from_id_salt("checklist_status_filter").selected_text(st.status_filter.label()).show_ui(ui, |ui| {
            for f in StatusFilter::ALL {
                ui.selectable_value(&mut st.status_filter, f, f.label());
            }
        });
        if (!st.query.is_empty() || st.status_filter != StatusFilter::All) && ui.small_button("Clear").clicked() {
            st.query.clear();
            st.status_filter = StatusFilter::All;
        }
    });
    let words = query_words(&st.query);
    let filtering = !words.is_empty() || st.status_filter != StatusFilter::All;
    ui.add_space(4.0);
    egui::ScrollArea::vertical().id_salt("project_groups").auto_shrink([false, false]).show(ui, |ui| {
        if data.groups.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(16.0);
                    ui.label("No checklist groups yet");
                    ui.weak("Create a group or import from library to get started.");
                    ui.add_space(16.0);
                });
            });
        }
        let mut shown = 0;
        for g in &data.groups {
            let items: Vec<&ItemView> = g.items.iter().filter(|v| item_matches(&g.group.name, v, &words, st.status_filter)).collect();
            if filtering && items.is_empty() {
                continue;
            }
            shown += 1;
            let scroll = match st.scroll_to {
                Some((id, _)) if id == g.group.id => {
                    st.scroll_to = None;
                    true
                }
                _ => false,
            };
            // While filtering every group with a match is open, so matches are not hidden.
            let expanded = filtering || !st.collapsed.contains(&g.group.id);
            group_card(ui, g, &items, expanded, &st.selected, &data.batch, scroll, acts);
            ui.add_space(6.0);
        }
        if filtering && shown == 0 {
            ui.weak("No items match the filter.");
        }
        // A requested group that is not in freshly loaded data is gone: forget the hint.
        if st.scroll_to.is_some_and(|(_, gen_req)| st.data_gen >= gen_req) {
            st.scroll_to = None;
        }
    });
}

fn side_panel(st: &State, ui: &mut egui::Ui, data: &Data, acts: &mut Vec<Act>) {
    ui.add_space(4.0);
    selection_bar(st, ui, acts);
    // Frame margins and the Overall row take about 70px; the group list scrolls in the rest.
    let max_h = (ui.available_height() - 70.0).max(80.0);
    progress_card(ui, data, max_h, acts);
}

/// "N Selected" with Run All / Cancel, while items are selected.
fn selection_bar(st: &State, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
    if !st.selected.is_empty() {
        egui::Frame::new().fill(INFO.gamma_multiply(0.5)).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} Selected", st.selected.len())).strong());
                if ui.button("Run All").clicked() {
                    acts.push(Act::RunAll);
                }
                if ui.button("Cancel").clicked() {
                    acts.push(Act::ClearSelection);
                }
            });
        });
        ui.add_space(6.0);
    }
}

/// `max_h` caps the group list; past it the list scrolls.
fn progress_card(ui: &mut egui::Ui, data: &Data, max_h: f32, acts: &mut Vec<Act>) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Progress").strong());
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.weak("Overall");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(format!("{}%", data.progress.round())));
        });
        ui.add(egui::ProgressBar::new((data.progress / 100.0).clamp(0.0, 1.0) as f32).desired_height(8.0));
        egui::ScrollArea::vertical().id_salt("progress_groups").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            for g in &data.groups {
                ui.add_space(4.0);
                let row = ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        // Percentage first, so a long name truncates instead of pushing it out.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("{}%", g.stats.percentage)).small());
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(&g.group.name).small().weak()).truncate().selectable(false));
                            });
                        });
                    });
                    ui.add(egui::ProgressBar::new((g.stats.percentage / 100.0).clamp(0.0, 1.0) as f32).desired_height(4.0));
                });
                let row = row.response.interact(egui::Sense::click());
                if row.hovered() {
                    ui.painter().rect_stroke(row.rect.expand(2.0), 4.0, ui.visuals().widgets.hovered.bg_stroke, egui::StrokeKind::Outside);
                }
                if row.on_hover_text("Go to this group").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    acts.push(Act::GoToGroup(g.group.id));
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn group_card(ui: &mut egui::Ui, g: &GroupData, items: &[&ItemView], expanded: bool, selected: &[i64], batch: &HashMap<i64, BatchInfo>, scroll: bool, acts: &mut Vec<Act>) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if scroll {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        ui.horizontal(|ui| {
            let (_, arrow) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
            egui::collapsing_header::paint_default_icon(ui, if expanded { 1.0 } else { 0.0 }, &arrow);
            let mut toggle = arrow.clicked();
            // Right side first, so a long name truncates instead of pushing the row wider.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Delete").on_hover_text("Delete Group").clicked() {
                    acts.push(Act::DeleteGroup(g.group.id));
                }
                ui.add(egui::ProgressBar::new((g.stats.percentage / 100.0).clamp(0.0, 1.0) as f32).desired_width(96.0).desired_height(6.0));
                chip(ui, &format!("{}/{}", g.stats.completed, g.stats.total), INFO);
                if let Some((label, color)) = speed_badge(&g.group.speed_profile) {
                    chip(ui, label, color);
                }
                if let Some(d) = &g.domain {
                    chip(ui, d, PURPLE);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    toggle |= ui.add(egui::Label::new(RichText::new(&g.group.name).strong().size(15.0)).truncate().sense(egui::Sense::click())).clicked();
                });
            });
            if toggle {
                acts.push(Act::ToggleGroup(g.group.id));
            }
        });
        if expanded {
            ui.add_space(4.0);
            for v in items {
                item_row(ui, v, selected.contains(&v.item.id), batch.get(&v.item.id), acts);
            }
        }
    });
}

fn status_dot(ui: &mut egui::Ui, s: Option<ExecStatus>) {
    if s == Some(ExecStatus::Running) {
        ui.add(egui::Spinner::new().size(14.0));
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
    let c = rect.center();
    match s {
        Some(ExecStatus::Completed) => ui.painter().circle_filled(c, 6.0, SUCCESS),
        Some(ExecStatus::Failed) => ui.painter().circle_filled(c, 6.0, DANGER),
        _ => ui.painter().circle_stroke(c, 5.5, egui::Stroke::new(1.5, GRAY)),
    };
    resp.on_hover_text(s.map_or("Not run yet", |s| s.as_str()));
}

fn item_row(ui: &mut egui::Ui, v: &ItemView, selected: bool, batch: Option<&BatchInfo>, acts: &mut Vec<Act>) {
    let item = &v.item;
    let fill = if selected { INFO.gamma_multiply(0.15) } else { ui.visuals().faint_bg_color };
    egui::Frame::new().fill(fill).corner_radius(6.0).inner_margin(6.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let mut on = selected;
            if ui.checkbox(&mut on, "").changed() {
                acts.push(Act::Toggle(item.id));
            }
            status_dot(ui, v.last_status);
            // A narrow row (small window, large text) shows icons so the name keeps some room.
            let compact = ui.available_width() < 560.0;
            let label = |text: &'static str, icon: &'static str| if compact { icon } else { text };
            // Actions first (right to left), so the name gets what is left and truncates
            // instead of running under the buttons at any text size.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let running = batch.is_some_and(|b| b.running) || matches!(v.last_status, Some(ExecStatus::Running | ExecStatus::Pending));
                if running {
                    let batch_running = batch.is_some_and(|b| b.running);
                    if let Some((id, is_batch)) = stop_target(v.last_execution_id, batch) {
                        let stop = egui::Button::new(RichText::new("Stop").color(Color32::WHITE)).fill(DANGER).small();
                        if ui.add(stop).on_hover_text(if batch_running { "Kill All (Batch)" } else { "Stop Execution" }).clicked() {
                            acts.push(Act::Stop(id, is_batch));
                        }
                    }
                } else {
                    if ui.small_button(label("Delete", "\u{1F5D1}")).on_hover_text("Delete Item").clicked() {
                        acts.push(Act::DeleteItem(item.id));
                    }
                    if ui.small_button(label("Configure", "\u{2699}")).on_hover_text("Configure & Run").clicked() {
                        acts.push(Act::Configure(item.id));
                    }
                    if ui.small_button(label("Run", "\u{23F5}")).on_hover_text("Quick Run").clicked() {
                        acts.push(Act::QuickRun(item.id));
                    }
                }
                if ui.small_button(label("Output", "\u{2630}")).on_hover_text("View output").clicked() {
                    acts.push(Act::Output(item.id));
                }
                if let Some(b) = batch {
                    let color = match batch_tone(b) {
                        BatchTone::Blue => INFO,
                        BatchTone::Green => SUCCESS,
                        BatchTone::Amber => WARN,
                    };
                    let badge = egui::Frame::new().fill(color.gamma_multiply(0.18)).corner_radius(10.0).inner_margin(egui::Margin::symmetric(8, 1)).show(ui, |ui| {
                        ui.label(RichText::new(format!("{}/{}", b.completed, b.total)).monospace().small().strong().color(color));
                    });
                    badge.response.on_hover_text(format!("{} successful / {} completed / {} total", b.success, b.completed, b.total));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(RichText::new(&item.name).strong()).truncate());
                        if let Some(d) = item.description.as_deref().filter(|d| !d.is_empty()) {
                            ui.add(egui::Label::new(RichText::new(d.lines().next().unwrap_or("")).small().weak()).truncate());
                        }
                    });
                });
            });
        });
    });
    ui.add_space(2.0);
}

fn find_item(data: &Data, id: i64) -> Option<&ItemView> {
    data.groups.iter().flat_map(|g| &g.items).find(|v| v.item.id == id)
}

fn apply(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64, act: Act) {
    match act {
        Act::Toggle(id) => {
            if let Some(i) = st.selected.iter().position(|&x| x == id) {
                st.selected.remove(i);
            } else {
                st.selected.push(id);
            }
        }
        Act::ToggleGroup(id) => {
            if !st.collapsed.remove(&id) {
                st.collapsed.insert(id);
            }
        }
        Act::ClearSelection => st.selected.clear(),
        Act::GoToGroup(id) => {
            st.collapsed.remove(&id);
            // A group the filter hides never scrolls into view: drop the filter then.
            let words = query_words(&st.query);
            let hidden = st
                .data
                .as_ref()
                .and_then(|d| d.groups.iter().find(|g| g.group.id == id))
                .is_some_and(|g| !g.items.iter().any(|v| item_matches(&g.group.name, v, &words, st.status_filter)));
            if hidden {
                st.query.clear();
                st.status_filter = StatusFilter::All;
            }
            st.scroll_to = Some((id, st.data_gen));
        }
        Act::QuickRun(id) => {
            let Some(item) = st.data.as_ref().and_then(|d| find_item(d, id)).map(|v| v.item.clone()) else { return };
            if cx.report(cx.engine.start(quick_request(&item))).is_some() {
                cx.info(format!("Started: {}", item.name));
                st.selected.retain(|&x| x != id);
            }
        }
        Act::Configure(id) => {
            let Some(item) = st.data.as_ref().and_then(|d| find_item(d, id)).map(|v| v.item.clone()) else { return };
            let mut m = ExecModal::new(&item);
            let (tx, rx) = mpsc::channel();
            let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
            cx.rt.spawn_blocking(move || {
                let _ = tx.send(rustabars::db::open(&db_file).and_then(|c| load_picks(&c, pid)));
                ctx.request_repaint();
            });
            m.rx = Some(rx);
            st.exec = Some(m);
        }
        Act::Output(id) => {
            let Some(v) = st.data.as_ref().and_then(|d| find_item(d, id)) else { return };
            match v.last_execution_id {
                Some(exec_id) => st.out = Some(OutModal { exec_id, title: format!("Output: {}", v.item.name) }),
                None => cx.toasts.push("No execution record found".into()),
            }
        }
        Act::Stop(id, is_batch) => {
            let r = if is_batch { cx.engine.cancel_batch(id) } else { cx.engine.cancel(id) };
            if cx.report(r).is_some() {
                cx.info(if is_batch { "Batch execution killed" } else { "Execution stopped" });
            }
        }
        Act::DeleteItem(id) => {
            let Some(name) = st.data.as_ref().and_then(|d| find_item(d, id)).map(|v| v.item.name.clone()) else { return };
            st.delete = Some(DeleteDlg { group: false, id, name });
        }
        Act::DeleteGroup(id) => {
            let Some(name) = st.data.as_ref().and_then(|d| d.groups.iter().find(|g| g.group.id == id)).map(|g| g.group.name.clone()) else { return };
            st.delete = Some(DeleteDlg { group: true, id, name });
        }
        Act::Generate => generate_scans(st, cx, ctx, pid),
        Act::Import(flows) => open_import(st, cx, pid, flows),
        Act::BulkDelete(flows) => {
            let Some(data) = &st.data else { return };
            st.bulk = Some(if flows {
                (BulkDelete::new("Delete Flows", data.flows.iter().map(|f| f.flow.id).collect(), BulkKind::Flows), true)
            } else {
                (BulkDelete::new("Delete Checklist Groups / Items", data.groups.iter().map(|g| g.group.id).collect(), BulkKind::ChecklistGroups), false)
            });
        }
        Act::RunAll => run_all(st, cx, ctx),
    }
}

/// Generate Service Scans: runs the generator with its defaults (timing 4) on a blocking task
/// (it reads every host and service), then shows the checklist tab and scrolls to the
/// "Nmap Script Scan" group (see `poll_scan`).
fn generate_scans(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    st.tab = Tab::Checklist;
    if st.scan_rx.is_some() {
        return; // one generation at a time
    }
    let (tx, rx) = mpsc::channel();
    let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
    cx.rt.spawn_blocking(move || {
        let r = rustabars::db::open(&db_file).and_then(|c| script_scanner::generate_service_scans(&c, pid, &[], ""));
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    st.scan_rx = Some(rx);
}

fn poll_scan(st: &mut State, cx: &mut AppCtx) {
    let Some(rx) = &st.scan_rx else { return };
    let res = match rx.try_recv() {
        Ok(r) => r,
        Err(mpsc::TryRecvError::Empty) => return,
        Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("generation stopped unexpectedly")),
    };
    st.scan_rx = None;
    finish_scan(st, cx, res);
}

fn finish_scan(st: &mut State, cx: &mut AppCtx, res: Result<script_scanner::ScanResult>) {
    match res {
        Ok(res) => {
            cx.generation += 1;
            if res.group_id != 0 {
                st.scroll_to = Some((res.group_id, cx.generation));
            }
            let skipped = if res.skipped_services.is_empty() { String::new() } else { format!(" ({} services skipped)", res.skipped_services.len()) };
            cx.info(format!("Created {} Service Scan items{skipped}", res.item_ids.len()));
        }
        Err(e) => cx.toasts.push(format!("Failed to generate service scans: {e:#}")),
    }
}

/// Run All: starts every selected item on the engine (parallel). The call returns when all runs
/// ended, so it runs on the runtime and only a failure comes back, over a channel.
fn run_all(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let reqs = bulk_requests(&st.selected);
    let n = reqs.len();
    if n == 0 {
        return;
    }
    let (engine, ctx) = (cx.engine.clone(), ctx.clone());
    let (tx, rx) = mpsc::channel();
    cx.rt.spawn(async move {
        let _ = tx.send(engine.execute_bulk(reqs, false).await.map(|ids| ids.len()));
        ctx.request_repaint();
    });
    st.bulk_runs.push(rx);
    cx.info(format!("Started {n} tasks"));
    st.selected.clear();
}

fn load_picks(c: &Connection, pid: i64) -> Result<Vec<Pick>> {
    let f = HostFilter { excluded: Some(false), ..Default::default() };
    Ok(hosts_lib::list(c, pid, &f)?.0.iter().map(Pick::from_row).collect())
}

// ------------------------------------------------------------------ flows tab

fn flows_tab(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, ctx: &egui::Context, pid: i64) {
    let Some(data) = &st.data else { return };
    let mut acts: Vec<Act> = Vec::new();
    let mut nav: Option<Nav> = None;
    let mut delete: Option<i64> = None;
    let mut run: Option<i64> = None;
    ui.horizontal(|ui| {
        ui.heading("Project Flows");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Delete...").clicked() {
                acts.push(Act::BulkDelete(true));
            }
            if ui.button("Import").clicked() {
                acts.push(Act::Import(true));
            }
        });
    });
    ui.add_space(6.0);
    egui::ScrollArea::vertical().id_salt("project_flows").auto_shrink([false, false]).show(ui, |ui| {
        if data.flows.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    ui.label("No flows in this project");
                    ui.weak("Create a new flow or import a template.");
                    ui.add_space(24.0);
                });
            });
            return;
        }
        // As many columns of at least FLOW_CARD_W as fit; the cards share the width.
        let gap = ui.spacing().item_spacing.x;
        let cols = (((ui.available_width() + gap) / (FLOW_CARD_W + gap)).floor() as usize).max(1);
        for row in data.flows.chunks(cols) {
            ui.columns(cols, |cs| {
                for (c, f) in cs.iter_mut().zip(row) {
                    flow_card(c, f, &mut nav, &mut delete, &mut run);
                }
            });
            ui.add_space(gap);
        }
    });
    if let Some(n) = nav {
        cx.nav = n;
    }
    if let Some(id) = delete {
        st.flow_delete = Some(id);
    }
    if let Some(id) = run
        && let Some(name) = st.data.as_ref().and_then(|d| d.flows.iter().find(|f| f.flow.id == id)).map(|f| f.flow.name.clone())
    {
        open_flow_run(st, cx, ctx, pid, id, name);
    }
    for act in acts {
        apply(st, cx, ctx, pid, act);
    }
}

const FLOW_CARD_W: f32 = 300.0;

fn flow_card(ui: &mut egui::Ui, f: &FlowCard, nav: &mut Option<Nav>, delete: &mut Option<i64>, run: &mut Option<i64>) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // A truncated title shows the full name on hover.
        let title = ui.add(egui::Label::new(RichText::new(&f.flow.name).strong().size(15.0)).truncate().sense(egui::Sense::click()));
        if let Some(target) = open_flow_nav(f)
            && title.on_hover_text("Open the latest run").on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
        {
            *nav = Some(target);
        }
        let desc = f.flow.description.as_deref().filter(|d| !d.is_empty()).unwrap_or("No description");
        ui.add(egui::Label::new(RichText::new(desc).weak()).truncate());
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if let Some(d) = &f.domain {
                chip(ui, d, PURPLE);
            }
            ui.weak(format!("{} steps", f.steps));
            ui.weak(format!("Updated {}", date_part(&f.flow.updated_at)));
        });
        ui.horizontal(|ui| {
            let target = open_flow_nav(f);
            let open = ui.add_enabled(target.is_some(), egui::Button::new("Open").small());
            if let Some(target) = target {
                if open.on_hover_text("Open the latest run").clicked() {
                    *nav = Some(target);
                }
            } else {
                open.on_disabled_hover_text("No runs yet");
            }
            if ui.add(egui::Button::new(RichText::new("Run flow").color(SUCCESS)).small()).on_hover_text("Execute this flow").clicked() {
                *run = Some(f.flow.id);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Delete").on_hover_text("Delete Flow").clicked() {
                    *delete = Some(f.flow.id);
                }
            });
        });
    });
}

/// A flow with a run opens its latest run. One that never ran has nothing to open: the editor only
/// takes library templates, and the flow is started with "Run flow".
fn open_flow_nav(f: &FlowCard) -> Option<Nav> {
    f.latest_run.as_ref().map(|run| Nav::FlowRun(run.clone()))
}

// ------------------------------------------------------------------ run flow

/// A host of the Run Flow picker.
#[derive(Debug, Clone, PartialEq)]
struct FlowHost {
    id: i64,
    ip: String,
    hostname: String,
    tags: Vec<String>,
}

/// The Execute Flow modal (FlowViewer.jsx): host picker, manual targets, variables JSON.
struct FlowRunModal {
    flow_id: i64,
    name: String,
    /// None while loading.
    hosts: Option<Vec<FlowHost>>,
    rx: Option<mpsc::Receiver<Result<Vec<FlowHost>>>>,
    selected: Vec<i64>,
    manual: String,
    vars_text: String,
    /// A start without targets waits here for the user's yes (the warning text with it).
    confirm: Option<(FlowStart, String)>,
}

/// In-scope hosts of the project (excluded ones are never offered).
fn load_flow_hosts(c: &Connection, pid: i64) -> Result<Vec<FlowHost>> {
    let f = HostFilter { excluded: Some(false), ..Default::default() };
    let mut hosts: Vec<FlowHost> = hosts_lib::list(c, pid, &f)?
        .0
        .iter()
        .map(|r| FlowHost {
            id: r.host.id,
            ip: r.host.ip_address.clone().unwrap_or_default(),
            hostname: r.host.hostname.clone().unwrap_or_default(),
            tags: r.host.tags.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default(),
        })
        .collect();
    flow_run::sort_by_ip(&mut hosts, |h| h.ip.as_str());
    Ok(hosts)
}

fn open_flow_run(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64, flow_id: i64, name: String) {
    let (tx, rx) = mpsc::channel();
    let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
    cx.rt.spawn_blocking(move || {
        let _ = tx.send(rustabars::db::open(&db_file).and_then(|c| load_flow_hosts(&c, pid)));
        ctx.request_repaint();
    });
    st.flow_run = Some(FlowRunModal { flow_id, name, hosts: None, rx: Some(rx), selected: Vec::new(), manual: String::new(), vars_text: "{}".into(), confirm: None });
}

fn flow_run_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(m) = st.flow_run.as_mut() else { return };
    if let Some(rx) = &m.rx {
        match rx.try_recv() {
            Ok(Ok(h)) => {
                m.hosts = Some(h);
                m.rx = None;
            }
            Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                cx.toasts.push("Failed to load hosts".into());
                m.hosts = Some(Vec::new());
                m.rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    let max_h = (ctx.content_rect().height() * 0.6).max(240.0);
    let (mut close, mut start) = (false, false);
    let r = egui::Modal::new(egui::Id::unique("project_flow_run")).show(ctx, |ui| {
        ui.set_width(540.0);
        ui.horizontal(|ui| {
            ui.heading("Execute Flow");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("X").clicked();
            });
        });
        ui.weak(&m.name);
        egui::ScrollArea::vertical().id_salt("flow_run_body").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            match &m.hosts {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading hosts...");
                    });
                }
                Some(hosts) if !hosts.is_empty() => {
                    ui.label(RichText::new("Select Hosts").strong());
                    egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(6.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical().id_salt("flow_run_hosts").max_height(HOST_ROW_H * 6.0).auto_shrink([false, true]).show_rows(
                            ui,
                            HOST_ROW_H,
                            hosts.len(),
                            |ui, range| {
                                for h in &hosts[range] {
                                    ui.horizontal(|ui| {
                                        let mut on = m.selected.contains(&h.id);
                                        let label = if h.hostname.is_empty() { h.ip.clone() } else { format!("{} ({})", h.ip, h.hostname) };
                                        if ui.checkbox(&mut on, label).changed() {
                                            if on {
                                                m.selected.push(h.id);
                                            } else {
                                                m.selected.retain(|&x| x != h.id);
                                            }
                                        }
                                        for t in &h.tags {
                                            ui.label(RichText::new(t).small().weak());
                                        }
                                    });
                                }
                            },
                        );
                    });
                }
                Some(_) => {}
            }
            ui.add_space(8.0);
            ui.label(RichText::new("Manual Targets (one per line)").strong());
            ui.add(
                egui::TextEdit::multiline(&mut m.manual)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("10.10.10.1\n10.10.10.2\nexample.com")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(8.0);
            ui.label(RichText::new("Variables (JSON)").strong());
            ui.add(egui::TextEdit::multiline(&mut m.vars_text).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY));
        });
        ui.separator();
        ui.horizontal(|ui| {
            close |= ui.button("Cancel").clicked();
            start = ui.button(RichText::new("Execute").strong().color(SUCCESS)).clicked();
        });
    });
    let esc = widgets::modal_closed(ctx, &r);
    if start {
        // On any error the modal stays open so the input can be fixed.
        let hosts = m.hosts.as_deref().unwrap_or_default();
        let picker: Vec<(i64, &str)> = hosts.iter().map(|h| (h.id, h.ip.as_str())).collect();
        match flow_run::start_request(&picker, &m.selected, &m.manual, &m.vars_text) {
            Ok(req) => {
                let in_scope = hosts.iter().filter(|h| !h.ip.is_empty()).count();
                match flow_run::all_hosts_notice(&req, in_scope) {
                    Some(text) => m.confirm = Some((req, text)),
                    None => {
                        let flow_id = m.flow_id;
                        launch_flow(st, cx, ctx, flow_id, req);
                    }
                }
            }
            Err(e) => cx.toasts.push(e),
        }
    } else if close || esc {
        st.flow_run = None;
    }
    // The warning for a start without targets: nothing runs before the user says yes.
    if let Some(m) = st.flow_run.as_mut()
        && let Some((_, text)) = &m.confirm
    {
        match widgets::confirm(ctx, "project_flow_all_hosts", text) {
            Some(true) => {
                if let Some((req, _)) = m.confirm.take() {
                    let flow_id = m.flow_id;
                    launch_flow(st, cx, ctx, flow_id, req);
                }
            }
            Some(false) => m.confirm = None,
            None => {}
        }
    }
}

/// Starts the flow in the background; the result is polled by [`poll_flow_starts`].
fn launch_flow(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, flow_id: i64, req: FlowStart) {
    let (engine, ctx) = (cx.engine.clone(), ctx.clone());
    let (tx, rx) = mpsc::channel();
    cx.rt.spawn(async move {
        let _ = tx.send(flows::engine::start(&engine, flow_id, req).await);
        ctx.request_repaint();
    });
    st.flow_starts.push(rx);
    st.flow_run = None;
}

/// Takes finished flow starts: success opens the run, failure is a toast.
fn poll_flow_starts(st: &mut State, cx: &mut AppCtx) {
    let mut open: Option<String> = None;
    st.flow_starts.retain(|rx| match rx.try_recv() {
        Ok(Ok(id)) => {
            open = Some(id);
            false
        }
        Ok(Err(e)) => {
            cx.toasts.push(format!("Failed to start flow: {e:#}"));
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => false,
        Err(mpsc::TryRecvError::Empty) => true,
    });
    if let Some(id) = open {
        cx.info("Flow execution started");
        cx.nav = Nav::FlowRun(id);
    }
}

// ------------------------------------------------------------------ import

fn open_import(st: &mut State, cx: &mut AppCtx, pid: i64, flows_kind: bool) {
    let loaded = (|| -> Result<ImportModal> {
        let templates = if flows_kind {
            flows::list(&cx.conn, None)?
                .into_iter()
                .filter(|f| f.is_template)
                .map(|f| Template { id: f.id, name: f.name, description: f.description.unwrap_or_default(), items: None })
                .collect()
        } else {
            checklists::list_groups(&cx.conn, None)?
                .into_iter()
                .filter(|(g, _)| g.is_template && !g.is_trashed)
                .map(|(g, items)| Template { id: g.id, name: g.name, description: g.description.unwrap_or_default(), items: Some(items.len()) })
                .collect()
        };
        let domains = ad_lib::list(&cx.conn, pid)?.into_iter().map(|d| (d.id, d.name)).collect();
        Ok(ImportModal { flows: flows_kind, templates, selected: Vec::new(), domains, domain: None })
    })();
    match loaded {
        Ok(m) => st.import = Some(m),
        Err(e) => cx.toasts.push(format!("Failed to load templates: {e:#}")),
    }
}

/// Copies library templates into the project. Checklists are all or nothing; flows are copied
/// one by one (each copy is atomic) and the first failure stops the rest.
fn import_templates(c: &Connection, pid: i64, flows_kind: bool, ids: &[i64], domain: Option<i64>) -> Result<usize> {
    if flows_kind {
        for &id in ids {
            flows::clone_into_project(c, id, pid, domain)?;
        }
    } else {
        checklists::import_templates(c, pid, ids, domain)?;
    }
    Ok(ids.len())
}

// ------------------------------------------------------------------ modals

fn modals(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    exec_modal(st, cx, ctx);
    flow_run_modal(st, cx, ctx);
    import_modal(st, cx, ctx, pid);
    delete_dialog(st, cx, ctx);
    output_modal(st, cx, ctx);

    if let Some(id) = st.flow_delete
        && let Some(yes) = widgets::confirm(ctx, "project_flow_delete", "Are you sure you want to delete this flow?")
    {
        st.flow_delete = None;
        if yes && cx.report(flows::delete(&cx.conn, id)).is_some() {
            cx.info("Flow deleted");
            cx.generation += 1;
        }
    }
    if let Some((bd, _)) = &mut st.bulk
        && bd.show(cx, ctx).is_some()
    {
        st.bulk = None;
    }
}

fn exec_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(m) = st.exec.as_mut() else { return };
    if let Some(rx) = &m.rx {
        match rx.try_recv() {
            Ok(Ok(h)) => {
                (m.tags_all, m.domains) = tag_and_domain_sets(&h);
                m.view = HostView::default();
                m.hosts = Some(h);
                m.rx = None;
            }
            Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                cx.toasts.push("Failed to load hosts for target selection".into());
                m.hosts = Some(Vec::new());
                m.rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    let max_h = (ctx.content_rect().height() * 0.6).max(240.0);
    let mut close = false;
    let mut start = false;
    let r = egui::Modal::new(egui::Id::unique("project_execute")).show(ctx, |ui| {
        ui.set_width(520.0);
        ui.horizontal(|ui| {
            ui.heading("Execute Task");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("X").clicked();
            });
        });
        egui::ScrollArea::vertical().id_salt("exec_modal_body").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| exec_body(ui, m));
        ui.separator();
        ui.horizontal(|ui| {
            close |= ui.button("Cancel").clicked();
            start = ui.button(RichText::new("Execute").strong().color(SUCCESS)).clicked();
        });
    });
    let esc = widgets::modal_closed(ctx, &r);
    if start {
        let req = build_request(m.item.id, &m.vars, &m.selected, &m.temp_cmd, &m.item.command_template);
        let (id, name) = (m.item.id, m.item.name.clone());
        // A failed start keeps the modal open (the error is a toast).
        if cx.report(cx.engine.start(req)).is_some() {
            cx.info(format!("Started: {name}"));
            st.selected.retain(|&x| x != id);
            st.exec = None;
        }
    } else if close || esc {
        st.exec = None;
    }
}

fn exec_body(ui: &mut egui::Ui, m: &mut ExecModal) {
    ui.label(RichText::new(&m.item.name).strong());
    if let Some(d) = m.item.description.as_deref().filter(|d| !d.is_empty()) {
        ui.weak(d);
    }
    ui.add_space(6.0);

    // Command box.
    egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.weak("Command:");
            if !m.editing_cmd {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Edit").clicked() {
                        m.temp_cmd = m.item.command_template.clone();
                        m.editing_cmd = true;
                    }
                });
            }
        });
        if m.editing_cmd {
            ui.add(egui::TextEdit::multiline(&mut m.temp_cmd).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                if ui.small_button("Cancel").clicked() {
                    m.editing_cmd = false;
                    m.temp_cmd = m.item.command_template.clone();
                }
                if ui.small_button("Done").clicked() {
                    m.editing_cmd = false;
                }
            });
        } else if command_override(&m.temp_cmd, &m.item.command_template).is_some() {
            ui.label(RichText::new(format!("{} *", m.temp_cmd)).monospace().color(WARN)).on_hover_text("Modified");
        } else {
            ui.label(RichText::new(&m.item.command_template).monospace().color(INFO));
        }
    });

    // Variables (defaults as placeholders).
    if let Some(keys) = m.item.variables.as_object().filter(|o| !o.is_empty()) {
        ui.add_space(6.0);
        let label = format!("Variables ({})", keys.len());
        if ui.add(egui::Button::new(RichText::new(format!("{} {label}", if m.vars_open { "v" } else { ">" }))).frame(false)).clicked() {
            m.vars_open = !m.vars_open;
        }
        if m.vars_open {
            for (key, default) in keys {
                ui.label(RichText::new(key).small().weak());
                let mut text = m.vars.get(key).map(var_text).unwrap_or_default();
                let hint = if default.is_object() { "[object Object]".to_string() } else { var_text(default) };
                if ui.add(egui::TextEdit::singleline(&mut text).hint_text(hint).desired_width(f32::INFINITY)).changed() {
                    m.vars.insert(key.clone(), Value::String(text));
                }
            }
        }
    }

    let loading = m.hosts.is_none();
    let hosts: &[Pick] = m.hosts.as_deref().unwrap_or_default();
    if hosts.is_empty() && !loading {
        return;
    }
    // Target by tags.
    ui.add_space(8.0);
    ui.label(RichText::new("Target by tags (hosts matching any selected tag)").strong());
    let mut tags = get_tags(&m.vars);
    let before = tags.clone();
    egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(6.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().id_salt("exec_tags").max_height(96.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for tag in &m.tags_all {
                    let mut on = tags.contains(tag);
                    if ui.checkbox(&mut on, tag).changed() {
                        if on {
                            tags.push(tag.clone());
                        } else {
                            tags.retain(|t| t != tag);
                        }
                    }
                }
                if m.tags_all.is_empty() && !loading {
                    ui.weak("No tags on hosts yet (run discovery first)");
                }
            });
        });
    });
    if tags != before {
        set_tags(&mut m.vars, tags.clone());
    }
    ui.weak(tag_hint(match_count(hosts, &tags), tags.len()));

    // Target hosts.
    ui.add_space(8.0);
    m.view.update(hosts, &tags, &m.domain, &m.search);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Target Hosts ({})", m.view.list_len)).strong());
        if !m.domains.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("exec_domain")
                    .selected_text(if m.domain.is_empty() { "Domain: All".to_string() } else { m.domain.clone() })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut m.domain, String::new(), "Domain: All");
                        for d in &m.domains {
                            ui.selectable_value(&mut m.domain, d.clone(), d);
                        }
                    });
            });
        }
    });
    if loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Loading hosts...");
        });
    }
    let key = target_var_key(&m.item.variables);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut m.search).hint_text("Search targets...").desired_width(ui.available_width() - 130.0));
        // The domain and search may have changed above; Select All / Clear act on what is shown.
        m.view.update(hosts, &tags, &m.domain, &m.search);
        if ui.small_button("Select All").clicked() {
            let ids: Vec<i64> = m.view.shown.iter().map(|&i| hosts[i].id).collect();
            select_shown(&mut m.selected, &ids);
            changed = true;
        }
        if ui.small_button("Clear").clicked() {
            let ids: Vec<i64> = m.view.shown.iter().map(|&i| hosts[i].id).collect();
            clear_shown(&mut m.selected, &ids);
            changed = true;
        }
    });
    m.view.update(hosts, &tags, &m.domain, &m.search);
    let shown = &m.view.shown;
    egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(6.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if shown.is_empty() && !loading {
            ui.vertical_centered(|ui| ui.weak("No matching targets found"));
        }
        egui::ScrollArea::vertical().id_salt("exec_hosts").max_height(HOST_ROW_H * 7.0).auto_shrink([false, true]).show_rows(
            ui,
            HOST_ROW_H,
            shown.len(),
            |ui, range| {
                for &i in &shown[range] {
                    let h = &hosts[i];
                    ui.horizontal(|ui| {
                        let mut on = m.selected.contains(&h.id);
                        let label = format!("{} ({})", h.display, h.ip);
                        if ui.checkbox(&mut on, label).changed() {
                            if on {
                                m.selected.push(h.id);
                            } else {
                                m.selected.retain(|&x| x != h.id);
                            }
                            changed = true;
                        }
                        if let Some(d) = &h.domain {
                            chip(ui, d, PURPLE);
                        }
                    });
                }
            },
        );
    });
    if changed {
        inject_target(&mut m.vars, &key, hosts, &m.selected);
    }
    if m.view.shown.len() != hosts.len() && (!tags.is_empty() || !m.domain.is_empty()) {
        ui.weak("Showing only hosts matching selected filter(s).");
    }
    ui.weak("Selected IPs will be injected into the 'target' variable by default.");
}

fn import_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    let Some(m) = st.import.as_mut() else { return };
    let mut close = false;
    let mut go = false;
    let max_h = (ctx.content_rect().height() * 0.5).max(200.0);
    let r = egui::Modal::new(egui::Id::unique("project_import")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.horizontal(|ui| {
            ui.heading(if m.flows { "Import Flows" } else { "Import Checklists" });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("X").clicked();
            });
        });
        if !m.domains.is_empty() {
            ui.label("Target AD Domain (optional)");
            egui::ComboBox::from_id_salt("import_domain")
                .selected_text(m.domain.and_then(|id| m.domains.iter().find(|(d, _)| *d == id)).map_or("No domain (global)", |(_, n)| n.as_str()))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut m.domain, None, "No domain (global)");
                    for (id, name) in &m.domains {
                        ui.selectable_value(&mut m.domain, Some(*id), name);
                    }
                });
            ui.weak("Imported checklists will be scoped to this domain.");
            ui.add_space(4.0);
        }
        egui::ScrollArea::vertical().id_salt("import_list").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            if m.templates.is_empty() {
                ui.vertical_centered(|ui| ui.weak("No templates found in Library"));
            }
            for t in &m.templates {
                let mut on = m.selected.contains(&t.id);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if ui.checkbox(&mut on, RichText::new(&t.name).strong()).changed() {
                        if on {
                            m.selected.push(t.id);
                        } else {
                            m.selected.retain(|&x| x != t.id);
                        }
                    }
                    if !t.description.is_empty() {
                        ui.weak(&t.description);
                    }
                    ui.weak(match t.items {
                        Some(n) => format!("{n} items"),
                        None => "Flow template".into(),
                    });
                });
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            close |= ui.button("Cancel").clicked();
            go = ui.add_enabled(!m.selected.is_empty(), egui::Button::new(format!("Import Selected ({})", m.selected.len()))).clicked();
        });
    });
    let esc = widgets::modal_closed(ctx, &r);
    if go {
        let n = m.selected.len();
        match import_templates(&cx.conn, pid, m.flows, &m.selected, m.domain) {
            Ok(_) => {
                cx.info(format!("Imported {n} templates"));
                cx.generation += 1;
                st.import = None;
            }
            Err(e) => cx.toasts.push(format!("Failed to import templates: {e:#}")),
        }
    } else if close || esc {
        st.import = None;
    }
}

fn delete_dialog(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(d) = &st.delete else { return };
    let kind = if d.group { "Group" } else { "Item" };
    let mut choice: Option<bool> = None; // Some(hard)
    let mut close = false;
    let r = egui::Modal::new(egui::Id::unique("project_delete")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.horizontal(|ui| {
            ui.heading(format!("Delete {kind}"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("X").clicked();
            });
        });
        ui.add_space(6.0);
        ui.label(format!("Are you sure you want to delete {}?", d.name));
        ui.weak("You can choose to keeping the execution results (Soft Delete) or delete everything (Hard Delete).");
        ui.add_space(8.0);
        if ui.button(format!("Delete {kind} Only (Keep Results)")).clicked() {
            choice = Some(false);
        }
        if ui.button(RichText::new("Delete with Results (Permanent)").color(DANGER)).clicked() {
            choice = Some(true);
        }
        if ui.button("Cancel").clicked() {
            close = true;
        }
    });
    let esc = widgets::modal_closed(ctx, &r);
    if let Some(hard) = choice {
        let (group, id) = (d.group, d.id);
        let res = delete_group_or_item(&cx.conn, group, id, hard);
        match res {
            Ok(()) => {
                cx.info(if group { "Group deleted" } else { "Item deleted" });
                cx.generation += 1;
                st.selected.retain(|&x| group || x != id);
                st.delete = None;
            }
            Err(e) => cx.toasts.push(format!("Failed to delete: {e:#}")),
        }
    } else if close || esc {
        st.delete = None;
    }
}

/// Delete dialog action. `hard` = with results (permanent); otherwise the row is trashed and
/// its runs stay.
fn delete_group_or_item(c: &Connection, group: bool, id: i64, hard: bool) -> Result<()> {
    if group { checklists::delete_group(c, id, hard) } else { checklists::delete_item(c, id, hard) }
}

fn output_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(o) = &st.out else { return };
    let screen = ctx.content_rect();
    // Fullscreen: the modal fills the window, leaving a small margin.
    let (w, h) = if st.output.fullscreen {
        (screen.width() - 40.0, screen.height() - 40.0)
    } else {
        ((screen.width() * 0.8).min(1100.0), screen.height() * 0.8)
    };
    let mut close = false;
    let exec_id = o.exec_id;
    let title = o.title.clone();
    let r = egui::Modal::new(egui::Id::unique("project_output")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_height(h);
        ui.horizontal(|ui| {
            ui.heading(&title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.button("Close").clicked();
            });
        });
        ui.separator();
        output::show_in_modal(&mut st.output, cx, ui, exec_id);
    });
    // The viewer's fullscreen mode takes Escape first (it ran above).
    if close || widgets::modal_closed(ctx, &r) {
        st.out = None;
    }
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::exec::run::Engine;
    use rustabars::{ad_domains as ad, checklists as cl, hosts as hl};
    use serde_json::json;
    use std::path::PathBuf;

    fn test_cx(name: &str) -> (AppCtx, tokio::runtime::Runtime, PathBuf) {
        let root = std::env::temp_dir().join(format!("rustabars-ui-project-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = rustabars::db::Paths::under(&root);
        paths.ensure().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let bus = rustabars::events::bus();
        let cx = AppCtx {
            conn: rustabars::db::open(&paths.db_file()).unwrap(),
            engine: Engine::new(paths.clone(), bus.clone()),
            paths,
            rt: rt.handle().clone(),
            bus,
            nav: Nav::Dashboard,
            generation: 0,
            live: Default::default(),
            toasts: Vec::new(),
            open_tab: None,
        };
        (cx, rt, root)
    }

    fn frames(st: &mut State, cx: &mut AppCtx, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(st, cx, ui));
            out.textures_delta.clear(); // dropping unreleased textures panics in egui
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }

    /// Runs frames until the project data is in.
    fn loaded(st: &mut State, cx: &mut AppCtx) {
        for _ in 0..200 {
            frames(st, cx, 1);
            if st.data.is_some() {
                return;
            }
        }
        panic!("project did not load");
    }

    fn project(cx: &AppCtx) -> (i64, i64, i64) {
        let p = cx.conn.execute("INSERT INTO projects (name) VALUES ('P')", []).map(|_| cx.conn.last_insert_rowid()).unwrap();
        let g = cl::create_group(&cx.conn, Some(p), &json!({"name": "Recon"})).unwrap();
        let i = cl::create_item(&cx.conn, g, &json!({"name": "Ping", "command_template": "ping {target}", "variables": {"target": "", "timeout": 5}})).unwrap();
        (p, g, i)
    }

    fn p(id: i64, name: &str, ip: &str, domain: Option<&str>, tags: &[&str]) -> Pick {
        Pick::new(id, name, ip, domain, tags)
    }

    #[test]
    fn load_and_initial_tab() {
        assert_eq!(Tab::from_hint("assets"), Some(Tab::Assets));
        assert_eq!(Tab::from_hint("variables"), Some(Tab::Variables));
        assert_eq!(Tab::from_hint("nope"), None);
        let (mut cx, _rt, _root) = test_cx("load");
        let (pid, _, _) = project(&cx);
        cx.nav = Nav::Project(pid);
        cx.open_tab = Some("flows");
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        assert_eq!(st.tab, Tab::Flows);
        assert!(cx.open_tab.is_none(), "the hint is one-shot");
        let d = st.data.as_ref().unwrap();
        assert_eq!((d.project.name.as_str(), d.groups.len(), d.groups[0].items.len()), ("P", 1, 1));
        // A missing project reports an error and shows the not-found state.
        cx.nav = Nav::Project(9999);
        for _ in 0..200 {
            frames(&mut st, &mut cx, 1);
            if st.failed {
                break;
            }
        }
        assert!(st.failed && st.data.is_none());
        assert!(cx.toasts.iter().any(|t| t.contains("Failed to load project")));
    }

    #[test]
    fn smoke_header() {
        let (mut cx, _rt, _root) = test_cx("header");
        let (pid, _, _) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        for tab in [Tab::Checklist, Tab::Flows, Tab::Assets, Tab::Variables, Tab::Checklist] {
            st.tab = tab;
            frames(&mut st, &mut cx, 3);
        }
        assert!(cx.toasts.is_empty(), "{:?}", cx.toasts);
    }

    #[test]
    fn inline_rename_commit_and_escape() {
        assert_eq!(rename_value("Old", "  New  "), Some("New".into()));
        assert_eq!(rename_value("Old", "   "), None);
        assert_eq!(rename_value("Old", "Old"), None);
        assert_eq!(rename_value("Old", " Old "), None);
        let (mut cx, _rt, _root) = test_cx("rename");
        let (pid, _, _) = project(&cx);
        projects::rename(&cx.conn, pid, "New").unwrap();
        assert_eq!(projects::get(&cx.conn, pid).unwrap().name, "New");
        // The folder is not renamed by the lib (Python parity).
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        assert_eq!(st.data.as_ref().unwrap().project.name, "New");
    }

    #[test]
    fn tab_switching() {
        let (mut cx, _rt, _root) = test_cx("tabs");
        let (pid, _, _) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        st.reload = false;
        // Coming back from a host opens Assets once.
        cx.open_tab = Some("assets");
        frames(&mut st, &mut cx, 1);
        assert_eq!(st.tab, Tab::Assets);
        // The flows tab refetches the flows.
        cx.open_tab = Some("flows");
        st.loaded_gen = Some(cx.generation);
        frames(&mut st, &mut cx, 1);
        assert_eq!(st.tab, Tab::Flows);
        assert!(st.rx.is_some() || !st.reload);
    }

    /// Starts the generation (blocking task) and polls like the screen does.
    fn generate_and_wait(st: &mut State, cx: &mut AppCtx, pid: i64) {
        generate_scans(st, cx, &egui::Context::default(), pid);
        for _ in 0..400 {
            poll_scan(st, cx);
            if st.scan_rx.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("generation did not finish");
    }

    #[test]
    fn generate_service_scans_action() {
        let (mut cx, _rt, _root) = test_cx("scans");
        let (pid, _, _) = project(&cx);
        let h = cx.conn.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.1')", [pid]).map(|_| cx.conn.last_insert_rowid()).unwrap();
        hl::add_service(&cx.conn, h, &json!({"port": 80, "name": "http"})).unwrap();
        hl::add_service(&cx.conn, h, &json!({"port": 9999, "name": "weird"})).unwrap();
        let mut st = State { tab: Tab::Flows, ..Default::default() };
        let before = cx.generation;
        generate_and_wait(&mut st, &mut cx, pid);
        assert_eq!(st.tab, Tab::Checklist);
        assert!(st.scroll_to.is_some());
        assert_eq!(cx.generation, before + 1);
        let t = cx.toasts.last().unwrap();
        assert!(t.contains("Created 1 Service Scan items (1 services skipped)"), "{t}");
        // Nothing to generate: group id 0, no scroll hint.
        let (mut cx, _rt, _root) = test_cx("scans-empty");
        let (pid, _, _) = project(&cx);
        let mut st = State::default();
        generate_and_wait(&mut st, &mut cx, pid);
        assert!(st.scroll_to.is_none());
        assert!(cx.toasts.last().unwrap().contains("Created 0 Service Scan items"));
    }

    #[test]
    fn checklist_filter_and_go_to_group() {
        let (mut cx, _rt, _root) = test_cx("filter");
        let (pid, g, ping) = project(&cx);
        let scan = cl::create_item(&cx.conn, g, &json!({"name": "Nmap", "description": "Full TCP", "command_template": "nmap -p- {target}"})).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'failed', 'x')", [scan]).unwrap();
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        let d = st.data.as_ref().unwrap();
        let names = |words: &[String], f: StatusFilter| -> Vec<i64> {
            d.groups[0].items.iter().filter(|v| item_matches("Recon", v, words, f)).map(|v| v.item.id).collect()
        };
        assert_eq!(names(&query_words("TCP  NMAP"), StatusFilter::All), [scan], "every word, any case, description counts");
        assert_eq!(names(&query_words("{target}"), StatusFilter::All), [ping, scan], "command counts");
        assert_eq!(names(&query_words("recon"), StatusFilter::All), [ping, scan], "group name counts");
        assert_eq!(names(&[], StatusFilter::Failed), [scan]);
        assert_eq!(names(&[], StatusFilter::NotStarted), [ping]);
        assert!(names(&query_words("nmap"), StatusFilter::NotStarted).is_empty());
        frames(&mut st, &mut cx, 2);

        // Clicking a group in the progress card opens it and scrolls there; a filter that hides it is dropped.
        st.collapsed.insert(g);
        st.query = "nothing-matches".into();
        apply(&mut st, &mut cx, &egui::Context::default(), pid, Act::GoToGroup(g));
        assert!(!st.collapsed.contains(&g));
        assert!(st.query.is_empty());
        assert!(st.scroll_to.is_some());
        frames(&mut st, &mut cx, 1);
        assert!(st.scroll_to.is_none(), "the group was drawn and scrolled to");
    }

    #[test]
    fn checklist_toolbar_actions() {
        let (mut cx, _rt, _root) = test_cx("toolbar");
        let (pid, _, _) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        let ctx = egui::Context::default();
        apply(&mut st, &mut cx, &ctx, pid, Act::Import(false));
        assert!(st.import.is_some());
        apply(&mut st, &mut cx, &ctx, pid, Act::BulkDelete(false));
        assert!(matches!(st.bulk, Some((_, false))));
        frames(&mut st, &mut cx, 3);
        assert!(cx.toasts.is_empty(), "{:?}", cx.toasts);
    }

    #[test]
    fn import_modal_selection_and_domain() {
        let (mut cx, _rt, _root) = test_cx("import");
        let (pid, _, _) = project(&cx);
        let tpl = cl::create_group(&cx.conn, None, &json!({"name": "Net", "is_template": true})).unwrap();
        cl::create_item(&cx.conn, tpl, &json!({"name": "a", "command_template": "c"})).unwrap();
        cl::create_item(&cx.conn, tpl, &json!({"name": "b", "command_template": "c"})).unwrap();
        // Not a template, and a trashed one: both hidden.
        cl::create_group(&cx.conn, None, &json!({"name": "Plain"})).unwrap();
        let old = cl::create_group(&cx.conn, None, &json!({"name": "Old", "is_template": true})).unwrap();
        cl::delete_group(&cx.conn, old, false).unwrap();

        let mut st = State::default();
        open_import(&mut st, &mut cx, pid, false);
        let m = st.import.as_ref().unwrap();
        assert_eq!(m.templates.len(), 1);
        assert_eq!((m.templates[0].name.as_str(), m.templates[0].items), ("Net", Some(2)));
        assert!(m.domains.is_empty(), "the domain picker only shows when the project has domains");

        let dom = ad::create(&cx.conn, pid, &json!({"name": "corp.local"})).unwrap();
        open_import(&mut st, &mut cx, pid, false);
        assert_eq!(st.import.as_ref().unwrap().domains, [(dom, "corp.local".to_string())]);

        let n = import_templates(&cx.conn, pid, false, &[tpl], Some(dom)).unwrap();
        assert_eq!(n, 1);
        let groups = cl::list_groups(&cx.conn, Some(pid)).unwrap();
        let imported = groups.iter().find(|(g, _)| g.name.contains("Net")).unwrap();
        assert_eq!((imported.0.ad_domain_id, imported.1.len()), (Some(dom), 2));

        // Flow templates import too.
        let f = flows::create(&cx.conn, None, &json!({"name": "F", "is_template": true, "steps": []})).unwrap();
        open_import(&mut st, &mut cx, pid, true);
        assert_eq!(st.import.as_ref().unwrap().templates.len(), 1);
        assert_eq!(import_templates(&cx.conn, pid, true, &[f], None).unwrap(), 1);
        assert_eq!(flows::list(&cx.conn, Some(pid)).unwrap().len(), 1);
    }

    #[test]
    fn smoke_every_modal_renders() {
        let (mut cx, _rt, _root) = test_cx("modals");
        let (pid, g, i) = project(&cx);
        let h = cx.conn.execute("INSERT INTO hosts (project_id, ip_address, tags, extra_data) VALUES (?1, '10.0.0.1', '[\"web\"]', '{\"domain\":\"corp\"}')", [pid]).map(|_| cx.conn.last_insert_rowid()).unwrap();
        cx.conn.execute("INSERT INTO hosts (project_id, ip_address, excluded) VALUES (?1, '10.0.0.2', 1)", [pid]).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, host_id, status, command) VALUES (?1, ?2, 'completed', 'ping')", [i, h]).unwrap();
        cl::create_group(&cx.conn, None, &json!({"name": "Net", "is_template": true})).unwrap();
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        let ctx = egui::Context::default();

        apply(&mut st, &mut cx, &ctx, pid, Act::Configure(i));
        for _ in 0..100 {
            frames(&mut st, &mut cx, 1);
            if st.exec.as_ref().is_some_and(|m| m.hosts.is_some()) {
                break;
            }
        }
        let m = st.exec.as_mut().unwrap();
        let picks = m.hosts.as_ref().unwrap();
        assert_eq!(picks.len(), 1, "excluded hosts are not loaded");
        m.vars_open = true;
        m.editing_cmd = true;
        frames(&mut st, &mut cx, 3);
        st.exec = None;

        apply(&mut st, &mut cx, &ctx, pid, Act::Import(false));
        frames(&mut st, &mut cx, 2);
        st.import = None;
        apply(&mut st, &mut cx, &ctx, pid, Act::Import(true));
        frames(&mut st, &mut cx, 2);
        st.import = None;
        apply(&mut st, &mut cx, &ctx, pid, Act::DeleteItem(i));
        frames(&mut st, &mut cx, 2);
        apply(&mut st, &mut cx, &ctx, pid, Act::DeleteGroup(g));
        frames(&mut st, &mut cx, 2);
        st.delete = None;
        apply(&mut st, &mut cx, &ctx, pid, Act::Output(i));
        assert!(st.out.is_some());
        frames(&mut st, &mut cx, 3);
        // Fullscreen grows the modal (no overlay window under it).
        st.output.fullscreen = true;
        frames(&mut st, &mut cx, 2);
        assert!(st.output.fullscreen && st.out.is_some());
        st.output.fullscreen = false;
        st.out = None;
        st.flow_delete = Some(1);
        frames(&mut st, &mut cx, 2);
        assert!(cx.toasts.is_empty(), "{:?}", cx.toasts);

        // An item that never ran has no output to show.
        let fresh = cl::create_item(&cx.conn, g, &json!({"name": "Fresh", "command_template": "c"})).unwrap();
        cx.generation += 1;
        for _ in 0..200 {
            frames(&mut st, &mut cx, 1);
            if find_item(st.data.as_ref().unwrap(), fresh).is_some() {
                break;
            }
        }
        apply(&mut st, &mut cx, &ctx, pid, Act::Output(fresh));
        assert!(cx.toasts.last().is_some_and(|t| t == "No execution record found"));
    }

    #[test]
    fn smoke_empty_checklist() {
        let (mut cx, _rt, _root) = test_cx("empty");
        let pid = cx.conn.execute("INSERT INTO projects (name) VALUES ('E')", []).map(|_| cx.conn.last_insert_rowid()).unwrap();
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        assert!(st.data.as_ref().unwrap().groups.is_empty());
        frames(&mut st, &mut cx, 2);
        st.tab = Tab::Flows;
        frames(&mut st, &mut cx, 2);
        assert!(cx.toasts.is_empty());
    }

    #[test]
    fn group_card_fields() {
        assert_eq!(speed_badge("default"), None);
        assert_eq!(speed_badge(""), None);
        assert_eq!(speed_badge("stealth"), Some(("Stealth", INFO)));
        assert_eq!(speed_badge("fast"), Some(("Fast", ORANGE)));
        let (cx, _rt, _root) = test_cx("group");
        let (pid, g, i) = project(&cx);
        cx.conn.execute("UPDATE checklist_groups SET speed_profile = 'stealth' WHERE id = ?1", [g]).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command, exit_code) VALUES (?1, 'completed', 'x', 0)", [i]).unwrap();
        let d = load(&cx.conn, pid).unwrap();
        let gd = &d.groups[0];
        assert_eq!((gd.stats.completed, gd.stats.total, gd.stats.percentage), (1, 1, 100.0));
        assert_eq!(gd.group.speed_profile, "stealth");
        assert_eq!(d.progress, 100.0);
    }

    #[test]
    fn item_row_status_and_actions() {
        let (cx, _rt, _root) = test_cx("rows");
        let (pid, _, i) = project(&cx);
        cx.conn.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'running', 'x')", [i]).unwrap();
        let eid = cx.conn.last_insert_rowid();
        let d = load(&cx.conn, pid).unwrap();
        let v = &d.groups[0].items[0];
        assert_eq!((v.last_status, v.last_execution_id), (Some(ExecStatus::Running), Some(eid)));
        // No batch: stop cancels the latest run.
        assert_eq!(stop_target(v.last_execution_id, None), Some((eid, false)));
        assert_eq!(stop_target(None, None), None);
    }

    #[test]
    fn quick_run_uses_item_defaults() {
        let item = ChecklistItem {
            id: 7,
            variables: json!({"target": "10.0.0.1", "n": 5}),
            ..test_item()
        };
        let r = quick_request(&item);
        assert_eq!((r.item_id, r.host_id, r.command_override), (7, None, None));
        assert_eq!(Value::Object(r.variables), json!({"target": "10.0.0.1", "n": 5}));
    }

    fn test_item() -> ChecklistItem {
        let cx = test_cx("item").0;
        let (_, _, i) = project(&cx);
        cl::get_item(&cx.conn, i).unwrap().item
    }

    #[test]
    fn execute_modal_command_override() {
        assert_eq!(command_override("nmap -sV x", "nmap x"), Some("nmap -sV x".into()));
        assert_eq!(command_override("nmap x", "nmap x"), None);
        assert_eq!(command_override("", "nmap x"), None);
        let r = build_request(1, &Map::new(), &[], "nmap -sV x", "nmap x");
        assert_eq!(r.command_override.as_deref(), Some("nmap -sV x"));
        let r = build_request(1, &Map::new(), &[], "nmap x", "nmap x");
        assert_eq!(r.command_override, None);
    }

    #[test]
    fn execute_modal_tags_and_variables() {
        let mut item = test_item();
        item.target_filter = json!({"tags": ["web", "smb"]});
        item.variables = json!({"target": "", "port": 80});
        let m = ExecModal::new(&item);
        assert_eq!(get_tags(&m.vars), ["web", "smb"]);
        assert_eq!(m.temp_cmd, item.command_template);
        // An item without tags has no target_filter_tags variable.
        item.target_filter = json!({});
        assert!(ExecModal::new(&item).vars.get("target_filter_tags").is_none());

        let hosts = vec![p(1, "a", "10.0.0.1", None, &["web"]), p(2, "b", "10.0.0.2", None, &["smb"]), p(3, "c", "10.0.0.3", None, &[])];
        assert_eq!(match_count(&hosts, &[]), 0);
        assert_eq!(match_count(&hosts, &["web".into()]), 1);
        assert_eq!(match_count(&hosts, &["web".into(), "smb".into()]), 2);
        assert_eq!(tag_hint(1, 1), "1 host match selected tag. Targets resolved at run time.");
        assert_eq!(tag_hint(2, 2), "2 hosts match selected tags. Targets resolved at run time.");
        assert_eq!(tag_hint(0, 0), "Select tags to target hosts. Targets will be resolved at run time.");
        assert_eq!(var_text(&json!(["a", "b"])), "a,b");
        assert_eq!(var_text(&json!(5)), "5");
        assert_eq!(var_text(&Value::Null), "");
    }

    #[test]
    fn execute_modal_host_picker() {
        let hosts = vec![
            p(1, "alpha", "10.0.0.1", Some("corp"), &["web"]),
            p(2, "beta", "10.0.0.2", Some("lab"), &[]),
            p(3, "Gamma", "10.0.0.30", Some("corp"), &["web"]),
        ];
        let ids = |v: Vec<usize>| v.iter().map(|&i| hosts[i].id).collect::<Vec<_>>();
        assert_eq!(ids(shown_hosts(&hosts, &[], "", "")), [1, 2, 3]);
        assert_eq!(ids(shown_hosts(&hosts, &[], "corp", "")), [1, 3]);
        assert_eq!(ids(shown_hosts(&hosts, &[], "", "GAM")), [3], "search matches the display name, case-insensitive");
        assert_eq!(ids(shown_hosts(&hosts, &[], "", "10.0.0.3")), [3], "and the ip");
        assert_eq!(ids(shown_hosts(&hosts, &["web".into()], "corp", "al")), [1]);

        // Select All adds the shown hosts; Clear removes only the shown ones.
        let mut sel = vec![2];
        select_shown(&mut sel, &[1, 3]);
        assert_eq!(sel, [2, 1, 3]);
        select_shown(&mut sel, &[1]);
        assert_eq!(sel, [2, 1, 3]);
        clear_shown(&mut sel, &[1, 3]);
        assert_eq!(sel, [2]);
    }

    #[test]
    fn execute_modal_target_variable_choice() {
        assert_eq!(target_var_key(&json!({"port": 1, "scope_ips": "", "target": ""})), "scope_ips");
        assert_eq!(target_var_key(&json!({"port": 1, "targets": ""})), "targets");
        assert_eq!(target_var_key(&json!({"port": 1})), "target");
        assert_eq!(target_var_key(&Value::Null), "target");

        let hosts = vec![p(1, "alpha", "10.0.0.1", None, &[]), p(2, "beta", "", None, &[]), p(3, "gamma", "10.0.0.3", None, &[])];
        let mut vars = Map::new();
        inject_target(&mut vars, "target", &hosts, &[3, 2]);
        // Picker order, ip else display name.
        assert_eq!(vars["target"], json!(["beta", "10.0.0.3"]));
        inject_target(&mut vars, "target", &hosts, &[]);
        assert_eq!(vars["target"], json!([]));
        // host_id only for exactly one selected host.
        assert_eq!(build_request(1, &vars, &[2], "", "c").host_id, Some(2));
        assert_eq!(build_request(1, &vars, &[2, 3], "", "c").host_id, None);
        assert_eq!(build_request(1, &vars, &[], "", "c").host_id, None);
    }

    #[test]
    fn bulk_run_bar() {
        let reqs = bulk_requests(&[4, 9]);
        assert_eq!(reqs.iter().map(|r| r.item_id).collect::<Vec<_>>(), [4, 9]);
        assert!(reqs.iter().all(|r| r.host_id.is_none() && r.variables.is_empty() && r.command_override.is_none()));
        let (mut cx, _rt, _root) = test_cx("bulk");
        let (pid, _, i) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State { selected: vec![i], ..Default::default() };
        run_all(&mut st, &mut cx, &egui::Context::default());
        assert!(st.selected.is_empty());
        assert!(cx.toasts.last().unwrap().ends_with("Started 1 tasks"));
        assert_eq!(st.bulk_runs.len(), 1);
    }

    #[test]
    fn stop_picks_batch_or_single() {
        let b = BatchInfo { parent_id: 50, running: true, completed: 1, success: 1, total: 4 };
        assert_eq!(stop_target(Some(60), Some(&b)), Some((50, true)));
        let done = BatchInfo { running: false, ..b };
        assert_eq!(stop_target(Some(60), Some(&done)), Some((60, false)));
        assert_eq!(stop_target(Some(60), None), Some((60, false)));
    }

    #[test]
    fn batch_progress_from_children() {
        let (cx, _rt, _root) = test_cx("batch");
        let (pid, _, i) = project(&cx);
        let c = &cx.conn;
        c.execute("INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, 'running', 'b', '{\"is_batch_parent\":true,\"target_count\":3}')", [i]).unwrap();
        let parent = c.last_insert_rowid();
        for status in ["completed", "failed", "running"] {
            c.execute(
                "INSERT INTO executions (item_id, status, command, variables_used) VALUES (?1, ?2, 'k', ?3)",
                rusqlite::params![i, status, json!({"parent_execution_id": parent}).to_string()],
            )
            .unwrap();
        }
        let b = batch_progress(c, pid).unwrap();
        assert_eq!(b[&i], BatchInfo { parent_id: parent, running: true, completed: 2, success: 1, total: 3 });
        assert_eq!(batch_tone(&b[&i]), BatchTone::Blue);
        // A newer ordinary run hides the old batch.
        c.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'completed', 'z')", [i]).unwrap();
        assert!(batch_progress(c, pid).unwrap().is_empty());
        // Badge colors.
        let done = |completed, success| BatchInfo { parent_id: 1, running: false, completed, success, total: 3 };
        assert_eq!(batch_tone(&done(3, 3)), BatchTone::Green);
        assert_eq!(batch_tone(&done(3, 2)), BatchTone::Amber);
        assert_eq!(batch_tone(&done(1, 1)), BatchTone::Blue);
    }

    #[test]
    fn delete_dialog_soft_vs_hard() {
        let (mut cx, _rt, _root) = test_cx("delete");
        let (pid, g, i) = project(&cx);
        let runs = |c: &Connection| c.query_row("SELECT COUNT(*) FROM executions WHERE item_id = ?1", [i], |r| r.get::<_, i64>(0)).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'completed', 'x')", [i]).unwrap();
        // Keep results: the item leaves the checklist, its runs stay.
        delete_group_or_item(&cx.conn, false, i, false).unwrap();
        assert_eq!(runs(&cx.conn), 1);
        assert!(load(&cx.conn, pid).unwrap().groups[0].items.is_empty());
        // Permanent: group and runs go.
        let i2 = cl::create_item(&cx.conn, g, &json!({"name": "Two", "command_template": "c"})).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command) VALUES (?1, 'completed', 'x')", [i2]).unwrap();
        delete_group_or_item(&cx.conn, true, g, true).unwrap();
        assert!(load(&cx.conn, pid).unwrap().groups.is_empty());
        let left: i64 = cx.conn.query_row("SELECT COUNT(*) FROM executions", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);

        // The dialog opens from the cached rows.
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        let own = cl::create_group(&cx.conn, Some(pid), &json!({"name": "Mine"})).unwrap();
        loaded(&mut st, &mut cx);
        apply(&mut st, &mut cx, &egui::Context::default(), pid, Act::DeleteGroup(own));
        assert!(st.delete.as_ref().is_some_and(|d| d.group && d.id == own && d.name == "Mine"));
    }

    #[test]
    fn progress_card() {
        let (cx, _rt, _root) = test_cx("progress");
        let (pid, g, _) = project(&cx);
        cl::create_item(&cx.conn, g, &json!({"name": "Two", "command_template": "c"})).unwrap();
        let first: i64 = cx.conn.query_row("SELECT MIN(id) FROM checklist_items", [], |r| r.get(0)).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command, exit_code) VALUES (?1, 'completed', 'x', 0)", [first]).unwrap();
        let d = load(&cx.conn, pid).unwrap();
        assert_eq!(d.progress, 50.0);
        assert_eq!(d.groups[0].stats.percentage, 50.0);
    }

    #[test]
    fn progress_card_scrolls_many_groups() {
        let (cx, _rt, _root) = test_cx("progress_scroll");
        let (pid, _, _) = project(&cx);
        for n in 0..60 {
            cl::create_group(&cx.conn, Some(pid), &json!({"name": format!("G{n}")})).unwrap();
        }
        let d = load(&cx.conn, pid).unwrap();
        let ctx = egui::Context::default();
        let mut h = 0.0;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            h = ui.scope(|ui| super::progress_card(ui, &d, 150.0, &mut Vec::new())).response.rect.height();
        });
        out.textures_delta.clear();
        assert!(h < 300.0, "60 groups must scroll inside the card, got height {h}");
    }

    #[test]
    fn flows_tab_actions() {
        let (mut cx, _rt, _root) = test_cx("flows");
        let (pid, _, i) = project(&cx);
        let f = flows::create(&cx.conn, Some(pid), &json!({"name": "Flow A", "steps": [{"checklist_item_id": i}]})).unwrap();
        let d = load(&cx.conn, pid).unwrap();
        assert_eq!((d.flows.len(), d.flows[0].steps, d.flows[0].latest_run.clone()), (1, 1, None));
        assert_eq!(open_flow_nav(&d.flows[0]), None, "a flow that never ran has nothing to open");
        cx.conn.execute("INSERT INTO flow_executions (id, flow_id) VALUES ('run-1', ?1)", [f]).unwrap();
        cx.conn.execute("INSERT INTO flow_executions (id, flow_id) VALUES ('run-2', ?1)", [f]).unwrap();
        let d = load(&cx.conn, pid).unwrap();
        assert_eq!(d.flows[0].latest_run.as_deref(), Some("run-2"));
        assert_eq!(open_flow_nav(&d.flows[0]), Some(Nav::FlowRun("run-2".into())));
        assert_eq!(date_part("2026-12-08 10:11:12.345"), "2026-12-08");
        // The tab renders, and the delete flow confirm path deletes through the lib.
        cx.nav = Nav::Project(pid);
        let mut st = State { tab: Tab::Flows, ..Default::default() };
        loaded(&mut st, &mut cx);
        frames(&mut st, &mut cx, 2);
        flows::delete(&cx.conn, f).unwrap();
        assert!(load(&cx.conn, pid).unwrap().flows.is_empty());
    }

    #[test]
    fn run_flow_modal_loads_in_scope_hosts_and_renders() {
        let (mut cx, _rt, _root) = test_cx("flowrun");
        let (pid, _, i) = project(&cx);
        cx.conn.execute("INSERT INTO hosts (project_id, ip_address, hostname, tags) VALUES (?1, '10.0.0.1', 'dc', '[\"smb\"]')", [pid]).unwrap();
        cx.conn.execute("INSERT INTO hosts (project_id, ip_address, excluded) VALUES (?1, '10.0.0.2', 1)", [pid]).unwrap();
        let f = flows::create(&cx.conn, Some(pid), &json!({"name": "F", "steps": [{"checklist_item_id": i}]})).unwrap();
        cx.nav = Nav::Project(pid);
        let mut st = State { tab: Tab::Flows, ..Default::default() };
        loaded(&mut st, &mut cx);
        open_flow_run(&mut st, &mut cx, &egui::Context::default(), pid, f, "F".into());
        for _ in 0..200 {
            frames(&mut st, &mut cx, 1);
            if st.flow_run.as_ref().is_some_and(|m| m.hosts.is_some()) {
                break;
            }
        }
        let hosts = st.flow_run.as_ref().unwrap().hosts.clone().unwrap();
        assert_eq!(hosts, [FlowHost { id: 1, ip: "10.0.0.1".into(), hostname: "dc".into(), tags: vec!["smb".into()] }]);
        frames(&mut st, &mut cx, 2);
        assert!(cx.toasts.is_empty(), "{:?}", cx.toasts);
    }

    #[test]
    fn f30_escape_closes_the_execute_modal() {
        let (mut cx, _rt, _root) = test_cx("esc");
        let (pid, _, i) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        apply(&mut st, &mut cx, &egui::Context::default(), pid, Act::Configure(i));
        let ctx = egui::Context::default();
        let run = |st: &mut State, cx: &mut AppCtx, esc: bool| {
            let mut input = egui::RawInput::default();
            if esc {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut out = ctx.run_ui(input, |ui| show(st, cx, ui));
            out.textures_delta.clear();
        };
        run(&mut st, &mut cx, false);
        run(&mut st, &mut cx, false);
        assert!(st.exec.is_some());
        run(&mut st, &mut cx, true);
        assert!(st.exec.is_none(), "Escape closes the modal");
    }

    #[test]
    fn selection_is_pruned_on_reload_and_reset_on_remount() {
        let (mut cx, _rt, _root) = test_cx("prune");
        let (pid, _, i) = project(&cx);
        cx.nav = Nav::Project(pid);
        let mut st = State::default();
        loaded(&mut st, &mut cx);
        st.selected = vec![i, 9999];
        cx.generation += 1;
        for _ in 0..200 {
            frames(&mut st, &mut cx, 1);
            if st.data_gen == cx.generation {
                break;
            }
        }
        assert_eq!(st.selected, [i], "unknown ids are dropped");
        // Another screen drawn in between, then the same project again: fresh mount.
        st.tab = Tab::Variables;
        st.selected = vec![i];
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(&mut st, &mut cx, ui));
            out.textures_delta.clear();
        }
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
            out.textures_delta.clear();
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(&mut st, &mut cx, ui));
        out.textures_delta.clear();
        assert!(st.selected.is_empty() && st.tab == Tab::Checklist, "fresh mount");
    }

    #[test]
    fn flow_import_lists_only_templates() {
        let (mut cx, _rt, _root) = test_cx("flowtpl");
        let (pid, _, _) = project(&cx);
        flows::create(&cx.conn, None, &json!({"name": "Tpl", "is_template": true, "steps": []})).unwrap();
        flows::create(&cx.conn, None, &json!({"name": "NotTpl", "steps": []})).unwrap();
        let mut st = State::default();
        open_import(&mut st, &mut cx, pid, true);
        let names: Vec<_> = st.import.as_ref().unwrap().templates.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Tpl"]);
    }

    #[test]
    fn host_view_caches_until_inputs_change() {
        let hosts = vec![p(1, "a", "10.0.0.1", Some("corp"), &["web"]), p(2, "b", "10.0.0.2", None, &[])];
        let (tags, domains) = tag_and_domain_sets(&hosts);
        assert_eq!((tags, domains), (vec!["web".to_string()], vec!["corp".to_string()]));
        let mut v = HostView::default();
        v.update(&hosts, &[], "", "");
        assert_eq!((v.list_len, v.shown.clone()), (2, vec![0, 1]));
        // Same inputs: the cache is kept even if the list were different.
        v.update(&hosts[..1], &[], "", "");
        assert_eq!(v.shown, [0, 1]);
        v.update(&hosts, &[], "", "b");
        assert_eq!((v.list_len, v.shown.clone()), (2, vec![1]));
    }
}
