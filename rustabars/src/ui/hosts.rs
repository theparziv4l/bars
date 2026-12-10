//! Hosts screens: the project's Assets tab (`show_assets`) and the host dashboard
//! (`show`, `Nav::Host`). Owned by Task 31.
//!
//! Port of `HostDashboard.jsx` and the `AssetsView` of `ProjectDetail.jsx`.
//! F22: IP columns sort numerically (the lib sorts, see `hosts::list`).
//! F27: no paging and no row caps; tables, the card grid, the file tree and the text
//! viewer only lay out the rows that are on screen.
//! F29: host filters are kept per project in `AssetsState`.
//! Anything that waits on smbclient or scans big tables runs on a blocking task with its
//! own connection and reports back over a channel.

use super::widgets::{self, FilePicker, PickResult};
use super::{AppCtx, Nav};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rusqlite::Connection;
use rustabars::db::Paths;
use rustabars::events::Event;
use rustabars::exec::run::ExecRequest;
use rustabars::files;
use rustabars::hosts::{self, HostFilter, HostRow};
use rustabars::model::{ExecStatus, Execution, ip_sort_key};
use rustabars::{projects, script_scanner};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const SUCCESS: Color32 = Color32::from_rgb(16, 185, 129);
const DANGER: Color32 = Color32::from_rgb(239, 68, 68);
const WARN: Color32 = Color32::from_rgb(245, 158, 11);
const INFO: Color32 = Color32::from_rgb(59, 130, 246);
const PURPLE: Color32 = Color32::from_rgb(192, 132, 252);

// ---------------------------------------------------------------- shared helpers

/// A job on a blocking task with its own connection. Starting a new job drops the
/// receiver of the old one, so a stale result is never delivered.
struct Bg<T> {
    rx: Option<mpsc::Receiver<anyhow::Result<T>>>,
}

impl<T> Default for Bg<T> {
    fn default() -> Self {
        Bg { rx: None }
    }
}

impl<T: Send + 'static> Bg<T> {
    fn busy(&self) -> bool {
        self.rx.is_some()
    }

    fn start(&mut self, cx: &AppCtx, ctx: &egui::Context, job: impl FnOnce(&Connection, &Paths) -> anyhow::Result<T> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let (paths, ctx) = (cx.paths.clone(), ctx.clone());
        cx.rt.spawn_blocking(move || {
            let r = rustabars::db::open(&paths.db_file()).and_then(|c| job(&c, &paths));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.rx = Some(rx);
    }

    fn poll(&mut self) -> Option<anyhow::Result<T>> {
        match self.rx.as_ref()?.try_recv() {
            Ok(r) => {
                self.rx = None;
                Some(r)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                None
            }
        }
    }
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.4)))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(text).small().color(color)));
}

fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

/// Errors: red toast. Successes go through `cx.info`.
fn toast(cx: &mut AppCtx, msg: impl Into<String>) {
    cx.toasts.push(msg.into());
}

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// hostname, else fqdn, else ip, else "Host #id" (Python `display_name`).
fn display_name(h: &rustabars::model::Host) -> String {
    [&h.hostname, &h.fqdn, &h.ip_address]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("Host #{}", h.id))
}

fn smb_signing(h: &rustabars::model::Host) -> Option<bool> {
    h.extra_data.get("smb_signing").and_then(Value::as_bool)
}

fn domain(h: &rustabars::model::Host) -> Option<&str> {
    h.extra_data.get("domain").and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `formatSize` of HostDashboard.jsx: empty for none or zero, else "1.5 KB".
fn format_size(bytes: Option<i64>) -> String {
    bytes.filter(|b| *b > 0).map_or_else(String::new, |b| widgets::human_size(b as u64))
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}


// ================================================================ Assets tab

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Scope {
    #[default]
    All,
    Included,
    Excluded,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum ViewMode {
    #[default]
    Grid,
    List,
}

/// One project's host filters (F29): kept apart per project.
#[derive(Clone, Default, Debug)]
struct Filters {
    /// Applied search text (the text box is debounced into this).
    search: String,
    tags: Vec<String>,
    scope: Scope,
    domain: String,
    smb: String,
    os: String,
    port: String,
    sort: Option<&'static str>,
    desc: bool,
}

impl Filters {
    fn to_host_filter(&self) -> HostFilter {
        let some = |s: &str| Some(s.to_string()).filter(|s| !s.is_empty());
        HostFilter {
            search: some(self.search.trim()),
            tags: self.tags.clone(),
            excluded: match self.scope {
                Scope::All => None,
                Scope::Included => Some(false),
                Scope::Excluded => Some(true),
            },
            smb_signing: some(&self.smb),
            os_info: some(&self.os),
            domain: some(&self.domain),
            port: self.port.trim().parse().ok(),
            sort: self.sort.map(String::from),
            desc: self.desc,
            ..Default::default()
        }
    }

    /// First click on a column sorts ascending; clicking the active ascending column flips it.
    fn toggle_sort(&mut self, column: &'static str) {
        if self.sort == Some(column) && !self.desc {
            self.desc = true;
        } else {
            self.sort = Some(column);
            self.desc = false;
        }
    }

    /// "Clear filters": the dropdowns and the port, not the tags or the search text.
    fn clear_dropdowns(&mut self) {
        self.scope = Scope::All;
        self.domain.clear();
        self.smb.clear();
        self.os.clear();
        self.port.clear();
    }

    fn dropdowns_active(&self) -> bool {
        self.scope != Scope::All || !self.domain.is_empty() || !self.smb.is_empty() || !self.os.is_empty() || !self.port.trim().is_empty()
    }
}

#[derive(Default)]
struct Options {
    os: Vec<String>,
    smb: Vec<String>,
    domain: Vec<String>,
}

struct AssetsData {
    rows: Vec<HostRow>,
    total: i64,
    tags: Vec<String>,
    options: Options,
}

fn load_assets(c: &Connection, project_id: i64, hf: &HostFilter) -> anyhow::Result<AssetsData> {
    let (rows, total) = hosts::list(c, project_id, hf)?;
    let tags = hosts::project_tags(c, project_id)?;
    let o = hosts::filter_options(c, project_id)?;
    let options = Options { os: strings(&o, "os_values"), smb: strings(&o, "smb_signing_values"), domain: strings(&o, "domain_values") };
    Ok(AssetsData { rows, total, tags, options })
}

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// Time left before a search edit is applied, None when it is due.
fn debounce_remaining(changed: Instant, now: Instant) -> Option<Duration> {
    let wait = SEARCH_DEBOUNCE.checked_sub(now.saturating_duration_since(changed))?;
    (!wait.is_zero()).then_some(wait)
}

/// Sorted unique IPs of the in-scope hosts among `rows` (numeric order, F22).
fn exportable_ips(rows: &[&HostRow]) -> Vec<String> {
    let mut ips: Vec<String> =
        rows.iter().filter(|r| !r.host.excluded).filter_map(|r| r.host.ip_address.clone()).filter(|ip| !ip.is_empty()).collect();
    ips.sort_by_cached_key(|ip| ip_sort_key(ip));
    ips.dedup();
    ips
}

/// Title and hint of the empty list (tag filter, search, nothing discovered).
fn empty_state(tags_selected: bool, searching: bool) -> (&'static str, &'static str) {
    if tags_selected {
        ("No hosts with selected tags", "Clear the tag filter or run service scans to discover more hosts")
    } else if searching {
        ("No matching hosts found", "Try a different search term")
    } else {
        ("No hosts discovered yet", "Run reconnaissance tasks to discover hosts")
    }
}

fn view_mode_file(dir: &Path) -> PathBuf {
    dir.join("assets_view_mode")
}

fn load_view_mode(dir: &Path) -> ViewMode {
    match std::fs::read_to_string(view_mode_file(dir)) {
        Ok(s) if s.trim() == "list" => ViewMode::List,
        _ => ViewMode::Grid,
    }
}

fn save_view_mode(dir: &Path, mode: ViewMode) {
    let _ = std::fs::write(view_mode_file(dir), if mode == ViewMode::List { "list" } else { "grid" });
}

/// What a finished background action of the Assets tab reports.
enum Done {
    Info(String),
    Scope { n: usize, excluded: bool, ids: Vec<i64> },
}

/// State of the project's Assets tab.
#[derive(Default)]
pub struct AssetsState {
    by_project: HashMap<i64, Filters>,
    project: Option<i64>,
    view: ViewMode,
    view_loaded: bool,
    generation: u64,
    loader: Bg<AssetsData>,
    /// Exports and bulk scope changes run off the UI thread; one at a time.
    action: Bg<Done>,
    requested: Option<String>,
    dirty: bool,
    rows: Vec<HostRow>,
    total: i64,
    tags: Vec<String>,
    options: Options,
    search_edit: String,
    search_changed: Option<Instant>,
    selected: HashSet<i64>,
    add_host: Option<String>,
    delete_host: Option<i64>,
    save_picker: Option<(FilePicker, Vec<String>)>,
}

/// Reports a finished export or scope change. The events go out after the commit (the job is done).
fn poll_action(st: &mut AssetsState, cx: &mut AppCtx, project_id: i64) {
    match st.action.poll() {
        Some(Ok(Done::Info(msg))) => cx.info(msg),
        Some(Ok(Done::Scope { n, excluded, ids })) => {
            cx.info(format!("{} {} scope", plural(n, "host", "hosts"), if excluded { "excluded from" } else { "returned to" }));
            for host_id in ids {
                let _ = cx.bus.send(Event::HostUpdated { project_id, host_id });
            }
            st.dirty = true;
            st.selected.clear();
        }
        Some(Err(e)) => toast(cx, format!("{e:#}")),
        None => {}
    }
}

pub fn show_assets(st: &mut AssetsState, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    let ctx = ui.ctx().clone();
    if !st.view_loaded {
        st.view_loaded = true;
        st.view = load_view_mode(&cx.paths.data);
    }

    if st.generation != cx.generation {
        st.generation = cx.generation;
        st.dirty = true;
    }
    poll_action(st, cx, project_id);
    let mut f = std::mem::take(st.by_project.entry(project_id).or_default());
    if st.project != Some(project_id) {
        st.project = Some(project_id);
        st.selected.clear();
        st.rows.clear();
        st.total = 0;
        st.search_edit = f.search.clone();
        st.search_changed = None;
        st.dirty = true;
    }
    if let Some(t) = st.search_changed {
        match debounce_remaining(t, Instant::now()) {
            Some(wait) => ctx.request_repaint_after(wait),
            None => {
                f.search = st.search_edit.clone();
                st.search_changed = None;
            }
        }
    }

    // Load: whenever the filter changed or something happened to the project's hosts.
    let hf = f.to_host_filter();
    let key = format!("{hf:?}");
    if st.dirty || st.requested.as_deref() != Some(&key) {
        st.dirty = false;
        st.requested = Some(key);
        st.loader.start(cx, &ctx, move |c, _| load_assets(c, project_id, &hf));
    }
    if let Some(r) = st.loader.poll()
        && let Some(d) = cx.report(r)
    {
        st.selected.retain(|id| d.rows.iter().any(|r| r.host.id == *id));
        (st.rows, st.total, st.tags, st.options) = (d.rows, d.total, d.tags, d.options);
    }

    assets_header(st, cx, ui, &mut f, project_id);
    assets_selection_bar(st, cx, ui, project_id);
    assets_body(st, cx, ui, &mut f);
    assets_modals(st, cx, &ctx, project_id);

    st.by_project.insert(project_id, f);
}

fn filter_combo(ui: &mut egui::Ui, id: &str, all: &str, value: &mut String, options: &[String], label: impl Fn(&str) -> String) {
    let shown = if value.is_empty() { all.to_string() } else { label(value) };
    egui::ComboBox::from_id_salt(id).width(160.0).selected_text(shown).show_ui(ui, |ui| {
        ui.selectable_value(value, String::new(), all);
        for o in options {
            ui.selectable_value(value, o.clone(), label(o));
        }
    });
}

fn assets_header(st: &mut AssetsState, cx: &mut AppCtx, ui: &mut egui::Ui, f: &mut Filters, project_id: i64) {
    ui.horizontal_wrapped(|ui| {
        ui.heading(format!("Discovered Hosts ({})", st.total));
        let r = ui.add(egui::TextEdit::singleline(&mut st.search_edit).hint_text("Search hosts...").desired_width(220.0));
        if r.changed() {
            st.search_changed = Some(Instant::now());
        }
        if st.loader.busy() {
            ui.spinner();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let idle = !st.action.busy();
            if ui.add_enabled(idle, egui::Button::new("Export Services")).on_hover_text("Export service lists to project folder").clicked() {
                st.action.start(cx, ui.ctx(), move |c, _| {
                    let msg = projects::export_services(c, project_id).map_err(|e| anyhow::anyhow!("Failed to export services: {e:#}"))?;
                    Ok(Done::Info(if msg.is_empty() { "Services exported successfully".to_string() } else { msg }))
                });
            }
            if ui.button("Add Host").clicked() {
                st.add_host = Some(String::new());
            }
            let before = st.view;
            ui.selectable_value(&mut st.view, ViewMode::List, "List").on_hover_text("List View");
            ui.selectable_value(&mut st.view, ViewMode::Grid, "Grid").on_hover_text("Grid View");
            if st.view != before {
                save_view_mode(&cx.paths.data, st.view);
            }
        });
    });

    if !st.tags.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label("Filter by tag:");
            for tag in &st.tags {
                let on = f.tags.contains(tag);
                if ui.selectable_label(on, tag).clicked() {
                    if on {
                        f.tags.retain(|t| t != tag);
                    } else {
                        f.tags.push(tag.clone());
                    }
                }
            }
            if !f.tags.is_empty() && ui.link("Clear").clicked() {
                f.tags.clear();
            }
        });
    }

    ui.horizontal_wrapped(|ui| {
        ui.label("Filters:");
        egui::ComboBox::from_id_salt("assets_scope")
            .width(160.0)
            .selected_text(match f.scope {
                Scope::All => "Scope: All",
                Scope::Included => "In scope",
                Scope::Excluded => "Excluded",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut f.scope, Scope::All, "Scope: All");
                ui.selectable_value(&mut f.scope, Scope::Included, "In scope");
                ui.selectable_value(&mut f.scope, Scope::Excluded, "Excluded");
            });
        if !st.options.domain.is_empty() {
            filter_combo(ui, "assets_domain", "Domain: All", &mut f.domain, &st.options.domain, str::to_string);
        }
        if !st.options.smb.is_empty() {
            let label = |v: &str| match v {
                "true" => "Enabled".to_string(),
                "false" => "Disabled".to_string(),
                _ => "Unknown".to_string(),
            };
            filter_combo(ui, "assets_smb", "SMB Signing: All", &mut f.smb, &st.options.smb, label);
        }
        if !st.options.os.is_empty() {
            filter_combo(ui, "assets_os", "OS: All", &mut f.os, &st.options.os, str::to_string);
        }
        ui.add(egui::TextEdit::singleline(&mut f.port).hint_text("Search by port...").desired_width(130.0));
        if f.dropdowns_active() && ui.button("Clear filters").clicked() {
            f.clear_dropdowns();
        }
    });
    ui.add_space(4.0);
}

