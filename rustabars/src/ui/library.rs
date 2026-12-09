//! Library screen (`Nav::Library`): checklist templates, flow templates and library
//! variables, plus whole-library import/export. Owned by Task 34.
//!
//! Ports `Library.jsx`. Imports and exports run on a blocking worker with their own
//! connection and report back over a channel; single-row edits use the UI connection.

use super::widgets::{self, FilePicker, PickResult};
use super::bulk_delete::{BulkDelete, BulkKind};
use super::{AppCtx, Nav};
use anyhow::{Context, Result, anyhow};
use eframe::egui::{self, Color32, RichText};
use rusqlite::Connection;
use rustabars::model::{ChecklistGroup, Flow, LibraryVariable};
use rustabars::{checklists, db, flows, library, variables};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

const ACCENT: Color32 = Color32::from_rgb(96, 165, 250);
const PURPLE: Color32 = Color32::from_rgb(192, 132, 252);

// ------------------------------------------------------------------ pure logic

/// A variable value as the table shows it: strings raw, anything else as JSON.
pub fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Text fields of the add / edit variable row.
pub struct VarForm {
    pub key: String,
    pub value: String,
    pub var_type: String,
    pub description: String,
}

impl VarForm {
    pub fn new() -> Self {
        Self { key: String::new(), value: String::new(), var_type: "string".into(), description: String::new() }
    }

    pub fn from_var(v: &LibraryVariable) -> Self {
        Self {
            key: v.key.clone(),
            value: value_text(&v.value),
            var_type: v.var_type.clone(),
            description: v.description.clone().unwrap_or_default(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.key.is_empty() { Err("Variable key is required".into()) } else { Ok(()) }
    }

    /// Patch for `library_update`. An unchanged value text keeps the stored JSON value.
    pub fn patch(&self, orig: &LibraryVariable) -> Value {
        let value = if self.value == value_text(&orig.value) { orig.value.clone() } else { json!(self.value) };
        json!({"key": self.key, "value": value, "var_type": self.var_type, "description": self.description})
    }
}

impl Default for VarForm {
    fn default() -> Self {
        Self::new()
    }
}

/// Default file names of the exports (UTC date, like the React app).
pub struct ExportNames {
    date: String,
}

impl ExportNames {
    pub fn today() -> Self {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Self { date: civil_date(secs) }
    }
    pub fn library(&self) -> String {
        format!("full_library_export_{}.json", self.date)
    }
    pub fn flows(&self) -> String {
        format!("flow_library_export_{}.json", self.date)
    }
    pub fn flow(&self, id: i64) -> String {
        format!("flow_template_{id}_{}.json", self.date)
    }
    pub fn variables(&self) -> String {
        format!("variables_library_export_{}.json", self.date)
    }
}

/// `YYYY-MM-DD` (UTC) of a Unix timestamp (days-to-civil algorithm).
fn civil_date(unix_secs: u64) -> String {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

// ------------------------------------------------------------------ background jobs

/// Result text of a finished import/export, plus warnings to list.
struct Outcome {
    text: String,
    warnings: Vec<String>,
}

impl Outcome {
    fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), warnings: Vec::new() }
    }
}

type Work = Box<dyn FnOnce(&mut Connection) -> Result<Outcome> + Send>;

/// Runs `work` on a blocking worker with its own connection.
fn spawn_job(cx: &AppCtx, ctx: &egui::Context, work: Work) -> mpsc::Receiver<std::result::Result<Outcome, String>> {
    let (tx, rx) = mpsc::channel();
    let db_file = cx.paths.db_file();
    let ctx = ctx.clone();
    cx.rt.spawn_blocking(move || {
        let r = db::open(&db_file).and_then(|mut c| work(&mut c)).map_err(|e| format!("{e:#}"));
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    rx
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| anyhow!("Invalid JSON content: {e}"))
}

/// Pretty JSON, two-space indent.
fn write_json(path: &Path, v: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(v)?).with_context(|| format!("Cannot write {}", path.display()))
}

fn start_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

// ------------------------------------------------------------------ state

#[derive(Default, Clone, Copy, PartialEq)]
enum Tab {
    #[default]
    Checklists,
    Flows,
    Variables,
}

/// What a file picker was opened for.
#[derive(Clone, Copy)]
enum Pick {
    ImportLibrary,
    ExportLibrary,
    ImportChecklists,
    ExportChecklists(Option<i64>),
    ImportFlows,
    ExportFlows(Option<i64>),
    ImportVariables,
    ExportVariables,
}

impl Pick {
    fn is_import(self) -> bool {
        matches!(self, Pick::ImportLibrary | Pick::ImportChecklists | Pick::ImportFlows | Pick::ImportVariables)
    }
}

#[derive(Clone, Copy)]
enum Delete {
    Group(i64),
    Flow(i64),
    Var(i64),
}

enum Create {
    Group,
    Flow,
}

/// "Enter template name" modal.
struct Prompt {
    kind: Create,
    text: String,
    focused: bool,
}

struct GroupRow {
    group: ChecklistGroup,
    /// All items, trashed ones included.
    items: usize,
}

struct FlowRow {
    flow: Flow,
    steps: usize,
}