fn assets_selection_bar(st: &mut AssetsState, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    if st.selected.is_empty() {
        return;
    }
    let selected: Vec<&HostRow> = st.rows.iter().filter(|r| st.selected.contains(&r.host.id)).collect();
    let ips = exportable_ips(&selected);
    let exportable_ids: Vec<i64> = selected.iter().filter(|r| !r.host.excluded).map(|r| r.host.id).collect();
    let excluded_in_selection = selected.len() - exportable_ids.len();
    let any_in = !exportable_ids.is_empty();
    let any_out = excluded_in_selection > 0;
    let all_ids: Vec<i64> = selected.iter().map(|r| r.host.id).collect();

    let mut clear = false;
    let mut action: Option<&str> = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("{} selected", st.selected.len()));
            if ui.small_button("Clear").clicked() {
                clear = true;
            }
            if excluded_in_selection > 0 {
                ui.weak(format!("{} will not be exported", plural(excluded_in_selection, "excluded host in selection", "excluded hosts in selection")));
            }
            if ui
                .add_enabled(!ips.is_empty(), egui::Button::new(format!("Download IPs ({})", ips.len())))
                .on_hover_text("Download the selected in-scope IPs as a .txt file")
                .clicked()
            {
                action = Some("download");
            }
            if ui
                .add_enabled(!ips.is_empty(), egui::Button::new(format!("Save IPs to project ({})", ips.len())))
                .on_hover_text("Write the selected in-scope IPs to <project>/scope/targets.txt")
                .clicked()
            {
                action = Some("save");
            }
            if any_in
                && ui
                    .button(RichText::new("Exclude").color(DANGER))
                    .on_hover_text("Mark out of scope: no checklist or flow execution may target these hosts")
                    .clicked()
            {
                action = Some("exclude");
            }
            if any_out && ui.button(RichText::new("Include").color(SUCCESS)).on_hover_text("Return these hosts to scope").clicked() {
                action = Some("include");
            }
        });
    });
    ui.add_space(4.0);

    match action {
        Some("download") => {
            let name = format!("targets_project_{project_id}.txt");
            st.save_picker = Some((FilePicker::save(home_dir(), &name), ips));
        }
        Some("save") if !st.action.busy() => {
            let ids = exportable_ids.clone();
            st.action.start(cx, ui.ctx(), move |c, _| {
                projects::export_ips(c, project_id, Some(&ids)).map(Done::Info).map_err(|e| anyhow::anyhow!("Failed to export IPs: {e:#}"))
            });
        }
        Some(a @ ("exclude" | "include")) if !st.action.busy() => {
            let (excluded, ids) = (a == "exclude", all_ids.clone());
            st.action.start(cx, ui.ctx(), move |c, _| {
                let n = hosts::set_excluded(c, &ids, excluded).map_err(|e| anyhow::anyhow!("Failed to update scope: {e:#}"))?;
                Ok(Done::Scope { n, excluded, ids })
            });
        }
        _ => {}
    }
    if clear {
        st.selected.clear();
    }
}

fn smb_cell(ui: &mut egui::Ui, h: &rustabars::model::Host) {
    match smb_signing(h) {
        Some(true) => chip(ui, "Enabled", SUCCESS),
        Some(false) => chip(ui, "Disabled", DANGER),
        None => {
            ui.weak("—");
        }
    }
}

fn sort_header(ui: &mut egui::Ui, f: &mut Filters, label: &str, column: &'static str) {
    let arrow = match (f.sort == Some(column), f.desc) {
        (true, false) => " ▲",
        (true, true) => " ▼",
        _ => "",
    };
    if ui.add(egui::Label::new(RichText::new(format!("{label}{arrow}")).strong()).sense(egui::Sense::click())).clicked() {
        f.toggle_sort(column);
    }
}