#[derive(Default)]
pub struct State {
    tab: Tab,
    /// Generation the lists were loaded at.
    loaded: Option<u64>,
    dirty: bool,
    /// The window lost focus; reload when it comes back (templates change elsewhere).
    was_unfocused: bool,
    groups: Vec<GroupRow>,
    flows: Vec<FlowRow>,
    vars: Vec<LibraryVariable>,
    /// Warnings of the last import (the success text goes through `cx.info`).
    warnings: Vec<String>,
    prompt: Option<Prompt>,
    confirm: Option<Delete>,
    bulk: Option<BulkDelete>,
    picker: Option<(FilePicker, Pick)>,
    job: Option<mpsc::Receiver<std::result::Result<Outcome, String>>>,
    /// The list reload running off the UI thread.
    load: Option<mpsc::Receiver<Result<Lists>>>,
    new_var: Option<VarForm>,
    edit_var: Option<(i64, VarForm)>,
}

enum Act {
    OpenGroup(i64),
    OpenFlow(i64),
    NewGroup,
    NewFlow,
    AddVar,
    Pick(Pick),
    Delete(Delete),
    BulkDelete,
    GroupFlag(i64, &'static str, bool),
    GroupSpeed(i64, &'static str),
    FlowFlag(i64, &'static str, bool),
    VarDefault(i64, bool),
    SaveNewVar,
    CancelNewVar,
    EditVar(i64),
    SaveEditVar,
    CancelEditVar,
}

// ------------------------------------------------------------------ screen

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    poll_job(st, cx, &ctx);
    if ui.input(|i| i.focused) {
        if std::mem::take(&mut st.was_unfocused) {
            st.dirty = true;
        }
    } else {
        st.was_unfocused = true;
    }
    if st.dirty || st.loaded != Some(cx.generation) {
        reload(st, cx, &ctx);
    }
    poll_load(st, cx);

    let mut act = None;
    header(st, ui, &mut act);
    if !st.warnings.is_empty() {
        let mut dismiss = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            dismiss = ui.small_button("Dismiss warnings").clicked();
            for w in st.warnings.iter().take(50) {
                ui.colored_label(Color32::YELLOW, w);
            }
            if st.warnings.len() > 50 {
                ui.weak(format!("... and {} more warnings", st.warnings.len() - 50));
            }
        });
        if dismiss {
            st.warnings.clear();
        }
    }
    ui.horizontal(|ui| {
        ui.selectable_value(&mut st.tab, Tab::Checklists, "Checklist Templates");
        ui.selectable_value(&mut st.tab, Tab::Flows, "Flow Templates");
        ui.selectable_value(&mut st.tab, Tab::Variables, "Variables");
    });
    ui.separator();
    let busy = st.job.is_some();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match st.tab {
        Tab::Checklists => group_tab(st, ui, busy, &mut act),
        Tab::Flows => flow_tab(st, ui, busy, &mut act),
        Tab::Variables => variable_tab(st, ui, busy, &mut act),
    });

    modals(st, cx, &ctx);
    if let Some(a) = act {
        apply(st, cx, a);
    }
}

fn poll_job(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(rx) = &st.job else { return };
    match rx.try_recv() {
        Ok(Ok(done)) => {
            st.job = None;
            cx.info(done.text);
            st.warnings = done.warnings;
            st.dirty = true;
        }
        Ok(Err(e)) => {
            st.job = None;
            cx.toasts.push(e);
        }
        Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
        Err(mpsc::TryRecvError::Disconnected) => {
            st.job = None;
            cx.toasts.push("The import/export task stopped unexpectedly".into());
        }
    }
}

/// The three lists of the screen.
struct Lists {
    groups: Vec<GroupRow>,
    flows: Vec<FlowRow>,
    vars: Vec<LibraryVariable>,
}

fn read_lists(c: &rusqlite::Connection) -> Result<Lists> {
    // list_groups also returns trashed library groups; the screen hides them.
    let groups: Vec<GroupRow> = checklists::list_groups(c, None)?
        .into_iter()
        .filter(|(g, _)| !g.is_trashed)
        .map(|(group, items)| GroupRow { group, items: items.len() })
        .collect();
    let flows: Vec<FlowRow> = flows::list(c, None)?
        .into_iter()
        .map(|flow| {
            let steps = flows::get(c, flow.id).map_or(0, |f| f.steps.len());
            FlowRow { flow, steps }
        })
        .collect();
    Ok(Lists { groups, flows, vars: variables::library_list(c)? })
}

/// Reads the lists on a blocking task (a big library has many flows to count); the result is
/// applied by [`poll_load`]. A newer request replaces an older one still running.
fn reload(st: &mut State, cx: &AppCtx, ctx: &egui::Context) {
    st.dirty = false;
    st.loaded = Some(cx.generation);
    let (tx, rx) = mpsc::channel();
    let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
    cx.rt.spawn_blocking(move || {
        let _ = tx.send(rustabars::db::open(&db_file).and_then(|c| read_lists(&c)));
        ctx.request_repaint();
    });
    st.load = Some(rx);
}

fn poll_load(st: &mut State, cx: &mut AppCtx) {
    let Some(rx) = &st.load else { return };
    match rx.try_recv() {
        Ok(Ok(l)) => {
            st.load = None;
            (st.groups, st.flows, st.vars) = (l.groups, l.flows, l.vars);
        }
        Ok(Err(e)) => {
            st.load = None;
            cx.toasts.push(format!("{e:#}"));
        }
        Err(mpsc::TryRecvError::Disconnected) => st.load = None,
        Err(mpsc::TryRecvError::Empty) => {}
    }
}