fn assets_body(st: &mut AssetsState, cx: &mut AppCtx, ui: &mut egui::Ui, f: &mut Filters) {
    if st.rows.is_empty() {
        if st.loader.busy() {
            ui.spinner();
            return;
        }
        let (title, hint) = empty_state(!f.tags.is_empty(), !f.search.trim().is_empty());
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.label(title);
            ui.weak(hint);
            if !f.tags.is_empty() && ui.button("Clear tag filter").clicked() {
                f.tags.clear();
            }
        });
        return;
    }
    // Never let the list grow with its content: it must scroll itself so only visible rows are laid out.
    let avail = ui.available_height();
    let height = if avail.is_finite() && avail > 200.0 { avail } else { 600.0 };
    let mut open: Option<i64> = None;
    let mut delete: Option<i64> = None;
    let mut toggle: Option<i64> = None;
    let mut toggle_all = false;
    let all_selected = st.selected.len() == st.rows.len();

    match st.view {
        ViewMode::List => {
            TableBuilder::new(ui)
                .id_salt("assets_table")
                .striped(true)
                .max_scroll_height(height)
                .min_scrolled_height(0.0)
                .column(Column::exact(28.0))
                .column(Column::initial(200.0).at_least(80.0).resizable(true))
                .column(Column::initial(130.0).at_least(60.0).resizable(true))
                .column(Column::initial(120.0).at_least(60.0).resizable(true))
                .column(Column::initial(200.0).at_least(60.0).resizable(true))
                .column(Column::initial(110.0).at_least(60.0).resizable(true))
                .column(Column::initial(70.0).at_least(40.0))
                .column(Column::initial(80.0).at_least(40.0))
                .column(Column::initial(80.0).at_least(40.0))
                .column(Column::remainder().at_least(60.0))
                .header(22.0, |mut h| {
                    h.col(|ui| {
                        let mut all = all_selected;
                        if ui.checkbox(&mut all, "").on_hover_text("Select all").changed() {
                            toggle_all = true;
                        }
                    });
                    for (label, col) in [("Host", "host"), ("IP Address", "ip_address")] {
                        h.col(|ui| sort_header(ui, f, label, col));
                    }
                    h.col(|ui| {
                        ui.strong("Domain");
                    });
                    for (label, col) in [("OS", "os_info"), ("SMB Signing", "smb_signing"), ("Services", "service_count"), ("Activity", "execution_count"), ("Files", "file_count")] {
                        h.col(|ui| sort_header(ui, f, label, col));
                    }
                    h.col(|ui| {
                        ui.strong("Actions");
                    });
                })
                .body(|body| {
                    body.rows(24.0, st.rows.len(), |mut row| {
                        let r = &st.rows[row.index()];
                        let h = &r.host;
                        let mut checked = st.selected.contains(&h.id);
                        row.col(|ui| {
                            if ui.checkbox(&mut checked, "").on_hover_text("Select host").changed() {
                                toggle = Some(h.id);
                            }
                        });
                        row.col(|ui| {
                            if h.excluded {
                                ui.set_opacity(0.6);
                            }
                            if ui.link(display_name(h)).clicked() {
                                open = Some(h.id);
                            }
                            if h.excluded {
                                chip(ui, "Excluded", DANGER);
                            }
                        });
                        row.col(|ui| {
                            ui.monospace(h.ip_address.as_deref().filter(|s| !s.is_empty()).unwrap_or("-"));
                        });
                        row.col(|ui| match domain(h) {
                            Some(d) => chip(ui, d, PURPLE),
                            None => {
                                ui.weak("—");
                            }
                        });
                        row.col(|ui| {
                            ui.label(h.os_info.as_deref().filter(|s| !s.is_empty()).unwrap_or("Unknown"));
                        });
                        row.col(|ui| smb_cell(ui, h));
                        row.col(|ui| {
                            ui.label(r.services.len().to_string());
                        });
                        row.col(|ui| {
                            ui.label(format!("{} runs", r.execution_count));
                        });
                        row.col(|ui| {
                            ui.label(format!("{} files", r.file_count));
                        });
                        row.col(|ui| {
                            if ui.small_button("Delete").on_hover_text("Delete Host").clicked() {
                                delete = Some(h.id);
                            }
                        });
                    });
                });
        }
        ViewMode::Grid => {
            const CARD_H: f32 = 104.0;
            const GAP: f32 = 8.0;
            let cols = (((ui.available_width() + GAP) / (300.0 + GAP)).floor() as usize).max(1);
            let card_w = (ui.available_width() - GAP * (cols as f32 - 1.0)) / cols as f32;
            let nrows = st.rows.len().div_ceil(cols);
            egui::ScrollArea::vertical().id_salt("assets_grid").auto_shrink([false, true]).max_height(height).show_rows(
                ui,
                CARD_H + GAP,
                nrows,
                |ui, range| {
                    for ri in range {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = GAP;
                            for r in st.rows.iter().skip(ri * cols).take(cols) {
                                host_card(ui, r, card_w, CARD_H, st.selected.contains(&r.host.id), &mut open, &mut delete, &mut toggle);
                            }
                        });
                        ui.add_space(GAP);
                    }
                },
            );
        }
    }

    if toggle_all {
        if all_selected {
            st.selected.clear();
        } else {
            st.selected = st.rows.iter().map(|r| r.host.id).collect();
        }
    }
    if let Some(id) = toggle
        && !st.selected.remove(&id)
    {
        st.selected.insert(id);
    }
    if let Some(id) = open {
        cx.nav = Nav::Host(id);
    }
    if let Some(id) = delete {
        st.delete_host = Some(id);
    }
}

#[allow(clippy::too_many_arguments)]
fn host_card(ui: &mut egui::Ui, r: &HostRow, w: f32, h: f32, selected: bool, open: &mut Option<i64>, delete: &mut Option<i64>, toggle: &mut Option<i64>) {
    let host = &r.host;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    // The click target goes in first so the checkbox and the delete button added later win.
    let click = ui.interact(rect, egui::Id::unique(("host_card", host.id)), egui::Sense::click());
    let stroke = if host.excluded {
        egui::Stroke::new(1.0, DANGER.gamma_multiply(0.4))
    } else if click.hovered() {
        egui::Stroke::new(1.0, INFO)
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    ui.painter().rect(rect, 6.0, ui.visuals().faint_bg_color, stroke, egui::StrokeKind::Inside);
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(8.0)).layout(egui::Layout::top_down(egui::Align::Min)));
    if host.excluded {
        inner.set_opacity(0.6);
    }
    inner.horizontal(|ui| {
        let mut checked = selected;
        if ui.checkbox(&mut checked, "").on_hover_text("Select host").changed() {
            *toggle = Some(host.id);
        }
        ui.label(RichText::new(display_name(host)).strong());
        if host.excluded {
            chip(ui, "Excluded", DANGER);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Delete").on_hover_text("Delete Host").clicked() {
                *delete = Some(host.id);
            }
        });
    });
    if let Some(ip) = host.ip_address.as_deref().filter(|s| !s.is_empty()) {
        inner.label(ip);
    }
    inner.horizontal(|ui| {
        if let Some(os) = host.os_info.as_deref().filter(|s| !s.is_empty()) {
            ui.weak(os);
        }
        if let Some(d) = domain(host) {
            chip(ui, d, PURPLE);
        }
    });
    inner.weak(format!("{} services   {} runs   {} files", r.services.len(), r.execution_count, r.file_count));
    if click.clicked() {
        *open = Some(host.id);
    }
}