fn header(st: &mut State, ui: &mut egui::Ui, act: &mut Option<Act>) {
    let busy = st.job.is_some();
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.heading("Library");
            ui.weak("Manage global templates for checklists, flows, and variables");
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled(!busy, egui::Button::new("Export Library")).clicked() {
                *act = Some(Act::Pick(Pick::ExportLibrary));
            }
            if ui.add_enabled(!busy, egui::Button::new("Import Library")).clicked() {
                *act = Some(Act::Pick(Pick::ImportLibrary));
            }
            if busy {
                ui.spinner();
                ui.weak("Working...");
            }
        });
    });
    ui.add_space(6.0);
}

// ------------------------------------------------------------------ cards

fn speed_badge(ui: &mut egui::Ui, profile: &str) {
    let (label, color) = match profile {
        "stealth" => ("Stealth", Color32::from_rgb(96, 165, 250)),
        "fast" => ("Fast", Color32::from_rgb(251, 146, 60)),
        _ => ("Default", Color32::from_rgb(74, 222, 128)),
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.15))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(label).small().color(color)));
}

/// `n` cards in as many columns as fit; `card` draws one given its content width.
fn card_grid(ui: &mut egui::Ui, salt: &str, n: usize, mut card: impl FnMut(&mut egui::Ui, usize, f32)) {
    let gap = 12.0;
    let avail = ui.available_width();
    let cols = ((avail + gap) / (360.0 + gap)).floor().max(1.0) as usize;
    let width = ((avail - gap * (cols - 1) as f32) / cols as f32 - 28.0).max(200.0);
    egui::Grid::new(("library_cards", salt)).spacing([gap, gap]).show(ui, |ui| {
        for i in 0..n {
            // Grid cells lay out left to right; a card stacks its rows top to bottom.
            ui.vertical(|ui| card(ui, i, width));
            if (i + 1) % cols == 0 {
                ui.end_row();
            }
        }
    });
}

fn flag_row(ui: &mut egui::Ui, default: bool, domain: bool, mut set: impl FnMut(&'static str, bool)) {
    let mut d = default;
    if ui.checkbox(&mut d, RichText::new("Default").small().color(if default { ACCENT } else { Color32::GRAY })).changed() {
        set("is_default_import", d);
    }
    let mut a = domain;
    if ui.checkbox(&mut a, RichText::new("Domain Based").small().color(if domain { PURPLE } else { Color32::GRAY })).changed() {
        set("requires_auth", a);
    }
}

fn group_tab(st: &State, ui: &mut egui::Ui, busy: bool, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        if ui.button("+ Create Checklist Template").clicked() {
            *act = Some(Act::NewGroup);
        }
        if ui.add_enabled(!busy, egui::Button::new("Import JSON")).clicked() {
            *act = Some(Act::Pick(Pick::ImportChecklists));
        }
        if ui.add_enabled(!busy, egui::Button::new("Export All")).clicked() {
            *act = Some(Act::Pick(Pick::ExportChecklists(None)));
        }
        if ui.button("Delete...").clicked() {
            *act = Some(Act::BulkDelete);
        }
    });
    ui.add_space(8.0);
    if st.groups.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| ui.weak("No checklist templates found. Create one to get started."));
        return;
    }
    card_grid(ui, "groups", st.groups.len(), |ui, i, width| {
        let row = &st.groups[i];
        let g = &row.group;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(width);
            let title = ui.add(egui::Label::new(RichText::new(&g.name).strong().size(16.0)).sense(egui::Sense::click()).truncate());
            if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *act = Some(Act::OpenGroup(g.id));
            }
            ui.weak(g.description.as_deref().filter(|d| !d.is_empty()).unwrap_or("No description"));
            ui.horizontal(|ui| {
                if ui.small_button("Open").clicked() {
                    *act = Some(Act::OpenGroup(g.id));
                }
                if ui.add_enabled(!busy, egui::Button::new("Export JSON").small()).clicked() {
                    *act = Some(Act::Pick(Pick::ExportChecklists(Some(g.id))));
                }
                if ui.small_button("Delete").clicked() {
                    *act = Some(Act::Delete(Delete::Group(g.id)));
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.weak(format!("{} items", row.items));
                ui.weak("|");
                ui.weak("Global Template");
            });
            ui.horizontal_wrapped(|ui| {
                flag_row(ui, g.is_default_import, g.requires_auth, |field, v| *act = Some(Act::GroupFlag(g.id, field, v)));
                egui::ComboBox::from_id_salt(("speed", g.id)).width(80.0).selected_text(g.speed_profile.as_str()).show_ui(ui, |ui| {
                    for (v, l) in [("stealth", "Stealth"), ("default", "Default"), ("fast", "Fast")] {
                        if ui.selectable_label(g.speed_profile == v, l).clicked() && g.speed_profile != v {
                            *act = Some(Act::GroupSpeed(g.id, v));
                        }
                    }
                });
                speed_badge(ui, &g.speed_profile);
            });
        });
    });
}