fn assets_modals(st: &mut AssetsState, cx: &mut AppCtx, ctx: &egui::Context, project_id: i64) {
    // Add Host
    if let Some(text) = st.add_host.as_mut() {
        let mut submit = false;
        let mut cancel = false;
        let r = egui::Modal::new(egui::Id::unique("add_host")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Add Host");
            ui.label("Enter Host IP (e.g. 192.168.1.10) or Hostname:");
            let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
            r.request_focus();
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            ui.horizontal(|ui| {
                submit |= ui.button("Add").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if widgets::modal_closed(ctx, &r) {
            cancel = true;
        }
        if submit {
            let ip = text.trim().to_string();
            st.add_host = None;
            if !ip.is_empty() {
                match hosts::create(&cx.conn, project_id, &json!({"ip_address": ip, "os_info": "Unknown"})) {
                    Ok(host_id) => {
                        cx.info("Host added");
                        let _ = cx.bus.send(Event::HostCreated { project_id, host_id });
                        st.dirty = true;
                    }
                    Err(e) => toast(cx, format!("Failed to add host: {e:#}")),
                }
            }
        } else if cancel {
            st.add_host = None;
        }
    }

    // Delete host
    if let Some(id) = st.delete_host {
        match widgets::confirm(ctx, "delete_host", "Are you sure you want to delete this host?") {
            Some(true) => {
                st.delete_host = None;
                match hosts::delete(&cx.conn, id) {
                    Ok(()) => {
                        cx.info("Host deleted");
                        st.selected.remove(&id);
                        let _ = cx.bus.send(Event::HostUpdated { project_id, host_id: id });
                        st.dirty = true;
                    }
                    Err(e) => toast(cx, format!("Failed to delete host: {e:#}")),
                }
            }
            Some(false) => st.delete_host = None,
            None => {}
        }
    }

    // Download IPs: pick a file, write it.
    if let Some((picker, ips)) = st.save_picker.as_mut() {
        match picker.show(ctx) {
            Some(PickResult::Chosen(path)) => {
                let text: String = ips.iter().map(|ip| format!("{ip}\n")).collect();
                match std::fs::write(&path, text) {
                    Ok(()) => cx.info(format!("Downloaded {} to {}", plural(ips.len(), "IP", "IPs"), path.display())),
                    Err(e) => toast(cx, format!("Failed to write {}: {e}", path.display())),
                }
                st.save_picker = None;
            }
            Some(PickResult::Cancelled) => st.save_picker = None,
            None => {}
        }
    }
}

// ================================================================ Host dashboard

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Tab {
    #[default]
    Overview,
    Timeline,
    Files,
}

struct TimelineItem {
    id: i64,
    version: i64,
    status: String,
    started_at: Option<String>,
}

struct Share {
    name: String,
    kind: String,
    readable: bool,
    writable: bool,
    file_count: i64,
    comment: String,
}

fn parse_shares(v: &Value) -> Vec<Share> {
    v.get("shares")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| Share {
                    name: text_of(s, "name").to_string(),
                    kind: Some(text_of(s, "type")).filter(|t| !t.is_empty()).unwrap_or("smb").to_uppercase(),
                    readable: s.get("is_readable").and_then(Value::as_bool).unwrap_or(false),
                    writable: s.get("is_writable").and_then(Value::as_bool).unwrap_or(false),
                    file_count: s.get("file_count").and_then(Value::as_i64).unwrap_or(0),
                    comment: text_of(s, "comment").to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

struct ExecView {
    id: i64,
    command: String,
    stdout: Vec<String>,
    stderr: Vec<String>,
    /// Still pending or running: the only state that can change under us.
    live: bool,
}

fn load_execution(c: &Connection, id: i64) -> anyhow::Result<ExecView> {
    let e = c.query_row("SELECT * FROM executions WHERE id = ?1 AND deleted_at IS NULL", [id], Execution::from_row)?;
    Ok(ExecView {
        id: e.id,
        command: e.command,
        stdout: e.stdout.as_deref().filter(|s| !s.is_empty()).map(|s| s.split('\n').map(String::from).collect()).unwrap_or_default(),
        stderr: e.stderr.as_deref().filter(|s| !s.is_empty()).map(|s| s.split('\n').map(String::from).collect()).unwrap_or_default(),
        live: matches!(e.status, ExecStatus::Pending | ExecStatus::Running),
    })
}

/// "Execution #N": newest first, so the newest entry has the highest number.
fn execution_number(len: usize, index: usize) -> usize {
    len - index
}

/// Script Scan button: Ok when enabled, Err(tooltip) when not.
fn script_scan_state(r: &HostRow, busy: bool) -> Result<&'static str, &'static str> {
    if r.host.excluded {
        Err("Host is excluded from scope — re-include it in the Assets tab")
    } else if r.services.is_empty() {
        Err("Discover services first")
    } else if busy {
        Err("Script scan is starting")
    } else {
        Ok("Run NSE script scan for this host")
    }
}

fn is_dir(node: &Value) -> bool {
    matches!(text_of(node, "type"), "directory" | "share") || node.get("children").is_some()
}

fn children_of(node: &Value) -> Option<&Map<String, Value>> {
    node.get("children").and_then(Value::as_object).filter(|m| !m.is_empty())
}

/// `term` is lower-case. Name or interest reason contains it.
fn node_matches(node: &Value, term: &str) -> bool {
    term.is_empty() || text_of(node, "name").to_lowercase().contains(term) || text_of(node, "interest_reason").to_lowercase().contains(term)
}

/// A child or grandchild name contains `term` (the React tree looks two levels down only).
fn has_matching_children(node: &Value, term: &str) -> bool {
    let name_has = |n: &Value| text_of(n, "name").to_lowercase().contains(term);
    children_of(node).is_some_and(|kids| kids.values().any(|c| name_has(c) || children_of(c).is_some_and(|gk| gk.values().any(name_has))))
}

fn extension(name: &str) -> String {
    if name.contains('.') { name.rsplit('.').next().unwrap_or("").to_lowercase() } else { String::new() }
}

/// One visible line of the file tree.
struct TreeRow<'a> {
    node: &'a Value,
    depth: usize,
    key: String,
    share: &'a str,
    remote_dir: String,
    writable: bool,
    dir: bool,
    has_children: bool,
    expanded: bool,
}

fn flatten_tree<'a>(tree: &'a Value, term: &str, only_share: Option<&str>, open: &HashMap<String, bool>) -> Vec<TreeRow<'a>> {
    let mut out = vec![];
    if let Some(shares) = tree.as_object() {
        for (share, node) in shares {
            if only_share.is_none_or(|s| s == share) {
                push_node(node, 0, share, share.clone(), "", false, term, open, &mut out);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_node<'a>(
    node: &'a Value,
    depth: usize,
    share: &'a str,
    key: String,
    remote: &str,
    parent_writable: bool,
    term: &str,
    open: &HashMap<String, bool>,
    out: &mut Vec<TreeRow<'a>>,
) {
    if !term.is_empty() && !node_matches(node, term) && !has_matching_children(node, term) {
        return;
    }
    let kids = children_of(node);
    let dir = is_dir(node);
    let writable = parent_writable || node.get("is_writable").and_then(Value::as_bool).unwrap_or(false);
    let expanded = dir && kids.is_some() && open.get(&key).copied().unwrap_or(depth < 2);
    out.push(TreeRow { node, depth, key: key.clone(), share, remote_dir: remote.to_string(), writable, dir, has_children: kids.is_some(), expanded });
    if let (true, Some(kids)) = (expanded, kids) {
        for (name, child) in kids {
            let child_remote = if remote.is_empty() { name.clone() } else { format!("{remote}/{name}") };
            push_node(child, depth + 1, share, format!("{key}\u{1}{name}"), &child_remote, writable, term, open, out);
        }
    }
}

/// Lines (0-based indices) that contain `query`, case-insensitive; every line for an empty query.
fn filter_lines(lines: &[String], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return (0..lines.len()).collect();
    }
    let q = query.to_lowercase();
    lines.iter().enumerate().filter(|(_, l)| l.to_lowercase().contains(&q)).map(|(i, _)| i).collect()
}

struct Viewer {
    name: String,
    ext: String,
    truncated: bool,
    lines: Vec<String>,
    search: String,
    shown: Vec<usize>,
    shown_for: String,
    copied: Option<Instant>,
}

struct CredModal {
    domain: String,
    username: String,
    password: String,
    source: String,
    domain_name: Option<String>,
}

enum TreeAction {
    View { id: i64, name: String },
    Download(i64),
    Upload { share: String, remote_dir: String },
    Toggle(String, bool),
}

struct TreeData {
    tree: Value,
    shares: Value,
}

#[derive(Default)]
pub struct State {
    host_id: Option<i64>,
    generation: u64,
    /// egui frame the screen last drew in; a gap means the user left and came back.
    seen_frame: Option<u64>,
    host: Option<HostRow>,
    tab: Tab,
    timeline: Vec<TimelineItem>,
    selected_exec: Option<ExecView>,
    output_modal: bool,
    fullscreen: bool,
    tree: Value,
    shares: Vec<Share>,
    tree_bg: Bg<TreeData>,
    refresh_requested: bool,
    selected_share: Option<String>,
    file_search: String,
    open: HashMap<String, bool>,
    /// (file id, host id, job). Survive a host switch so no result is lost.
    downloads: Vec<(i64, i64, Bg<i64>)>,
    uploads: Vec<Bg<String>>,
    upload_picker: Option<(FilePicker, String, String)>,
    viewer: Option<Viewer>,
    creds: Option<CredModal>,
    scan_busy: bool,
}

impl State {
    fn reset(&mut self, id: i64) {
        let (downloads, uploads) = (std::mem::take(&mut self.downloads), std::mem::take(&mut self.uploads));
        *self = State { host_id: Some(id), generation: self.generation, downloads, uploads, seen_frame: self.seen_frame, ..Default::default() };
    }

    fn load_host(&mut self, cx: &mut AppCtx, id: i64) {
        match hosts::get(&cx.conn, id) {
            Ok(h) => self.host = Some(h),
            Err(e) => {
                self.host = None;
                toast(cx, format!("Failed to load host: {e:#}"));
            }
        }
    }

    fn load_timeline(&mut self, cx: &mut AppCtx, id: i64) {
        let Some(v) = cx.report(hosts::timeline(&cx.conn, id, 500)) else { return };
        self.timeline = v
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| TimelineItem {
                        id: e.get("id").and_then(Value::as_i64).unwrap_or(0),
                        version: e.get("version").and_then(Value::as_i64).unwrap_or(0),
                        status: text_of(e, "status").to_string(),
                        started_at: e.get("started_at").and_then(Value::as_str).map(String::from),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(sel) = self.selected_exec.as_ref().filter(|e| e.live).map(|e| e.id) {
            self.select_execution(cx, sel);
        }
    }

    fn select_execution(&mut self, cx: &mut AppCtx, id: i64) {
        if let Some(e) = cx.report(load_execution(&cx.conn, id).map_err(|e| e.context("Failed to load execution"))) {
            self.selected_exec = Some(e);
        }
    }

    fn start_tree(&mut self, cx: &AppCtx, ctx: &egui::Context, id: i64) {
        self.tree_bg.start(cx, ctx, move |c, _| Ok(TreeData { tree: files::tree(c, id)?, shares: files::list_shares(c, id)? }));
    }
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::Host(id) = cx.nav else { return };
    let ctx = ui.ctx().clone();

    // Coming back to the page (even to the same host) is a fresh mount: open forms and modals go.
    let frame = ctx.cumulative_frame_nr();
    let remounted = widgets::remounted(st.seen_frame, frame);
    let new_host = st.host_id != Some(id) || remounted;
    if new_host {
        st.reset(id);
    }
    st.seen_frame = Some(frame);
    // Reload on a new host or whenever the bus saw anything (cx.generation).
    if new_host || st.generation != cx.generation {
        st.generation = cx.generation;
        st.load_host(cx, id);
        st.load_timeline(cx, id);
        st.start_tree(cx, &ctx, id);
    }
    poll_jobs(st, cx, &ctx, id);

    let Some(host) = st.host.as_ref() else {
        ui.heading("Host");
        ui.label("Failed to load host");
        if ui.button("Back to dashboard").clicked() {
            cx.nav = Nav::Dashboard;
        }
        return;
    };
    let project_id = host.host.project_id;

    dashboard_header(st, cx, ui, id);

    ui.horizontal(|ui| {
        for (tab, label) in [(Tab::Overview, "Overview"), (Tab::Timeline, "Timeline"), (Tab::Files, "Files")] {
            ui.selectable_value(&mut st.tab, tab, label);
        }
    });
    ui.separator();

    match st.tab {
        Tab::Overview => overview_tab(st, ui),
        Tab::Timeline => timeline_tab(st, cx, ui),
        Tab::Files => files_tab(st, cx, ui, &ctx, id),
    }

    dashboard_modals(st, cx, &ctx, id, project_id);
}

/// Collects finished background work: tree and shares, downloads, uploads.
fn poll_jobs(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, id: i64) {
    if let Some(r) = st.tree_bg.poll() {
        let user = std::mem::take(&mut st.refresh_requested);
        match r {
            Ok(d) => {
                st.tree = d.tree;
                st.shares = parse_shares(&d.shares);
                if user {
                    cx.info("Shares refreshed");
                }
            }
            Err(e) if user => toast(cx, format!("Failed to refresh shares: {e:#}")),
            Err(_) => {} // Files might not exist.
        }
    }
    let mut reload = false;
    let mut msgs: Vec<Result<String, String>> = vec![];
    st.downloads.retain_mut(|(_, host, bg)| match bg.poll() {
        Some(Ok(_)) => {
            msgs.push(Ok("File downloaded to project directory".to_string()));
            reload |= *host == id;
            false
        }
        Some(Err(e)) => {
            msgs.push(Err(format!("{e:#}")));
            false
        }
        None => bg.busy(),
    });
    st.uploads.retain_mut(|bg| match bg.poll() {
        Some(Ok(m)) => {
            msgs.push(Ok(m));
            false
        }
        Some(Err(e)) => {
            msgs.push(Err(format!("{e:#}")));
            false
        }
        None => bg.busy(),
    });
    for m in msgs {
        match m {
            Ok(m) => cx.info(m),
            Err(e) => toast(cx, e),
        }
    }
    if reload {
        st.start_tree(cx, ctx, id);
    }
}

fn dashboard_header(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, id: i64) {
    let Some(r) = st.host.as_ref() else { return };
    let h = &r.host;
    let scan = script_scan_state(r, st.scan_busy);
    let mut back = false;
    let mut run_scan = false;
    ui.horizontal_wrapped(|ui| {
        back = ui.button("< Back").on_hover_text("Back to the project's Assets tab").clicked();
        ui.heading(display_name(h));
        if let Some(ip) = h.ip_address.as_deref().filter(|s| !s.is_empty()) {
            ui.label(ip);
        }
        if let Some(os) = h.os_info.as_deref().filter(|s| !s.is_empty()) {
            ui.label(os);
        }
        chip(ui, &h.status, if h.status == "up" { SUCCESS } else { WARN });
        match smb_signing(h) {
            Some(true) => chip(ui, "SMB Signing: Enabled", SUCCESS),
            Some(false) => chip(ui, "SMB Signing: Disabled", DANGER),
            None => {}
        }
        if h.excluded {
            chip(ui, "Excluded from scope", DANGER);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let hint = match scan {
                Ok(t) | Err(t) => t,
            };
            run_scan = ui.add_enabled(scan.is_ok(), egui::Button::new("Script Scan")).on_hover_text(hint).on_disabled_hover_text(hint).clicked();
        });
    });
    ui.add_space(4.0);
    let project_id = h.project_id;
    if back {
        cx.nav = Nav::Project(project_id);
        cx.open_tab = Some("assets");
    }
    if run_scan {
        st.scan_busy = true;
        match start_script_scan(cx, project_id, id) {
            Ok(exec_id) => {
                cx.info("Script scan started");
                st.load_timeline(cx, id);
                st.tab = Tab::Timeline;
                st.select_execution(cx, exec_id);
            }
            Err(e) => toast(cx, format!("Failed to start script scan: {e:#}")),
        }
        st.scan_busy = false;
    }
}

/// Python `launch_host_script_scan`: runs the project's "Host Script Scan" item on this host
/// with the per-host nmap command as override (timing 4, no extra args). Returns the run id.
fn start_script_scan(cx: &AppCtx, project_id: i64, host_id: i64) -> anyhow::Result<i64> {
    cx.engine.start(script_scan_request(&cx.conn, project_id, host_id)?)
}

/// Python validates first (open mapped services, not excluded) and only then creates the
/// group and item, so the command is built before the item.
fn script_scan_request(c: &Connection, project_id: i64, host_id: i64) -> anyhow::Result<ExecRequest> {
    let (_, command) = script_scanner::host_script_scan_command(c, host_id, None, 4, "")?;
    let item_id = script_scanner::host_script_scan_item(c, project_id)?;
    Ok(ExecRequest {
        item_id,
        host_id: Some(host_id),
        variables: Map::new(),
        stdin: None,
        flow_execution_id: None,
        flow_step_index: None,
        timeout_override: None,
        command_override: Some(command),
    })
}

fn overview_tab(st: &mut State, ui: &mut egui::Ui) {
    let Some(r) = st.host.as_ref() else { return };
    let h = &r.host;
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        ui.heading(format!("Services ({})", r.services.len()));
        if r.services.is_empty() {
            ui.weak("No services discovered");
        } else {
            egui::ScrollArea::vertical().id_salt("host_services").auto_shrink([false, true]).show_rows(ui, 40.0, r.services.len(), |ui, range| {
                for s in &r.services[range] {
                    // Top-aligned: in a centred row the state chip stretches to the row height.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                        ui.set_min_height(36.0);
                        let port = RichText::new(format!("{}/{}", s.port, s.protocol)).monospace().color(INFO).strong();
                        ui.add_sized([72.0, 18.0], egui::Label::new(port));
                        chip(ui, &s.state, if s.state == "open" { SUCCESS } else { Color32::GRAY });
                        ui.vertical(|ui| {
                            ui.label(RichText::new(s.name.as_deref().filter(|n| !n.is_empty()).unwrap_or("unknown")).strong());
                            let product = s.product.as_deref().unwrap_or("");
                            let version = s.version.as_deref().unwrap_or("");
                            if !product.is_empty() || !version.is_empty() {
                                ui.weak(format!("{product} {version}").trim());
                            }
                        });
                    });
                }
            });
        }

        let ui = &mut cols[1];
        ui.heading("Details");
        egui::Grid::new("host_details").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
            for (label, value) in [
                ("Hostname", h.hostname.as_deref()),
                ("FQDN", h.fqdn.as_deref()),
                ("Domain", domain(h)),
                ("IP address", h.ip_address.as_deref()),
                ("OS", h.os_info.as_deref()),
            ] {
                ui.weak(label);
                ui.label(value.filter(|s| !s.is_empty()).unwrap_or("—"));
                ui.end_row();
            }
            ui.weak("Tags");
            ui.horizontal_wrapped(|ui| {
                let tags: Vec<&str> = h.tags.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                if tags.is_empty() {
                    ui.label("—");
                }
                for t in tags {
                    chip(ui, t, INFO);
                }
            });
            ui.end_row();
            ui.weak("Discovered");
            ui.label(&h.discovered_at);
            ui.end_row();
        });
        if let Some(notes) = h.notes.as_deref().filter(|s| !s.is_empty()) {
            ui.add_space(6.0);
            ui.weak("Notes");
            ui.label(notes);
        }
    });
}