fn flow_tab(st: &State, ui: &mut egui::Ui, busy: bool, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        if ui.button("+ Create Flow Template").clicked() {
            *act = Some(Act::NewFlow);
        }
        if ui.add_enabled(!busy, egui::Button::new("Import JSON")).clicked() {
            *act = Some(Act::Pick(Pick::ImportFlows));
        }
        if ui.add_enabled(!busy, egui::Button::new("Export All")).clicked() {
            *act = Some(Act::Pick(Pick::ExportFlows(None)));
        }
        if ui.button("Delete...").clicked() {
            *act = Some(Act::BulkDelete);
        }
    });
    ui.add_space(8.0);
    if st.flows.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| ui.weak("No flow templates found. Create one to get started."));
        return;
    }
    card_grid(ui, "flows", st.flows.len(), |ui, i, width| {
        let row = &st.flows[i];
        let f = &row.flow;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(width);
            let title = ui.add(egui::Label::new(RichText::new(&f.name).strong().size(16.0)).sense(egui::Sense::click()).truncate());
            if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *act = Some(Act::OpenFlow(f.id));
            }
            ui.weak(f.description.as_deref().filter(|d| !d.is_empty()).unwrap_or("No description"));
            ui.horizontal(|ui| {
                if ui.small_button("Open").clicked() {
                    *act = Some(Act::OpenFlow(f.id));
                }
                if ui.add_enabled(!busy, egui::Button::new("Export JSON").small()).clicked() {
                    *act = Some(Act::Pick(Pick::ExportFlows(Some(f.id))));
                }
                if ui.small_button("Delete").clicked() {
                    *act = Some(Act::Delete(Delete::Flow(f.id)));
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.weak(format!("{} steps", row.steps));
                ui.weak("|");
                ui.weak("Global Template");
            });
            ui.horizontal_wrapped(|ui| {
                flag_row(ui, f.is_default_import, f.requires_auth, |field, v| *act = Some(Act::FlowFlag(f.id, field, v)));
            });
        });
    });
}

// ------------------------------------------------------------------ variables tab

fn type_combo(ui: &mut egui::Ui, id: i64, ty: &mut String) {
    egui::ComboBox::from_id_salt(("var_type", id)).width(70.0).selected_text(ty.as_str()).show_ui(ui, |ui| {
        ui.selectable_value(ty, "string".to_string(), "string");
        ui.selectable_value(ty, "file".to_string(), "file");
    });
}

fn var_form_cells(ui: &mut egui::Ui, id: i64, f: &mut VarForm, mono_key: bool) {
    let key = egui::TextEdit::singleline(&mut f.key).hint_text("Variable Key").desired_width(160.0);
    ui.add(if mono_key { key.font(egui::TextStyle::Monospace) } else { key });
    type_combo(ui, id, &mut f.var_type);
    ui.add(egui::TextEdit::multiline(&mut f.value).hint_text("Value").desired_rows(1).desired_width(260.0));
    ui.add(egui::TextEdit::singleline(&mut f.description).hint_text("Description").desired_width(180.0));
}

fn variable_tab(st: &mut State, ui: &mut egui::Ui, busy: bool, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        if ui.button("+ Add Variable").clicked() {
            *act = Some(Act::AddVar);
        }
        if ui.add_enabled(!busy, egui::Button::new("Import JSON")).clicked() {
            *act = Some(Act::Pick(Pick::ImportVariables));
        }
        if ui.add_enabled(!busy, egui::Button::new("Export All")).clicked() {
            *act = Some(Act::Pick(Pick::ExportVariables));
        }
        if ui.button("Delete...").clicked() {
            *act = Some(Act::BulkDelete);
        }
    });
    ui.add_space(8.0);
    let adding = st.new_var.is_some();
    if st.vars.is_empty() && !adding {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| ui.weak("No library variables defined. Add one to create a default variable template."));
        return;
    }
    egui::Grid::new("library_vars").striped(true).spacing([14.0, 8.0]).show(ui, |ui| {
        for h in ["Key", "Type", "Value", "Description", "Default", "Actions"] {
            ui.label(RichText::new(h).strong());
        }
        ui.end_row();
        if let Some(f) = &mut st.new_var {
            var_form_cells(ui, 0, f, false);
            ui.label("-");
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    *act = Some(Act::SaveNewVar);
                }
                if ui.button("Cancel").clicked() {
                    *act = Some(Act::CancelNewVar);
                }
            });
            ui.end_row();
        }
        for v in &st.vars {
            match &mut st.edit_var {
                Some((id, f)) if *id == v.id => {
                    var_form_cells(ui, v.id, f, true);
                    let mut d = v.is_default_import;
                    if ui.checkbox(&mut d, "").changed() {
                        *act = Some(Act::VarDefault(v.id, d));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            *act = Some(Act::SaveEditVar);
                        }
                        if ui.button("Cancel").clicked() {
                            *act = Some(Act::CancelEditVar);
                        }
                    });
                }
                _ => {
                    ui.label(RichText::new(&v.key).monospace().color(ACCENT));
                    let ty = RichText::new(&v.var_type).small();
                    ui.label(if v.var_type == "file" { ty.color(ACCENT) } else { ty.weak() });
                    let text = value_text(&v.value);
                    ui.scope(|ui| {
                        ui.set_max_width(320.0);
                        ui.add(egui::Label::new(&text).truncate()).on_hover_text(&text);
                    });
                    ui.weak(v.description.as_deref().filter(|d| !d.is_empty()).unwrap_or("-"));
                    let mut d = v.is_default_import;
                    if ui.checkbox(&mut d, "").changed() {
                        *act = Some(Act::VarDefault(v.id, d));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Edit").clicked() {
                            *act = Some(Act::EditVar(v.id));
                        }
                        if ui.button("Delete").clicked() {
                            *act = Some(Act::Delete(Delete::Var(v.id)));
                        }
                    });
                }
            }
            ui.end_row();
        }
    });
}

// ------------------------------------------------------------------ modals

/// Shows whichever of the file picker, prompt, delete confirmation and bulk modal is open.
fn modals(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    if let Some((picker, what)) = st.picker.as_mut() {
        let what = *what;
        match picker.show(ctx) {
            Some(PickResult::Chosen(path)) => {
                st.picker = None;
                start_job(st, cx, ctx, what, path);
            }
            Some(PickResult::Cancelled) => st.picker = None,
            None => {}
        }
    }
    if let Some(p) = st.prompt.as_mut() {
        match prompt_modal(ctx, p) {
            Some(true) => {
                if let Some(p) = st.prompt.take() {
                    create(st, cx, p);
                }
            }
            Some(false) => st.prompt = None,
            None => {}
        }
    }
    if let Some(d) = st.confirm {
        let text = match d {
            Delete::Group(_) => "Are you sure you want to delete this template?",
            Delete::Flow(_) => "Are you sure you want to delete this flow template?",
            Delete::Var(_) => "Are you sure you want to delete this variable?",
        };
        match widgets::confirm(ctx, "library_delete", text) {
            Some(true) => {
                st.confirm = None;
                delete_one(st, cx, d);
            }
            Some(false) => st.confirm = None,
            None => {}
        }
    }
    if let Some(b) = st.bulk.as_mut()
        && let Some(deleted) = b.show(cx, ctx)
    {
        st.bulk = None;
        st.dirty |= deleted;
    }
}

/// `Some(true)` OK, `Some(false)` cancel, `None` still open.
fn prompt_modal(ctx: &egui::Context, p: &mut Prompt) -> Option<bool> {
    let mut answer = None;
    let title = match p.kind {
        Create::Group => "Enter template name:",
        Create::Flow => "Enter flow template name:",
    };
    let r = egui::Modal::new(egui::Id::unique("library_prompt")).show(ctx, |ui| {
        ui.set_width(340.0);
        ui.label(title);
        let edit = ui.add(egui::TextEdit::singleline(&mut p.text).desired_width(f32::INFINITY));
        if !p.focused {
            edit.request_focus();
            p.focused = true;
        }
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ok = !p.text.is_empty();
        ui.horizontal(|ui| {
            if ui.add_enabled(ok, egui::Button::new("OK")).clicked() || (enter && ok) {
                answer = Some(true);
            }
            if ui.button("Cancel").clicked() {
                answer = Some(false);
            }
        });
    });
    if answer.is_none() && widgets::modal_closed(ctx, &r) {
        answer = Some(false);
    }
    answer
}

// ------------------------------------------------------------------ actions

fn start_job(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, what: Pick, path: PathBuf) {
    let work: Work = match what {
        Pick::ImportLibrary => Box::new(move |c| {
            let r = library::import(c, &read_json(&path)?)?;
            Ok(Outcome {
                text: format!("Imported {} checklists, {} flows, {} variables", r.groups, r.flows, r.variables),
                warnings: r.warnings,
            })
        }),
        Pick::ImportChecklists => Box::new(move |c| {
            let ids = checklists::import_checklists(c, None, &read_json(&path)?)?;
            Ok(Outcome::text(format!("Imported {} templates", ids.len())))
        }),
        Pick::ImportFlows => Box::new(move |c| {
            let r = flows::import_file(c, None, None, &read_json(&path)?)?;
            Ok(Outcome { text: format!("Imported {} templates", r.count), warnings: r.warnings })
        }),
        Pick::ImportVariables => Box::new(move |c| {
            let n = variables::library_import(c, &read_json(&path)?)?;
            Ok(Outcome::text(format!("Imported {n} variables")))
        }),
        Pick::ExportLibrary => Box::new(move |c| {
            write_json(&path, &library::export(c)?)?;
            Ok(Outcome::text(format!("Library exported to {}", path.display())))
        }),
        Pick::ExportChecklists(id) => Box::new(move |c| {
            let ids = match id {
                Some(id) => vec![id],
                None => checklists::export_group_ids(c, None)?,
            };
            write_json(&path, &checklists::export_checklists(c, &ids)?)?;
            Ok(Outcome::text(format!("Template exported to {}", path.display())))
        }),
        Pick::ExportFlows(id) => Box::new(move |c| {
            write_json(&path, &flows::export_flows(c, None, id)?)?;
            Ok(Outcome::text(format!("Template exported to {}", path.display())))
        }),
        Pick::ExportVariables => Box::new(move |c| {
            write_json(&path, &variables::library_export(c)?)?;
            Ok(Outcome::text(format!("Variables exported to {}", path.display())))
        }),
    };
    st.job = Some(spawn_job(cx, ctx, work));
}

fn default_file_name(c: &Connection, what: Pick) -> Result<String> {
    let names = ExportNames::today();
    Ok(match what {
        Pick::ExportLibrary => names.library(),
        Pick::ExportChecklists(_) => checklists::export_filename(c)?,
        Pick::ExportFlows(None) => names.flows(),
        Pick::ExportFlows(Some(id)) => names.flow(id),
        Pick::ExportVariables => names.variables(),
        _ => String::new(),
    })
}

fn open_picker(st: &mut State, cx: &mut AppCtx, what: Pick) {
    let picker = if what.is_import() {
        Some(FilePicker::open(start_dir()))
    } else {
        let name = default_file_name(&cx.conn, what);
        cx.report(name).map(|n| FilePicker::save(start_dir(), &n))
    };
    st.picker = picker.map(|p| (p.with_filter(&["json"]), what));
}