fn timeline_tab(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let mut pick: Option<i64> = None;
    let selected = st.selected_exec.as_ref().map(|e| e.id);
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        ui.heading("Execution History");
        let n = st.timeline.len();
        egui::ScrollArea::vertical().id_salt("host_timeline").auto_shrink([false, true]).show_rows(ui, 44.0, n, |ui, range| {
            for i in range {
                let e = &st.timeline[i];
                ui.horizontal(|ui| {
                    ui.set_min_height(40.0);
                    match e.status.as_str() {
                        "completed" => dot(ui, SUCCESS),
                        "failed" => dot(ui, DANGER),
                        "running" => dot(ui, INFO),
                        _ => dot(ui, Color32::GRAY),
                    }
                    let when = e.started_at.as_deref().unwrap_or("Pending");
                    let label = format!("Execution #{}   v{}\n{when}", execution_number(n, i), e.version);
                    if ui.selectable_label(selected == Some(e.id), label).clicked() {
                        pick = Some(e.id);
                    }
                });
            }
        });

        let ui = &mut cols[1];
        match st.selected_exec.as_ref() {
            None => {
                ui.heading("Select an execution");
                ui.weak("Click an execution to view details");
            }
            Some(e) => {
                let number = st.timeline.iter().position(|t| t.id == e.id).map(|i| execution_number(n, i) as i64).unwrap_or(e.id);
                ui.heading(format!("Execution #{number}"));
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.weak("Command:");
                    ui.label(RichText::new(&e.command).monospace().color(INFO));
                });
                ui.horizontal(|ui| {
                    ui.label("Output:");
                    if ui.small_button("Maximize").on_hover_text("Maximize Output").clicked() {
                        st.output_modal = true;
                    }
                });
                output_lines(ui, "host_exec_out", &e.stdout, 260.0);
                if !e.stderr.is_empty() {
                    ui.colored_label(DANGER, "Errors:");
                    output_lines(ui, "host_exec_err", &e.stderr, 120.0);
                }
            }
        }
    });
    if let Some(id) = pick {
        st.select_execution(cx, id);
    }
}

/// Monospace output, only the visible lines are laid out. "No output" when empty.
fn output_lines(ui: &mut egui::Ui, id: &str, lines: &[String], max_height: f32) {
    if lines.is_empty() {
        ui.weak("No output");
        return;
    }
    let h = ui.text_style_height(&egui::TextStyle::Monospace);
    egui::ScrollArea::both().id_salt(id).max_height(max_height).auto_shrink([false, true]).show_rows(ui, h, lines.len(), |ui, range| {
        for l in &lines[range] {
            ui.add(egui::Label::new(RichText::new(l).monospace()).extend());
        }
    });
}