fn create(st: &mut State, cx: &mut AppCtx, p: Prompt) {
    let r = match p.kind {
        Create::Group => checklists::create_group(
            &cx.conn,
            None,
            &json!({"name": p.text, "description": "Global template", "is_template": true}),
        ),
        Create::Flow => flows::create(
            &cx.conn,
            None,
            &json!({"name": p.text, "description": "Global flow template", "is_template": true, "steps": []}),
        ),
    };
    if cx.report(r).is_some() {
        cx.info(match p.kind {
            Create::Group => "Template created",
            Create::Flow => "Flow template created",
        });
        st.dirty = true;
    }
}

fn delete_one(st: &mut State, cx: &mut AppCtx, d: Delete) {
    let (r, msg) = match d {
        Delete::Group(id) => (checklists::delete_group(&cx.conn, id, true), "Template deleted"),
        Delete::Flow(id) => (flows::delete(&cx.conn, id), "Flow template deleted"),
        Delete::Var(id) => (variables::library_delete(&cx.conn, id), "Variable deleted"),
    };
    if cx.report(r).is_some() {
        cx.info(msg);
        st.dirty = true;
    }
}

fn apply(st: &mut State, cx: &mut AppCtx, act: Act) {
    match act {
        Act::OpenGroup(id) => cx.nav = Nav::Group(id),
        Act::OpenFlow(id) => cx.nav = Nav::FlowEdit(id),
        Act::NewGroup => st.prompt = Some(Prompt { kind: Create::Group, text: String::new(), focused: false }),
        Act::NewFlow => st.prompt = Some(Prompt { kind: Create::Flow, text: String::new(), focused: false }),
        Act::AddVar => st.new_var = Some(VarForm::new()),
        Act::Pick(what) => open_picker(st, cx, what),
        Act::Delete(d) => st.confirm = Some(d),
        Act::BulkDelete => {
            let (title, ids, kind) = match st.tab {
                Tab::Checklists => {
                    ("Delete Library checklists", st.groups.iter().map(|r| r.group.id).collect(), BulkKind::ChecklistGroups)
                }
                Tab::Flows => ("Delete Library flows", st.flows.iter().map(|r| r.flow.id).collect(), BulkKind::Flows),
                Tab::Variables => {
                    ("Delete Library variables", st.vars.iter().map(|v| v.id).collect(), BulkKind::LibraryVariables)
                }
            };
            st.bulk = Some(BulkDelete::new(title, ids, kind));
        }
        Act::GroupFlag(id, field, v) => {
            let r = checklists::update_group(&cx.conn, id, &json!({ field: v }));
            st.dirty |= cx.report(r).is_some();
        }
        Act::GroupSpeed(id, speed) => {
            let r = checklists::update_group(&cx.conn, id, &json!({"speed_profile": speed}));
            st.dirty |= cx.report(r).is_some();
        }
        Act::FlowFlag(id, field, v) => {
            let r = flows::update(&cx.conn, id, &json!({ field: v }));
            st.dirty |= cx.report(r).is_some();
        }
        Act::VarDefault(id, v) => {
            let r = variables::library_update(&cx.conn, id, &json!({"is_default_import": v}));
            st.dirty |= cx.report(r).is_some();
        }
        Act::SaveNewVar => {
            let Some(f) = &st.new_var else { return };
            match f.validate() {
                Err(e) => cx.toasts.push(e),
                Ok(()) => {
                    let r = variables::library_upsert(&cx.conn, &f.key, &json!(f.value), &f.var_type, Some(&f.description), false);
                    if cx.report(r).is_some() {
                        st.new_var = None;
                        cx.info("Variable created");
                        st.dirty = true;
                    }
                }
            }
        }
        Act::CancelNewVar => st.new_var = None,
        Act::EditVar(id) => {
            st.edit_var = st.vars.iter().find(|v| v.id == id).map(|v| (id, VarForm::from_var(v)));
        }
        Act::SaveEditVar => {
            let Some((id, f)) = &st.edit_var else { return };
            let Some(orig) = st.vars.iter().find(|v| v.id == *id) else { return };
            let r = variables::library_update(&cx.conn, *id, &f.patch(orig));
            if cx.report(r).is_some() {
                st.edit_var = None;
                cx.info("Variable updated");
                st.dirty = true;
            }
        }
        Act::CancelEditVar => st.edit_var = None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::variables as vars;
    use serde_json::json;

    #[test]
    fn value_text_shows_strings_raw_and_others_as_json() {
        assert_eq!(value_text(&json!("abc")), "abc");
        assert_eq!(value_text(&json!(5)), "5");
        assert_eq!(value_text(&json!({"a": [1]})), r#"{"a":[1]}"#);
        assert_eq!(value_text(&Value::Null), "");
    }

    #[test]
    fn variable_form_create_and_patch() {
        let c = rustabars::db::open_memory().unwrap();
        let mut f = VarForm::new();
        assert!(f.validate().unwrap_err().contains("key"));
        f.key = "k".into();
        f.value = "v".into();
        assert!(f.validate().is_ok());
        let id = vars::library_upsert(&c, "obj", &json!({"a": 1}), "string", None, false).unwrap();
        let orig = vars::library_list(&c).unwrap().remove(0);
        let mut edit = VarForm::from_var(&orig);
        assert_eq!(edit.value, r#"{"a":1}"#);
        // Unchanged text keeps the original JSON value (no silent conversion to a string).
        assert_eq!(edit.patch(&orig)["value"], json!({"a": 1}));
        edit.value = "plain".into();
        edit.description = "d".into();
        vars::library_update(&c, id, &edit.patch(&orig)).unwrap();
        let after = vars::library_list(&c).unwrap().remove(0);
        assert_eq!((after.value, after.description.as_deref()), (json!("plain"), Some("d")));
    }

    #[test]
    fn export_names_use_utc_date() {
        let n = ExportNames::today();
        let lib = n.library();
        let date = lib.strip_prefix("full_library_export_").and_then(|s| s.strip_suffix(".json")).unwrap();
        assert_eq!(date.len(), 10);
        assert!(date.chars().all(|ch| ch.is_ascii_digit() || ch == '-'));
        assert_eq!(n.variables(), format!("variables_library_export_{date}.json"));
        assert_eq!(n.flows(), format!("flow_library_export_{date}.json"));
        assert_eq!(n.flow(7), format!("flow_template_7_{date}.json"));
    }

    #[test]
    fn civil_date_known_days() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(951_782_400), "2000-02-29");
        assert_eq!(civil_date(1_704_067_199), "2023-12-31");
        assert_eq!(civil_date(1_704_067_200), "2024-01-01");
        assert_eq!(civil_date(1_796_688_000), "2026-12-08");
    }

    /// Error toasts only (info messages carry a prefix).
    fn errors(cx: &AppCtx) -> Vec<&String> {
        cx.toasts.iter().filter(|t| !t.starts_with(crate::ui::INFO_PREFIX)).collect()
    }

    fn last_info(cx: &AppCtx) -> &str {
        cx.toasts.iter().rev().find_map(|t| t.strip_prefix(crate::ui::INFO_PREFIX)).unwrap_or("")
    }

    // ---- headless smoke tests: run real frames through the screen code

    use rustabars::exec::run::Engine;
    use std::time::Duration;

    fn test_cx(name: &str) -> (AppCtx, tokio::runtime::Runtime, PathBuf) {
        let root = std::env::temp_dir().join(format!("rustabars-ui-lib-{}-{name}", std::process::id()));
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
            nav: Nav::Library,
            generation: 0,
            live: Default::default(),
            toasts: Vec::new(),
            open_tab: None,
        };
        (cx, rt, root)
    }

    fn frames(st: &mut State, cx: &mut AppCtx, n: usize) {
        let ctx = egui::Context::default();
        let run = |st: &mut State, cx: &mut AppCtx| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(st, cx, ui));
            out.textures_delta.clear(); // dropping unreleased textures panics in egui
        };
        for _ in 0..n {
            run(st, cx);
        }
        // The lists load on a blocking task: let the last request land.
        for _ in 0..200 {
            if st.load.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            run(st, cx);
        }
    }

    fn wait_job(st: &mut State, cx: &mut AppCtx) {
        let ctx = egui::Context::default();
        for _ in 0..200 {
            poll_job(st, cx, &ctx);
            if st.job.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("job did not finish");
    }

    #[test]
    fn smoke_every_tab_and_modal_renders() {
        let (mut cx, _rt, root) = test_cx("smoke");
        let g = checklists::create_group(&cx.conn, None, &json!({"name": "Net", "is_template": true})).unwrap();
        checklists::create_item(&cx.conn, g, &json!({"name": "i", "command_template": "c"})).unwrap();
        let trashed = checklists::create_group(&cx.conn, None, &json!({"name": "Old", "is_template": true})).unwrap();
        checklists::delete_group(&cx.conn, trashed, false).unwrap();
        flows::create(&cx.conn, None, &json!({"name": "F", "is_template": true, "steps": []})).unwrap();
        vars::library_upsert(&cx.conn, "k", &json!("v"), "string", None, false).unwrap();

        let mut st = State::default();
        frames(&mut st, &mut cx, 2);
        // Trashed library groups are filtered out by the screen.
        assert_eq!(st.groups.len(), 1);
        assert_eq!((st.groups[0].group.name.as_str(), st.groups[0].items), ("Net", 1));
        assert_eq!((st.flows.len(), st.vars.len()), (1, 1));

        for tab in [Tab::Flows, Tab::Variables, Tab::Checklists] {
            st.tab = tab;
            st.new_var = Some(VarForm::new());
            st.edit_var = Some((st.vars[0].id, VarForm::from_var(&st.vars[0])));
            st.prompt = Some(Prompt { kind: Create::Group, text: "x".into(), focused: false });
            st.confirm = Some(Delete::Var(1));
            apply(&mut st, &mut cx, Act::BulkDelete);
            frames(&mut st, &mut cx, 3);
            st.new_var = None;
            st.edit_var = None;
            st.prompt = None;
            st.confirm = None;
            st.bulk = None;
        }
        assert!(errors(&cx).is_empty(), "{:?}", cx.toasts);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn actions_change_the_library() {
        let (mut cx, _rt, root) = test_cx("actions");
        let mut st = State::default();
        create(&mut st, &mut cx, Prompt { kind: Create::Group, text: "T1".into(), focused: true });
        create(&mut st, &mut cx, Prompt { kind: Create::Flow, text: "F1".into(), focused: true });
        frames(&mut st, &mut cx, 2);
        assert_eq!((st.groups.len(), st.flows.len()), (1, 1));
        let g = &st.groups[0].group;
        assert!(g.is_template && g.project_id.is_none());
        assert_eq!(g.description.as_deref(), Some("Global template"));
        let (gid, fid) = (g.id, st.flows[0].flow.id);

        apply(&mut st, &mut cx, Act::GroupFlag(gid, "requires_auth", true));
        apply(&mut st, &mut cx, Act::GroupSpeed(gid, "fast"));
        apply(&mut st, &mut cx, Act::FlowFlag(fid, "is_default_import", true));
        frames(&mut st, &mut cx, 2);
        assert!(st.groups[0].group.requires_auth);
        assert_eq!(st.groups[0].group.speed_profile, "fast");
        assert!(st.flows[0].flow.is_default_import);

        // Rows open their screens.
        apply(&mut st, &mut cx, Act::OpenGroup(gid));
        assert_eq!(cx.nav, Nav::Group(gid));
        apply(&mut st, &mut cx, Act::OpenFlow(fid));
        assert_eq!(cx.nav, Nav::FlowEdit(fid));

        // Variables: add, toggle default, edit, delete.
        st.new_var = Some(VarForm { key: "".into(), ..VarForm::new() });
        apply(&mut st, &mut cx, Act::SaveNewVar);
        assert_eq!(cx.toasts.pop().as_deref(), Some("Variable key is required"));
        st.new_var = Some(VarForm { key: "K".into(), value: "V".into(), ..VarForm::new() });
        apply(&mut st, &mut cx, Act::SaveNewVar);
        frames(&mut st, &mut cx, 2);
        let vid = st.vars[0].id;
        apply(&mut st, &mut cx, Act::VarDefault(vid, true));
        apply(&mut st, &mut cx, Act::EditVar(vid));
        st.edit_var.as_mut().unwrap().1.value = "V2".into();
        apply(&mut st, &mut cx, Act::SaveEditVar);
        frames(&mut st, &mut cx, 2);
        assert_eq!((st.vars[0].value.clone(), st.vars[0].is_default_import), (json!("V2"), true));

        // Bulk delete removes the ticked rows only.
        let g2 = checklists::create_group(&cx.conn, None, &json!({"name": "T2", "is_template": true})).unwrap();
        st.dirty = true;
        frames(&mut st, &mut cx, 1);
        checklists::delete_group(&cx.conn, g2, true).unwrap();
        delete_one(&mut st, &mut cx, Delete::Var(vid));
        delete_one(&mut st, &mut cx, Delete::Flow(fid));
        frames(&mut st, &mut cx, 2);
        assert_eq!((st.groups.len(), st.flows.len(), st.vars.len()), (1, 0, 0));
        assert!(errors(&cx).is_empty(), "{:?}", cx.toasts);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Import and export run on a worker with its own connection (F4: both formats on both buttons).
    #[test]
    fn import_export_jobs_run_off_thread() {
        let (mut cx, _rt, root) = test_cx("jobs");
        let ctx = egui::Context::default();
        let mut st = State::default();
        let file = |name: &str, v: Value| {
            let p = root.join(name);
            std::fs::write(&p, v.to_string()).unwrap();
            p
        };
        let group = json!({"name": "G", "items": [{"name": "i", "command_template": "echo"}]});

        // Checklists button takes the library format, the library button takes {groups: []}.
        let lib_format = file("lib.json", json!({"checklists": {"groups": [group.clone()]}}));
        start_job(&mut st, &mut cx, &ctx, Pick::ImportChecklists, lib_format);
        assert!(st.job.is_some());
        wait_job(&mut st, &mut cx);
        assert_eq!(last_info(&cx), "Imported 1 templates");
        let plain = file("plain.json", json!({"groups": [group]}));
        start_job(&mut st, &mut cx, &ctx, Pick::ImportLibrary, plain);
        wait_job(&mut st, &mut cx);
        assert_eq!(last_info(&cx), "Imported 1 checklists, 0 flows, 0 variables");

        let vfile = file("vars.json", json!({"variables": [{"key": "a", "value": "1"}]}));
        start_job(&mut st, &mut cx, &ctx, Pick::ImportVariables, vfile);
        wait_job(&mut st, &mut cx);
        assert_eq!(last_info(&cx), "Imported 1 variables");
        frames(&mut st, &mut cx, 2);
        assert_eq!((st.groups.len(), st.vars.len()), (2, 1));

        // Errors come back as toasts with the real text.
        let bad = root.join("bad.json");
        std::fs::write(&bad, "{not json").unwrap();
        start_job(&mut st, &mut cx, &ctx, Pick::ImportChecklists, bad);
        wait_job(&mut st, &mut cx);
        assert!(cx.toasts.pop().unwrap().contains("Invalid JSON content"));
        let wrong = file("wrong.json", json!({"nothing": 1}));
        start_job(&mut st, &mut cx, &ctx, Pick::ImportChecklists, wrong);
        wait_job(&mut st, &mut cx);
        assert!(cx.toasts.pop().unwrap().contains("Invalid export file format"));

        // Exports.
        let out = root.join("all.json");
        start_job(&mut st, &mut cx, &ctx, Pick::ExportLibrary, out.clone());
        wait_job(&mut st, &mut cx);
        let exported: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(exported["checklists"]["groups"].as_array().unwrap().len(), 2);
        assert_eq!(exported["variables"]["variables"][0]["key"], "a");
        let one = root.join("one.json");
        let id = st.groups[0].group.id;
        start_job(&mut st, &mut cx, &ctx, Pick::ExportChecklists(Some(id)), one.clone());
        wait_job(&mut st, &mut cx);
        let exported: Value = serde_json::from_str(&std::fs::read_to_string(&one).unwrap()).unwrap();
        assert_eq!(exported["groups"].as_array().unwrap().len(), 1);
        assert!(std::fs::read_to_string(&one).unwrap().contains("\n  \"groups\""), "pretty, 2-space indent");
        assert!(errors(&cx).is_empty(), "{:?}", cx.toasts);
        let _ = std::fs::remove_dir_all(root);
    }
}