fn files_tab(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, ctx: &egui::Context, id: i64) {
    // Shares card
    ui.horizontal(|ui| {
        ui.heading("Discovered Shares");
        chip(ui, &st.shares.len().to_string(), INFO);
        let busy = st.tree_bg.busy();
        if ui.add_enabled(!busy, egui::Button::new("Refresh")).clicked() {
            st.refresh_requested = true;
            st.start_tree(cx, ctx, id);
        }
        if busy {
            ui.spinner();
        }
        if !st.uploads.is_empty() {
            ui.spinner();
            ui.label(format!("Uploading ({})...", st.uploads.len()));
        }
    });
    if st.shares.is_empty() {
        ui.weak("No shares discovered yet — run smbmap, netexec, or showmount to discover shares");
    } else {
        let mut pick: Option<Option<String>> = None;
        for chunk in st.shares.chunks(3) {
            ui.columns(3, |cols| {
                for (i, s) in chunk.iter().enumerate() {
                    let on = st.selected_share.as_deref() == Some(&s.name);
                    let ui = &mut cols[i];
                    let frame = egui::Frame::group(ui.style()).stroke(if on { egui::Stroke::new(1.5, INFO) } else { ui.visuals().widgets.noninteractive.bg_stroke });
                    let r = frame
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&s.name).strong());
                                chip(ui, &s.kind, if s.kind == "NFS" { SUCCESS } else { INFO });
                            });
                            ui.horizontal(|ui| {
                                ui.label(if s.readable { RichText::new("Read").color(SUCCESS) } else { RichText::new("No Read").weak() });
                                ui.label(if s.writable { RichText::new("Write").color(WARN) } else { RichText::new("No Write").weak() });
                                if s.file_count > 0 {
                                    ui.weak(format!("{} files", s.file_count));
                                }
                            });
                            if !s.comment.is_empty() {
                                ui.add(egui::Label::new(RichText::new(&s.comment).small().weak()).truncate());
                            }
                        })
                        .response;
                    if ui.interact(r.rect, egui::Id::unique(("host_share", &s.name)), egui::Sense::click()).clicked() {
                        pick = Some(if on { None } else { Some(s.name.clone()) });
                    }
                }
            });
        }
        if let Some(p) = pick {
            st.selected_share = p;
        }
    }
    ui.separator();

    // File browser
    ui.horizontal(|ui| {
        ui.heading(match &st.selected_share {
            Some(s) => format!("Files in {s}"),
            None => "All Discovered Files".to_string(),
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::TextEdit::singleline(&mut st.file_search).hint_text("Search files...").desired_width(200.0));
            if ui.button("SMB Credentials").clicked() {
                let c = files::resolve_smb_credentials(&cx.conn, id).ok();
                st.creds = Some(match c {
                    Some(c) => CredModal { domain: c.domain, username: c.username, password: c.password, source: c.source, domain_name: c.domain_name },
                    None => CredModal { domain: String::new(), username: String::new(), password: String::new(), source: "unresolved".into(), domain_name: None },
                });
            }
            if st.selected_share.is_some() && ui.button("Show All").clicked() {
                st.selected_share = None;
            }
        });
    });

    let term = st.file_search.to_lowercase();
    let rows = flatten_tree(&st.tree, &term, st.selected_share.as_deref(), &st.open);
    if rows.is_empty() {
        let empty = st.tree.as_object().is_none_or(|m| m.is_empty());
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            if empty {
                ui.label("No files discovered yet");
                ui.weak("Run SMB/NFS enumeration to discover files");
            } else {
                ui.label("No files match the search");
            }
        });
        return;
    }
    let downloading: HashSet<i64> = st.downloads.iter().map(|(id, _, _)| *id).collect();
    let mut actions: Vec<TreeAction> = vec![];
    let h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    egui::ScrollArea::vertical().id_salt("host_tree").auto_shrink([false, false]).show_rows(ui, h, rows.len(), |ui, range| {
        for row in &rows[range] {
            tree_row(ui, row, &term, &downloading, &mut actions);
        }
    });
    drop(rows);
    for a in actions {
        match a {
            TreeAction::Toggle(key, open) => {
                st.open.insert(key, open);
            }
            TreeAction::View { id: file_id, name } => match files::view_text(&cx.conn, &cx.paths, file_id) {
                Ok((content, truncated)) => {
                    let lines: Vec<String> = content.split('\n').map(String::from).collect();
                    st.viewer = Some(Viewer {
                        ext: extension(&name),
                        name,
                        truncated,
                        shown: (0..lines.len()).collect(),
                        lines,
                        search: String::new(),
                        shown_for: String::new(),
                        copied: None,
                    });
                }
                Err(e) => toast(cx, format!("{e:#}")),
            },
            TreeAction::Download(file_id) => {
                let mut bg = Bg::default();
                bg.start(cx, ctx, move |c, paths| download_file(c, paths, file_id));
                st.downloads.push((file_id, id, bg));
            }
            TreeAction::Upload { share, remote_dir } => {
                st.upload_picker = Some((FilePicker::open(home_dir()), share, remote_dir));
            }
        }
    }
}

fn tree_row(ui: &mut egui::Ui, row: &TreeRow, term: &str, downloading: &HashSet<i64>, actions: &mut Vec<TreeAction>) {
    let node = row.node;
    let name = text_of(node, "name");
    let interesting = node.get("is_interesting").and_then(Value::as_bool).unwrap_or(false);
    let matched = !term.is_empty() && node_matches(node, term);
    let file_id = node.get("id").and_then(Value::as_i64);
    let is_file = !row.dir && file_id.is_some();
    let fill = if interesting {
        WARN.gamma_multiply(0.12)
    } else if matched {
        INFO.gamma_multiply(0.08)
    } else {
        Color32::TRANSPARENT
    };
    egui::Frame::new().fill(fill).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(row.depth as f32 * 16.0);
            if row.has_children {
                if ui.small_button(if row.expanded { "v" } else { ">" }).clicked() {
                    actions.push(TreeAction::Toggle(row.key.clone(), !row.expanded));
                }
            } else {
                ui.add_space(22.0);
            }
            let color = if interesting {
                WARN
            } else if text_of(node, "type") == "share" {
                INFO
            } else if row.dir {
                WARN.gamma_multiply(0.8)
            } else {
                ui.visuals().text_color()
            };
            let mut text = RichText::new(name).color(color);
            if interesting {
                text = text.strong();
            }
            if ui.add(egui::Label::new(text).sense(egui::Sense::click())).clicked() && row.has_children {
                actions.push(TreeAction::Toggle(row.key.clone(), !row.expanded));
            }
            if let Some(d) = node.get("last_modified").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                ui.weak(d);
            }
            let size = format_size(node.get("size").and_then(Value::as_i64));
            if !size.is_empty() {
                ui.weak(size);
            }
            if interesting {
                chip(ui, text_of(node, "interest_reason"), WARN);
            }
            let ext = extension(name);
            let has_local = !text_of(node, "local_path").is_empty();
            if let (true, true, Some(id)) = (is_file && has_local && files::TEXT_EXTENSIONS.contains(&ext.as_str()), true, file_id)
                && ui.small_button("View").on_hover_text("View file content").clicked()
            {
                actions.push(TreeAction::View { id, name: name.to_string() });
            }
            if let (true, Some(id)) = (is_file, file_id) {
                if downloading.contains(&id) {
                    ui.spinner();
                } else if ui.small_button("Download").on_hover_text("Download from share").clicked() {
                    actions.push(TreeAction::Download(id));
                }
            }
            if row.dir && row.writable && ui.small_button("Upload").on_hover_text("Upload file to this directory").clicked() {
                actions.push(TreeAction::Upload { share: row.share.to_string(), remote_dir: row.remote_dir.clone() });
            }
        });
    });
}

fn creds_for(c: &Connection, host_id: i64) -> anyhow::Result<files::SmbCreds> {
    let creds = files::resolve_smb_credentials(c, host_id)?;
    if creds.username.is_empty() {
        anyhow::bail!("No SMB credentials configured. Set credentials in Files tab settings or configure AD domain variables.");
    }
    Ok(creds)
}

/// Downloads one discovered file with smbclient and records the local copy (blocking).
fn download_file(c: &Connection, paths: &Paths, file_id: i64) -> anyhow::Result<i64> {
    let f = files::file_details(c, file_id)?;
    let host_id = f.get("host_id").and_then(Value::as_i64).unwrap_or(0);
    let creds = creds_for(c, host_id)?;
    let dir = text_of(&f, "path").trim_matches('/');
    let name = text_of(&f, "name");
    let remote = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
    let domain = Some(creds.domain.as_str()).filter(|d| !d.is_empty());
    let local = files::fetch_smb(c, paths, host_id, text_of(&f, "share_name"), &remote, &creds.username, &creds.password, domain)?;
    files::record_download(c, file_id, &local)?;
    Ok(file_id)
}

fn upload_file(c: &Connection, paths: &Paths, host_id: i64, share: &str, remote_dir: &str, local: &Path) -> anyhow::Result<String> {
    let creds = creds_for(c, host_id)?;
    let domain = Some(creds.domain.as_str()).filter(|d| !d.is_empty());
    files::upload_smb(c, paths, host_id, share, remote_dir, local, &creds.username, &creds.password, domain)?;
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(format!("Uploaded {name} to //{share}"))
}

fn dashboard_modals(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, host_id: i64, project_id: i64) {
    // Upload file picker
    if let Some((picker, share, remote_dir)) = st.upload_picker.as_mut() {
        match picker.show(ctx) {
            Some(PickResult::Chosen(path)) => {
                let (share, remote_dir) = (share.clone(), remote_dir.clone());
                st.upload_picker = None;
                let mut bg = Bg::default();
                bg.start(cx, ctx, move |c, paths| upload_file(c, paths, host_id, &share, &remote_dir, &path));
                st.uploads.push(bg);
            }
            Some(PickResult::Cancelled) => st.upload_picker = None,
            None => {}
        }
    }

    // Execution output (maximize)
    if st.output_modal {
        if let Some(e) = st.selected_exec.as_ref() {
            let mut close = false;
            let screen = ctx.content_rect();
            let fullscreen = st.fullscreen;
            let r = egui::Modal::new(egui::Id::unique("host_output_modal")).show(ctx, |ui| {
                let (w, h) = if fullscreen { (screen.width() - 40.0, screen.height() - 40.0) } else { (screen.width() * 0.8, screen.height() * 0.8) };
                ui.set_width(w);
                ui.set_height(h);
                ui.horizontal(|ui| {
                    ui.heading(format!("Execution Output #{}", e.id));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui.button("Close").clicked();
                        let tip = if fullscreen { "Exit fullscreen" } else { "Fullscreen" };
                        if ui.selectable_label(fullscreen, "\u{26F6}").on_hover_text(tip).clicked() {
                            st.fullscreen = !fullscreen;
                        }
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(e.stdout.join("\n"));
                        }
                    });
                });
                ui.label(RichText::new(&e.command).monospace().color(INFO));
                ui.separator();
                let err_h = if e.stderr.is_empty() { 0.0 } else { 140.0 };
                output_lines(ui, "host_modal_out", &e.stdout, (h - 80.0 - err_h).max(100.0));
                if !e.stderr.is_empty() {
                    ui.colored_label(DANGER, "Errors:");
                    output_lines(ui, "host_modal_err", &e.stderr, 120.0);
                }
            });
            if close || widgets::modal_closed(ctx, &r) {
                st.output_modal = false;
                st.fullscreen = false;
            }
        } else {
            st.output_modal = false;
        }
    }

    // Text file viewer
    if let Some(v) = st.viewer.as_mut() {
        let mut close = false;
        let screen = ctx.content_rect();
        let r = egui::Modal::new(egui::Id::unique("host_text_viewer")).show(ctx, |ui| {
            ui.set_width((screen.width() * 0.7).min(900.0));
            ui.horizontal_wrapped(|ui| {
                ui.heading(&v.name);
                if !v.ext.is_empty() {
                    chip(ui, &format!(".{}", v.ext), Color32::GRAY);
                }
                if v.truncated {
                    chip(ui, "Truncated (1 MB limit)", WARN);
                }
                ui.weak(format!("{} lines", v.lines.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("Close").clicked();
                    if ui.button("Copy").on_hover_text("Copy content").clicked() {
                        ui.ctx().copy_text(v.lines.join("\n"));
                        v.copied = Some(Instant::now());
                    }
                    if v.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                        ui.colored_label(SUCCESS, "Copied");
                        ui.ctx().request_repaint_after(Duration::from_millis(500));
                    }
                    ui.add(egui::TextEdit::singleline(&mut v.search).hint_text("Search...").desired_width(180.0));
                });
            });
            ui.separator();
            if v.shown_for != v.search {
                v.shown = filter_lines(&v.lines, &v.search);
                v.shown_for = v.search.clone();
            }
            let h = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::both().id_salt("host_viewer").max_height((screen.height() * 0.7).max(200.0)).auto_shrink([false, true]).show_rows(
                ui,
                h,
                v.shown.len(),
                |ui, range| {
                    for &i in &v.shown[range] {
                        let text = if v.lines[i].is_empty() { " " } else { v.lines[i].as_str() };
                        ui.horizontal(|ui| {
                            ui.add_sized([44.0, h], egui::Label::new(RichText::new((i + 1).to_string()).monospace().weak()));
                            let mut t = RichText::new(text).monospace();
                            if !v.search.is_empty() {
                                t = t.background_color(WARN.gamma_multiply(0.2));
                            }
                            ui.add(egui::Label::new(t).extend());
                        });
                    }
                },
            );
        });
        if close || widgets::modal_closed(ctx, &r) {
            st.viewer = None;
        }
    }

    // SMB credentials
    if let Some(c) = st.creds.as_mut() {
        let mut close = false;
        let mut save = false;
        let r = egui::Modal::new(egui::Id::unique("host_smb_creds")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("SMB Credentials");
            ui.label("Credentials used for downloading files from and uploading files to SMB shares.");
            match (c.source.as_str(), c.domain_name.as_deref()) {
                ("auto", name) => {
                    ui.colored_label(SUCCESS, format!("Auto-resolved from {} domain variables", name.unwrap_or("")));
                }
                ("project", _) => {
                    ui.colored_label(INFO, "Using project-level SMB credentials");
                }
                ("none", _) => {
                    ui.colored_label(WARN, "No credentials found. Enter manually below.");
                }
                _ => {}
            }
            egui::Grid::new("smb_cred_grid").num_columns(2).show(ui, |ui| {
                ui.label("Domain (optional)");
                ui.add(egui::TextEdit::singleline(&mut c.domain).hint_text("WORKGROUP"));
                ui.end_row();
                ui.label("Username");
                ui.add(egui::TextEdit::singleline(&mut c.username).hint_text("admin"));
                ui.end_row();
                ui.label("Password");
                ui.add(egui::TextEdit::singleline(&mut c.password).password(true).hint_text("••••••••"));
                ui.end_row();
            });
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if save {
            let creds = json!({"username": c.username, "password": c.password, "domain": c.domain});
            st.creds = None;
            match projects::set_smb_credentials(&cx.conn, project_id, &creds) {
                Ok(()) => cx.info("Credentials saved"),
                Err(e) => toast(cx, format!("Failed to save credentials: {e:#}")),
            }
        } else if close || widgets::modal_closed(ctx, &r) {
            st.creds = None;
        }
    }
}

// ================================================================ tests

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::db::open_memory;

    fn project(c: &Connection) -> i64 {
        c.execute("INSERT INTO projects (name) VALUES ('p')", []).unwrap();
        c.last_insert_rowid()
    }

    fn ids(rows: &[HostRow]) -> Vec<String> {
        rows.iter().map(|r| r.host.ip_address.clone().unwrap_or_default()).collect()
    }

    #[test]
    fn script_scan_request_validates_before_creating_item() {
        let c = open_memory().unwrap();
        let p = project(&c);
        let host = |ip: &str| {
            c.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, ?2)", rusqlite::params![p, ip]).unwrap();
            c.last_insert_rowid()
        };
        // Only an unmapped service: error, and no group or item is created.
        let h = host("10.0.0.9");
        hosts::add_service(&c, h, &json!({"port": 9999, "name": "weird"})).unwrap();
        assert!(script_scan_request(&c, p, h).is_err());
        let n = |t: &str| c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((n("checklist_groups"), n("checklist_items")), (0, 0));
        // A mapped service gives the item, the host and the override command.
        let h2 = host("10.0.0.5");
        hosts::add_service(&c, h2, &json!({"port": 22, "name": "ssh"})).unwrap();
        let r = script_scan_request(&c, p, h2).unwrap();
        assert_eq!((n("checklist_groups"), n("checklist_items")), (1, 1));
        assert_eq!(r.host_id, Some(h2));
        let cmd = r.command_override.unwrap();
        assert!(cmd.starts_with("nmap -sV --script ") && cmd.contains("-p 22 10.0.0.5 -T4"), "{cmd}");
    }

    #[test]
    fn f29_filters_per_project() {
        let mut st = AssetsState::default();
        st.by_project.entry(1).or_default().os = "Linux".into();
        st.by_project.entry(2).or_default().scope = Scope::Excluded;
        assert_eq!(st.by_project[&1].os, "Linux");
        assert_eq!(st.by_project[&1].scope, Scope::All);
        assert_eq!(st.by_project[&2].os, "");
        assert_eq!(st.by_project[&2].scope, Scope::Excluded);
    }

    #[test]
    fn filters_map_to_host_filter_and_clear_keeps_tags_and_search() {
        let mut f = Filters {
            search: "  dc  ".into(),
            tags: vec!["smb".into()],
            scope: Scope::Included,
            domain: "corp".into(),
            smb: "false".into(),
            os: "Windows".into(),
            port: "445".into(),
            ..Default::default()
        };
        let hf = f.to_host_filter();
        assert_eq!(hf.search.as_deref(), Some("dc"));
        assert_eq!(hf.tags, vec!["smb".to_string()]);
        assert_eq!(hf.excluded, Some(false));
        assert_eq!((hf.domain.as_deref(), hf.smb_signing.as_deref(), hf.os_info.as_deref()), (Some("corp"), Some("false"), Some("Windows")));
        assert_eq!(hf.port, Some(445));
        assert_eq!(hf.limit, 0, "no row cap");
        assert!(f.dropdowns_active());
        f.clear_dropdowns();
        assert!(!f.dropdowns_active());
        assert_eq!(f.search, "  dc  ");
        assert_eq!(f.tags.len(), 1);
        f.port = "abc".into();
        assert_eq!(f.to_host_filter().port, None);
    }

    #[test]
    fn sort_toggle_cycle() {
        let mut f = Filters::default();
        f.toggle_sort("host");
        assert_eq!((f.sort, f.desc), (Some("host"), false));
        f.toggle_sort("host");
        assert!(f.desc);
        f.toggle_sort("host");
        assert!(!f.desc);
        f.toggle_sort("os_info");
        assert_eq!((f.sort, f.desc), (Some("os_info"), false));
    }

    #[test]
    fn f22_numeric_ip_sort() {
        let c = open_memory().unwrap();
        let p = project(&c);
        for ip in ["10.0.0.10", "10.0.0.2", "9.1.1.1", "10.0.0.1"] {
            hosts::create(&c, p, &json!({"ip_address": ip})).unwrap();
        }
        let mut f = Filters::default();
        f.toggle_sort("ip_address");
        let (rows, total) = hosts::list(&c, p, &f.to_host_filter()).unwrap();
        assert_eq!(total, 4);
        assert_eq!(ids(&rows), ["9.1.1.1", "10.0.0.1", "10.0.0.2", "10.0.0.10"]);
        f.toggle_sort("ip_address");
        let (rows, _) = hosts::list(&c, p, &f.to_host_filter()).unwrap();
        assert_eq!(ids(&rows), ["10.0.0.10", "10.0.0.2", "10.0.0.1", "9.1.1.1"]);
    }

    #[test]
    fn f27_no_row_cap() {
        let c = open_memory().unwrap();
        let p = project(&c);
        for i in 0..250 {
            hosts::create(&c, p, &json!({"ip_address": format!("10.1.{}.{}", i / 250, i % 250 + 1)})).unwrap();
        }
        let (rows, total) = hosts::list(&c, p, &Filters::default().to_host_filter()).unwrap();
        assert_eq!((rows.len(), total), (250, 250));
    }

    #[test]
    fn exportable_ips_numeric_unique_in_scope() {
        let c = open_memory().unwrap();
        let p = project(&c);
        for ip in ["10.0.0.10", "10.0.0.2", "10.0.0.5"] {
            hosts::create(&c, p, &json!({"ip_address": ip})).unwrap();
        }
        hosts::create(&c, p, &json!({"hostname": "noip"})).unwrap();
        let (mut rows, _) = hosts::list(&c, p, &HostFilter::default()).unwrap();
        for r in rows.iter_mut().filter(|r| r.host.ip_address.as_deref() == Some("10.0.0.5")) {
            r.host.excluded = true;
        }
        let dup = rows[0].clone();
        rows.push(dup);
        let refs: Vec<&HostRow> = rows.iter().collect();
        assert_eq!(exportable_ips(&refs), ["10.0.0.2", "10.0.0.10"]);
    }

    #[test]
    fn debounce_waits_300ms() {
        let t = Instant::now();
        assert!(debounce_remaining(t, t).is_some());
        assert!(debounce_remaining(t, t + Duration::from_millis(299)).is_some());
        assert!(debounce_remaining(t, t + Duration::from_millis(300)).is_none());
    }

    #[test]
    fn empty_state_messages() {
        assert_eq!(empty_state(true, true).0, "No hosts with selected tags");
        assert_eq!(empty_state(false, true).0, "No matching hosts found");
        assert_eq!(empty_state(false, false).0, "No hosts discovered yet");
    }

    #[test]
    fn view_mode_persisted() {
        let dir = std::env::temp_dir().join(format!("rustabars-ui-hosts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_view_mode(&dir), ViewMode::Grid);
        save_view_mode(&dir, ViewMode::List);
        assert_eq!(load_view_mode(&dir), ViewMode::List);
        save_view_mode(&dir, ViewMode::Grid);
        assert_eq!(load_view_mode(&dir), ViewMode::Grid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(None), "");
        assert_eq!(format_size(Some(0)), "");
        assert_eq!(format_size(Some(512)), "512 B");
        assert_eq!(format_size(Some(1536)), "1.5 KB");
        assert_eq!(format_size(Some(5 * 1024 * 1024)), "5.0 MB");
        assert_eq!(format_size(Some(3 * 1024 * 1024 * 1024 * 1024)), "3.0 TB");
    }

    #[test]
    fn script_scan_button_states() {
        let c = open_memory().unwrap();
        let p = project(&c);
        let id = hosts::create(&c, p, &json!({"ip_address": "10.0.0.1"})).unwrap();
        let mut r = hosts::get(&c, id).unwrap();
        assert_eq!(script_scan_state(&r, false), Err("Discover services first"));
        hosts::add_service(&c, id, &json!({"port": 80, "name": "http"})).unwrap();
        r = hosts::get(&c, id).unwrap();
        assert!(script_scan_state(&r, false).is_ok());
        assert!(script_scan_state(&r, true).is_err());
        r.host.excluded = true;
        assert!(script_scan_state(&r, false).unwrap_err().contains("excluded"));
    }

    #[test]
    fn timeline_numbers_newest_highest() {
        assert_eq!(execution_number(3, 0), 3);
        assert_eq!(execution_number(3, 2), 1);
    }

    fn sample_tree() -> Value {
        json!({
            "C$": {"name": "C$", "type": "share", "is_writable": true, "children": {
                "docs": {"name": "docs", "type": "directory", "children": {
                    "pw.txt": {"id": 1, "name": "pw.txt", "type": "file", "size": 10, "is_interesting": true, "interest_reason": "password", "local_path": "/x"},
                    "deep": {"name": "deep", "type": "directory", "children": {
                        "a.log": {"id": 2, "name": "a.log", "type": "file"}
                    }}
                }},
                "readme.md": {"id": 3, "name": "readme.md", "type": "file"}
            }},
            "IPC$": {"name": "IPC$", "type": "share", "children": {}}
        })
    }

    #[test]
    fn tree_node_actions() {
        let tree = sample_tree();
        let open = HashMap::new();
        // Depth < 2 is expanded: share (0) and docs (1) show their children; "deep" (2) stays closed.
        let rows = flatten_tree(&tree, "", None, &open);
        let names: Vec<&str> = rows.iter().map(|r| text_of(r.node, "name")).collect();
        assert_eq!(names, ["C$", "docs", "pw.txt", "deep", "readme.md", "IPC$"]);
        assert!(rows[0].expanded && rows[1].expanded && !rows[3].expanded);
        // Writable cascades from the share; remote dir is relative to the share root.
        assert!(rows[1].writable && rows[3].writable);
        assert_eq!((rows[0].remote_dir.as_str(), rows[1].remote_dir.as_str(), rows[3].remote_dir.as_str()), ("", "docs", "docs/deep"));
        assert!(!rows[5].writable);
        // A toggled directory opens.
        let mut open = HashMap::new();
        open.insert(rows[3].key.clone(), true);
        assert_eq!(flatten_tree(&tree, "", None, &open).len(), 7);
        // Share filter.
        let one = flatten_tree(&tree, "", Some("IPC$"), &HashMap::new());
        assert_eq!(one.len(), 1);
        assert!(is_dir(one[0].node) && !one[0].has_children);
    }

    #[test]
    fn tree_search_matches_name_reason_and_two_levels_down() {
        let tree = sample_tree();
        let rows = flatten_tree(&tree, "pw", None, &HashMap::new());
        let names: Vec<&str> = rows.iter().map(|r| text_of(r.node, "name")).collect();
        // The share qualifies through a grandchild, docs through its child, the file by name.
        assert_eq!(names, ["C$", "docs", "pw.txt"]);
        // The interest reason matches the node itself (React only looks at names below it).
        assert!(node_matches(&tree["C$"]["children"]["docs"]["children"]["pw.txt"], "password"));
        assert!(flatten_tree(&tree, "nothing", None, &HashMap::new()).is_empty());
        // Only children and grandchildren count: a.log is a grandchild of docs, not of C$.
        assert!(has_matching_children(&tree["C$"]["children"]["docs"], "a.log"));
        assert!(!has_matching_children(&tree["C$"], "a.log"));
    }

    #[test]
    fn text_viewer_filter() {
        let lines: Vec<String> = ["alpha", "Beta", "gamma", "BETA two"].map(String::from).to_vec();
        assert_eq!(filter_lines(&lines, ""), [0, 1, 2, 3]);
        assert_eq!(filter_lines(&lines, "beta"), [1, 3]);
        assert!(filter_lines(&lines, "zzz").is_empty());
        assert_eq!(extension("Report.TXT"), "txt");
        assert_eq!(extension("noext"), "");
    }

    #[test]
    fn shares_parse_with_defaults() {
        let v = json!({"shares": [
            {"id": 1, "name": "C$", "type": "smb", "is_readable": true, "is_writable": false, "file_count": 4, "comment": "root"},
            {"name": "data", "access_level": "unknown", "type": "nfs"},
        ]});
        let s = parse_shares(&v);
        assert_eq!(s.len(), 2);
        assert!(s[0].readable && !s[0].writable);
        assert_eq!((s[0].kind.as_str(), s[0].file_count, s[0].comment.as_str()), ("SMB", 4, "root"));
        assert_eq!(s[1].kind, "NFS");
        assert!(!s[1].readable);
        assert!(parse_shares(&json!({})).is_empty());
    }

    #[test]
    fn credentials_save_roundtrip() {
        let c = open_memory().unwrap();
        let p = project(&c);
        let id = hosts::create(&c, p, &json!({"ip_address": "10.0.0.1"})).unwrap();
        let creds = json!({"username": "u", "password": "pw", "domain": "D"});
        projects::update(&c, p, &json!({"extra_data": {"project_path": "/work"}})).unwrap();
        projects::set_smb_credentials(&c, p, &creds).unwrap();
        // The other extra_data keys survive the save.
        assert_eq!(projects::get(&c, p).unwrap().extra_data["project_path"], "/work");
        let got = files::resolve_smb_credentials(&c, id).unwrap();
        assert_eq!((got.username.as_str(), got.password.as_str(), got.domain.as_str(), got.source.as_str()), ("u", "pw", "D", "project"));
    }

    #[test]
    fn execution_loaded_with_lines() {
        let c = open_memory().unwrap();
        let p = project(&c);
        let host = hosts::create(&c, p, &json!({"ip_address": "10.0.0.1"})).unwrap();
        let item = {
            c.execute("INSERT INTO checklist_groups (project_id, name) VALUES (?1, 'g')", [p]).unwrap();
            let g = c.last_insert_rowid();
            c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (?1, 'i', 'echo')", [g]).unwrap();
            c.last_insert_rowid()
        };
        c.execute(
            "INSERT INTO executions (item_id, host_id, status, command, stdout, stderr) VALUES (?1, ?2, 'completed', 'echo hi', 'a\nb', 'oops')",
            rusqlite::params![item, host],
        )
        .unwrap();
        let e = load_execution(&c, c.last_insert_rowid()).unwrap();
        assert_eq!((e.command.as_str(), e.stdout.len(), e.stderr.as_slice()), ("echo hi", 2, ["oops".to_string()].as_slice()));
        assert!(!e.live);
        let t = hosts::timeline(&c, host, 50).unwrap();
        assert_eq!(t.as_array().unwrap().len(), 1);
    }
}
