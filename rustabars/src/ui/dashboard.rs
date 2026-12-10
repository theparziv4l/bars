//! Dashboard screen. Owned by Task 28.
//!
//! Port of `Dashboard.jsx`: stat cards, a grid of project cards (all projects, no cap:
//! F27, rows are virtualized), delete with confirm, and the New Project modal with
//! domain chips. Creating a project spawns `ip`, so it runs off the UI thread. Export and
//! Import move a whole project through a JSON file, also off the UI thread.

use super::widgets::{self, FilePicker, PickResult};
use super::{AppCtx, Nav};
use eframe::egui::{self, Color32, RichText};
use rustabars::model::ProjectStatus;
use rustabars::projects::{self, NewProject, ProjectSummary};
use rustabars::{db, dns_resolve, project_io, project_setup};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::mpsc;

const CARD_H: f32 = 170.0;
const GAP: f32 = 12.0;

const GREEN: Color32 = Color32::from_rgb(0x10, 0xB9, 0x81);
const BLUE: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
const GRAY: Color32 = Color32::from_rgb(0x9C, 0xA3, 0xAF);
const ACCENT: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
const DANGER: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);

/// A running project creation: one DNS lookup summary per domain (Ok found / Err why not), or
/// the creation error.
type CreateRx = mpsc::Receiver<Result<Vec<Result<String, String>>, String>>;

/// The New Project form. Dropping it (closing the modal) resets every field.
#[derive(Default, Debug, PartialEq)]
struct Form {
    name: String,
    description: String,
    domains: Vec<String>,
    domain_input: String,
    /// DNS servers for the project's domains (comma or space separated IPs).
    dns: String,
}

impl Form {
    /// Adds the typed domain as a chip: trimmed, empty and exact duplicates ignored; clears the input.
    fn add_domain(&mut self) {
        let d = self.domain_input.trim().to_string();
        if !d.is_empty() && !self.domains.contains(&d) {
            self.domains.push(d);
        }
        self.domain_input.clear();
    }

    /// A comma in the input commits it (the comma itself is never kept).
    fn commit_on_comma(&mut self) {
        if self.domain_input.contains(',') {
            self.domain_input.retain(|c| c != ',');
            self.add_domain();
        }
    }

    /// Project fields and domain list for Create. Text typed but not added as a chip is
    /// kept and sent too (F30).
    fn payload(&self) -> (NewProject, Vec<Value>) {
        let mut domains = self.domains.clone();
        let typed = self.domain_input.trim();
        if !typed.is_empty() && !domains.iter().any(|d| d == typed) {
            domains.push(typed.to_string());
        }
        let project = NewProject {
            name: self.name.clone(),
            description: Some(self.description.clone()),
            scope: json!({"ips": [], "cidrs": [], "fqdns": []}),
            status: ProjectStatus::Planning,
        };
        (project, domains.into_iter().map(|d| json!({"name": d})).collect())
    }
}

#[derive(Default)]
pub struct State {
    projects: Vec<ProjectSummary>,
    /// `cx.generation` the list was loaded at; None until the first load.
    loaded_gen: Option<u64>,
    first_frame_done: bool,
    form: Option<Form>,
    /// Result of the background create: the new id, or the error text.
    creating: Option<CreateRx>,
    pending_delete: Option<(i64, String)>,
    picker: Option<(FilePicker, Pick)>,
    /// Result of the background export/import.
    job: Option<mpsc::Receiver<Result<JobDone, String>>>,
}

/// What a file picker was opened for.
#[derive(Debug)]
enum Pick {
    Export { id: i64, name: String },
    Import,
}

/// A finished export/import: the info toast, and whether the project list changed.
struct JobDone {
    text: String,
    reload: bool,
}

/// (total, active, completed, pending) for the stat cards; pending counts `planning` only,
/// paused and archived show up in the total.
fn stat_counts(statuses: &[ProjectStatus]) -> [usize; 4] {
    let n = |s: ProjectStatus| statuses.iter().filter(|&&x| x == s).count();
    [statuses.len(), n(ProjectStatus::Active), n(ProjectStatus::Completed), n(ProjectStatus::Planning)]
}

fn status_color(s: ProjectStatus) -> Color32 {
    match s {
        ProjectStatus::Active => GREEN,
        ProjectStatus::Completed => BLUE,
        ProjectStatus::Paused => AMBER,
        _ => GRAY,
    }
}

/// "42%": the progress rounded to a whole number like `Math.round`.
fn progress_label(progress: f64) -> String {
    format!("{}%", progress.round())
}

/// Card columns for the available width: 1, 2 or 3 like the React grid breakpoints.
fn columns(width: f32) -> usize {
    match width {
        w if w < 640.0 => 1,
        w if w < 960.0 => 2,
        _ => 3,
    }
}

fn delete_text(name: &str) -> String {
    format!("Delete project \"{name}\"? This cannot be undone.")
}

fn reload(st: &mut State, cx: &mut AppCtx) {
    if st.loaded_gen == Some(cx.generation) {
        return;
    }
    if st.loaded_gen.is_none() && !st.first_frame_done {
        return; // first frame shows the spinner
    }
    st.projects = cx.report(projects::list(&cx.conn)).unwrap_or_default();
    st.loaded_gen = Some(cx.generation);
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    poll_create(st, cx);
    poll_job(st, cx, &ctx);
    reload(st, cx);
    if !st.first_frame_done {
        st.first_frame_done = true;
        ctx.request_repaint();
    }

    ui.horizontal(|ui| {
        // Buttons first (right to left), so the subtitle truncates instead of running under them.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("+ New Project").clicked() {
                st.form = Some(Form::default());
            }
            if st.job.is_some() {
                ui.spinner();
            }
            if ui.add_enabled(st.job.is_none(), egui::Button::new("Import Project")).clicked() {
                open_import(st);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.vertical(|ui| {
                    ui.heading("Projects");
                    ui.add(egui::Label::new(RichText::new("Manage your penetration testing engagements").weak()).truncate());
                });
            });
        });
    });
    ui.add_space(8.0);

    if st.loaded_gen.is_none() {
        ui.vertical_centered(|ui| ui.spinner());
    } else {
        stat_cards(ui, &st.projects);
        ui.add_space(8.0);
        if st.projects.is_empty() {
            empty_state(ui, st);
        } else {
            grid(ui, st, cx);
        }
    }

    form_modal(st, cx, &ctx);
    picker_modal(st, cx, &ctx);
    delete_flow(st, cx, &ctx);
}

fn stat_cards(ui: &mut egui::Ui, projects: &[ProjectSummary]) {
    let statuses: Vec<ProjectStatus> = projects.iter().map(|p| p.project.status).collect();
    let counts = stat_counts(&statuses);
    let cards = [("Total Projects", ACCENT), ("Active", GREEN), ("Completed", BLUE), ("Pending", AMBER)];
    // Two per row when four would squeeze the labels (narrow window or large text).
    let per_row = if ui.available_width() < 600.0 { 2 } else { 4 };
    let all: Vec<_> = cards.into_iter().zip(counts).collect();
    for row in all.chunks(per_row) {
        stat_row(ui, row);
    }
}

fn stat_row(ui: &mut egui::Ui, row: &[((&str, egui::Color32), usize)]) {
    ui.columns(row.len(), |cols| {
        for (col, &((label, color), n)) in cols.iter_mut().zip(row) {
            egui::Frame::group(col.style()).show(col, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.weak(label);
                        ui.label(RichText::new(n.to_string()).size(24.0).strong());
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 8.0, color.gamma_multiply(0.25));
                        ui.painter().circle_filled(rect.center(), 5.0, color);
                    });
                });
            });
        }
    });
}

fn empty_state(ui: &mut egui::Ui, st: &mut State) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.label(RichText::new("No projects yet").size(18.0).strong());
            ui.weak("Create your first penetration testing project");
            ui.add_space(8.0);
            if ui.button("+ Create Project").clicked() {
                st.form = Some(Form::default());
            }
            ui.add_space(24.0);
        });
    });
}

enum CardAction {
    Open,
    Export,
    Delete,
}

fn grid(ui: &mut egui::Ui, st: &mut State, cx: &mut AppCtx) {
    let width = ui.available_width();
    let cols = columns(width);
    let card_w = (width - GAP * (cols as f32 - 1.0)) / cols as f32;
    let rows = st.projects.len().div_ceil(cols);
    let mut action = None;
    // show_rows takes its row pitch from the outer spacing, so set it before, not inside.
    ui.spacing_mut().item_spacing.y = GAP;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, CARD_H, rows, |ui, range| {
        for row in range {
            let (row_rect, _) = ui.allocate_exact_size(egui::vec2(width, CARD_H), egui::Sense::hover());
            for (i, p) in st.projects.iter().skip(row * cols).take(cols).enumerate() {
                let min = row_rect.min + egui::vec2(i as f32 * (card_w + GAP), 0.0);
                let rect = egui::Rect::from_min_size(min, egui::vec2(card_w, CARD_H));
                if let Some(a) = card(ui, rect, p) {
                    action = Some((a, p.project.id, p.project.name.clone()));
                }
            }
        }
    });
    if let Some((a, id, name)) = action {
        apply(st, cx, a, id, name);
    }
}

fn apply(st: &mut State, cx: &mut AppCtx, action: CardAction, id: i64, name: String) {
    match action {
        CardAction::Open => cx.nav = Nav::Project(id),
        CardAction::Export if st.job.is_none() => st.picker = Some((FilePicker::save(start_dir(), &export_file_name(&name)).with_filter(&["json"]), Pick::Export { id, name })),
        CardAction::Export => {}
        CardAction::Delete => st.pending_delete = Some((id, name)),
    }
}

fn start_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Default export file name: the project name and today's UTC date.
fn export_file_name(project_name: &str) -> String {
    project_io::default_file_name(project_name, &widgets::today_utc())
}

/// Success toast of an import: the first warning and how many there are.
fn import_message(name: &str, warnings: &[String]) -> String {
    match warnings {
        [] => format!("Imported project {name}"),
        [only] => format!("Imported project {name} (1 warning: {only})"),
        [first, rest @ ..] => format!("Imported project {name} ({} warnings, first: {first})", rest.len() + 1),
    }
}

fn open_import(st: &mut State) {
    if st.job.is_none() {
        st.picker = Some((FilePicker::open(start_dir()).with_filter(&["json"]), Pick::Import));
    }
}

/// Shows the file picker; a chosen path starts the job.
fn picker_modal(st: &mut State, cx: &AppCtx, ctx: &egui::Context) {
    let Some((picker, _)) = st.picker.as_mut() else { return };
    match picker.show(ctx) {
        Some(PickResult::Chosen(path)) => {
            if let Some((_, what)) = st.picker.take() {
                start_job(st, cx, ctx, what, path);
            }
        }
        Some(PickResult::Cancelled) => st.picker = None,
        None => {}
    }
}

/// Runs the export or import on its own connection; the result arrives in `poll_job`.
fn start_job(st: &mut State, cx: &AppCtx, ctx: &egui::Context, what: Pick, path: PathBuf) {
    let (paths, ctx) = (cx.paths.clone(), ctx.clone());
    let (tx, rx) = mpsc::channel();
    cx.rt.spawn_blocking(move || {
        let r = match what {
            Pick::Export { id, name } => db::open(&paths.db_file())
                .and_then(|c| project_io::export_to_file(&c, id, &path))
                .map(|()| JobDone { text: format!("Exported project {name} to {}", path.display()), reload: false })
                .map_err(|e| format!("Failed to export project: {e:#}")),
            Pick::Import => db::open(&paths.db_file())
                .and_then(|mut c| {
                    let report = project_io::import_file(&mut c, &paths, &path)?;
                    Ok(JobDone { text: import_message(&report.project_name, &report.warnings), reload: true })
                })
                .map_err(|e| format!("Failed to import project: {e:#}")),
        };
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    st.job = Some(rx);
}

fn poll_job(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(rx) = &st.job else { return };
    match rx.try_recv() {
        Ok(Ok(done)) => {
            st.job = None;
            cx.info(done.text);
            if done.reload {
                cx.generation += 1;
            }
        }
        Ok(Err(e)) => {
            st.job = None;
            cx.toasts.push(e);
        }
        Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
        Err(mpsc::TryRecvError::Disconnected) => {
            st.job = None;
            cx.toasts.push("The export/import task stopped unexpectedly".into());
        }
    }
}

fn card(ui: &mut egui::Ui, rect: egui::Rect, s: &ProjectSummary) -> Option<CardAction> {
    let p = &s.project;
    let resp = ui.interact(rect, egui::Id::unique(("project_card", p.id)), egui::Sense::click());
    let visuals = ui.visuals();
    let stroke = if resp.hovered() { egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.6)) } else { visuals.window_stroke };
    ui.painter().rect(rect, 8.0, visuals.faint_bg_color, stroke, egui::StrokeKind::Inside);

    let mut action = resp.clicked().then_some(CardAction::Open);
    // A child Ui, not scope_builder: a scope advances the parent cursor to the content's bottom,
    // which pulled the next row of cards up over this one.
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(12.0)));
    {
        let ui = &mut inner;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                let name = RichText::new(&p.name).strong().size(15.0);
                ui.label(if resp.hovered() { name.color(ACCENT) } else { name });
                status_chip(ui, p.status);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if ui.add(egui::Button::new(RichText::new("Delete").small().color(DANGER)).frame(false)).clicked() {
                    action = Some(CardAction::Delete);
                }
                if ui.add(egui::Button::new(RichText::new("Export").small()).frame(false)).clicked() {
                    action = Some(CardAction::Export);
                }
            });
        });
        if let Some(desc) = p.description.as_deref().filter(|d| !d.is_empty()) {
            let mut job = egui::text::LayoutJob::simple(
                desc.to_string(),
                egui::TextStyle::Body.resolve(ui.style()),
                ui.visuals().weak_text_color(),
                ui.available_width(),
            );
            job.wrap.max_rows = 2;
            ui.label(job);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.weak("Progress");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak(progress_label(s.progress)));
        });
        ui.add(egui::ProgressBar::new((s.progress / 100.0) as f32).desired_height(6.0));
        ui.horizontal(|ui| {
            ui.weak(format!("{} hosts", s.host_count));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak(">"));
        });
    }
    action
}

fn status_chip(ui: &mut egui::Ui, status: ProjectStatus) {
    let color = status_color(status);
    egui::Frame::new()
        .fill(color.gamma_multiply(0.2))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(status.as_str()).small().color(color)));
}

/// New Project modal. Escape or Cancel closes it (and resets the form), but not while creating.
fn form_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(form) = st.form.as_mut() else { return };
    let busy = st.creating.is_some();
    let (mut close, mut create) = (false, false);
    let r = egui::Modal::new(egui::Id::unique("new_project")).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.heading("Create New Project");
        ui.add_space(8.0);
        ui.label("Project Name");
        let name = ui.add(egui::TextEdit::singleline(&mut form.name).hint_text("e.g., Client ABC Pentest").desired_width(f32::INFINITY));
        // Enter submits, like the React form.
        if name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !form.name.is_empty() && !busy && dns_resolve::parse_servers(&form.dns).is_ok() {
            create = true;
        }
        ui.label("Description");
        ui.add(
            egui::TextEdit::multiline(&mut form.description)
                .hint_text("Brief description of the engagement...")
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        ui.label("AD Domains");
        ui.horizontal(|ui| {
            let edit = ui.add(egui::TextEdit::singleline(&mut form.domain_input).hint_text("e.g., corp.local").desired_width(340.0));
            if edit.changed() {
                form.commit_on_comma();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                form.add_domain();
                edit.request_focus();
            }
            if ui.add_enabled(!form.domain_input.trim().is_empty(), egui::Button::new("+")).clicked() {
                form.add_domain();
            }
        });
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            for d in &form.domains {
                egui::Frame::new().fill(Color32::from_rgb(0xA8, 0x55, 0xF7).gamma_multiply(0.2)).corner_radius(8.0).inner_margin(egui::Margin::symmetric(8, 2)).show(ui, |ui| {
                    ui.label(RichText::new(d).color(Color32::from_rgb(0xD8, 0xB4, 0xFE)));
                    if ui.add(egui::Button::new("x").small().frame(false)).clicked() {
                        remove = Some(d.clone());
                    }
                });
            }
        });
        if let Some(d) = remove {
            form.domains.retain(|x| *x != d);
        }
        ui.weak("Default library templates will be auto-imported for each domain");
        ui.add_space(4.0);
        ui.label("DNS Servers");
        ui.add(egui::TextEdit::singleline(&mut form.dns).hint_text("e.g., 10.0.0.53, 10.0.0.54").desired_width(f32::INFINITY));
        match dns_resolve::parse_servers(&form.dns) {
            Err(e) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("{e}"));
            }
            Ok(s) if !s.is_empty() => {
                ui.weak("Each domain's PDC and DCs are looked up here ({pdcip}, {pdcfqdn}, ...)");
            }
            Ok(_) => {}
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                close = true;
            }
            if busy {
                ui.spinner();
            } else if ui.add_enabled(!form.name.is_empty() && dns_resolve::parse_servers(&form.dns).is_ok(), egui::Button::new("Create Project")).clicked() {
                create = true;
            }
        });
    });
    if !busy && r.is_top_modal && !r.any_popup_open && widgets::esc_pressed(ctx) {
        close = true;
    }
    if create {
        start_create(st, cx, ctx);
    } else if close {
        st.form = None;
    }
}

/// Runs `create_project` on its own connection; the result arrives in `poll_create`.
fn start_create(st: &mut State, cx: &AppCtx, ctx: &egui::Context) {
    let Some(form) = &st.form else { return };
    let (project, domains) = form.payload();
    let servers = dns_resolve::parse_servers(&form.dns).unwrap_or_default();
    let (paths, ctx) = (cx.paths.clone(), ctx.clone());
    let (tx, rx) = mpsc::channel();
    cx.rt.spawn_blocking(move || {
        // After the default imports (they write empty variables), so the looked-up values stay.
        let r = db::open(&paths.db_file()).and_then(|mut c| {
            let id = project_setup::create_project(&mut c, &paths, &project, &domains)?;
            dns_resolve::set_project_servers(&c, id, &servers)?;
            dns_resolve::resolve_project(&c, id, &dns_resolve::SYSTEM)
        });
        let _ = tx.send(r.map_err(|e| format!("{e:#}")));
        ctx.request_repaint();
    });
    st.creating = Some(rx);
}

fn poll_create(st: &mut State, cx: &mut AppCtx) {
    let Some(rx) = &st.creating else { return };
    let result = match rx.try_recv() {
        Ok(r) => r,
        Err(mpsc::TryRecvError::Empty) => return,
        Err(mpsc::TryRecvError::Disconnected) => Err("project creation stopped unexpectedly".into()),
    };
    st.creating = None;
    match result {
        Ok(lines) => {
            st.form = None;
            cx.info("Project created successfully");
            for l in lines {
                match l {
                    Ok(l) => cx.info(format!("DNS: {l}")),
                    Err(e) => cx.toasts.push(format!("DNS lookup failed for {e}")),
                }
            }
            cx.generation += 1;
        }
        Err(e) => cx.toasts.push(format!("Failed to create project: {e}")),
    }
}

fn delete_flow(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some((id, name)) = &st.pending_delete else { return };
    let Some(yes) = widgets::confirm(ctx, "delete_project", &delete_text(name)) else { return };
    let id = *id;
    st.pending_delete = None;
    if yes {
        delete_project(cx, id);
    }
}

fn delete_project(cx: &mut AppCtx, id: i64) {
    match projects::delete(&cx.conn, id) {
        Ok(()) => {
            cx.info("Project deleted");
            cx.generation += 1;
        }
        Err(e) => cx.toasts.push(format!("Failed to delete project: {e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::db::Paths;
    use rustabars::events;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    /// A context over a real database file in a fresh temp dir; `rt` must outlive it.
    fn test_cx(rt: &tokio::runtime::Runtime) -> AppCtx {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("rustabars-dash-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths { data: dir.join("data"), projects: dir.join("projects") };
        paths.ensure().unwrap();
        let bus = events::bus();
        AppCtx {
            conn: db::open(&paths.db_file()).unwrap(),
            engine: rustabars::exec::run::Engine::new(paths.clone(), bus.clone()),
            paths,
            rt: rt.handle().clone(),
            bus,
            nav: Nav::Dashboard,
            generation: 0,
            open_tab: None,
            live: Default::default(),
            toasts: vec![],
        }
    }

    fn frame(ctx: &egui::Context, st: &mut State, cx: &mut AppCtx) {
        frame_with(ctx, egui::RawInput::default(), st, cx);
    }

    fn frame_with(ctx: &egui::Context, input: egui::RawInput, st: &mut State, cx: &mut AppCtx) {
        let mut out = ctx.run_ui(input, |ui| show(st, cx, ui));
        out.textures_delta.clear();
    }

    fn add_project(cx: &AppCtx, name: &str, status: &str) -> i64 {
        cx.conn.execute("INSERT INTO projects (name, status) VALUES (?1, ?2)", rusqlite::params![name, status]).unwrap();
        cx.conn.last_insert_rowid()
    }

    #[test]
    fn f27_lists_all_projects() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        for i in 0..25 {
            add_project(&cx, &format!("p{i}"), "active");
        }
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx); // spinner frame
        assert_eq!(st.loaded_gen, None);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(st.projects.len(), 25);
        // Newest first.
        assert_eq!(st.projects[0].project.name, "p24");
        assert_eq!(columns(1200.0), 3);
        assert_eq!(st.projects.len().div_ceil(columns(1200.0)), 9);
    }

    #[test]
    fn stat_cards() {
        use ProjectStatus::*;
        let s = [Planning, Active, Active, Completed, Paused, Archived];
        assert_eq!(stat_counts(&s), [6, 2, 1, 1]);
        assert_eq!(stat_counts(&[]), [0; 4]);
    }

    #[test]
    fn smoke_empty_state() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(st.loaded_gen, Some(0));
        assert!(st.projects.is_empty());
        assert!(st.form.is_none());
    }

    #[test]
    fn card_fields() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let id = add_project(&cx, "Acme", "paused");
        cx.conn.execute("UPDATE projects SET description = 'Quarterly test' WHERE id = ?1", [id]).unwrap();
        cx.conn.execute("INSERT INTO hosts (project_id, ip_address, excluded) VALUES (?1, '10.0.0.1', 1)", [id]).unwrap();
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        frame(&ctx, &mut st, &mut cx);
        let s = &st.projects[0];
        assert_eq!((s.project.name.as_str(), s.host_count), ("Acme", 1), "excluded hosts count");
        assert_eq!(s.project.description.as_deref(), Some("Quarterly test"));
        assert_eq!(status_color(ProjectStatus::Active), GREEN);
        assert_eq!(status_color(ProjectStatus::Completed), BLUE);
        assert_eq!(status_color(ProjectStatus::Paused), AMBER);
        assert_eq!(status_color(ProjectStatus::Planning), GRAY);
        assert_eq!(progress_label(33.3), "33%");
        assert_eq!(progress_label(0.0), "0%");
        assert_eq!(progress_label(99.5), "100%");
    }

    #[test]
    fn drawing_a_card_leaves_the_layout_cursor_alone() {
        // Rows of cards overlapped: the card's inner scope pulled the cursor back up.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        add_project(&cx, "Acme", "planning");
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        frame(&ctx, &mut st, &mut cx);
        let s = st.projects.remove(0);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (row, _) = ui.allocate_exact_size(egui::vec2(400.0, CARD_H), egui::Sense::hover());
            let before = ui.cursor().top();
            card(ui, row, &s);
            assert_eq!(ui.cursor().top(), before, "card() must not move the parent cursor (row {row:?})");
        });
    }

    fn esc_input() -> egui::RawInput {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        input
    }

    #[test]
    fn delete_confirm_flow() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let id = add_project(&cx, "Doomed", "active");
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(delete_text("Doomed"), "Delete project \"Doomed\"? This cannot be undone.");
        // The card's Delete button only asks.
        apply(&mut st, &mut cx, CardAction::Delete, id, "Doomed".into());
        assert_eq!(st.pending_delete, Some((id, "Doomed".into())));
        frame(&ctx, &mut st, &mut cx);
        assert!(st.pending_delete.is_some(), "waits for an answer");
        // Escape answers No: nothing is deleted.
        frame_with(&ctx, esc_input(), &mut st, &mut cx);
        assert!(st.pending_delete.is_none());
        assert!(projects::get(&cx.conn, id).is_ok());
        // Yes: soft delete, toast, list refresh.
        delete_project(&mut cx, id);
        assert_eq!(cx.toasts, [format!("{}Project deleted", super::super::INFO_PREFIX)]);
        frame(&ctx, &mut st, &mut cx);
        assert!(st.projects.is_empty());
        let row: Option<String> = cx.conn.query_row("SELECT deleted_at FROM projects WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert!(row.is_some(), "soft delete keeps the row");
        // Deleting again fails with a toast.
        cx.toasts.clear();
        delete_project(&mut cx, id);
        assert!(cx.toasts[0].starts_with("Failed to delete project: "));
    }

    #[test]
    fn new_project_form_reset() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let (ctx, mut st) = (egui::Context::default(), State::default());
        st.form = Some(Form { name: "x".into(), description: "d".into(), domains: vec!["a.local".into()], domain_input: "typed".into(), ..Form::default() });
        frame(&ctx, &mut st, &mut cx);
        assert!(st.form.is_some());
        // Escape closes the modal; reopening gives an empty form.
        frame_with(&ctx, esc_input(), &mut st, &mut cx);
        assert!(st.form.is_none());
        st.form = Some(Form::default());
        assert_eq!(st.form, Some(Form::default()));
    }

    #[test]
    fn domain_chip_rules() {
        let mut f = Form { domain_input: "  corp.local  ".into(), ..Form::default() };
        f.add_domain();
        f.domain_input = "corp.local".into(); // exact duplicate
        f.add_domain();
        f.domain_input = "   ".into(); // empty
        f.add_domain();
        f.domain_input = "Corp.Local".into(); // not an exact duplicate
        f.add_domain();
        assert_eq!(f.domains, ["corp.local", "Corp.Local"]);
        assert_eq!(f.domain_input, "");
        // Comma commits and is never kept.
        f.domain_input = "dev.local,".into();
        f.commit_on_comma();
        assert_eq!(f.domains.last().map(String::as_str), Some("dev.local"));
        assert_eq!(f.domain_input, "");
        // Text typed but not added is sent on Create (F30).
        f.domain_input = "pending.local".into();
        let (_, doms) = f.payload();
        assert_eq!(doms.last().unwrap()["name"], "pending.local");
        assert_eq!(doms.len(), 4);
        // A typed duplicate of a chip is not sent twice.
        f.domain_input = "corp.local".into();
        assert_eq!(f.payload().1.len(), 3);
    }

    #[test]
    fn create_submit_toasts() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        st.form = Some(Form { name: "New one".into(), description: "desc".into(), domains: vec!["corp.local".into()], domain_input: "typed.local".into(), ..Form::default() });
        start_create(&mut st, &cx, &ctx);
        assert!(st.creating.is_some());
        let t0 = Instant::now();
        while st.creating.is_some() {
            assert!(t0.elapsed() < Duration::from_secs(30), "create timed out");
            std::thread::sleep(Duration::from_millis(20));
            poll_create(&mut st, &mut cx);
        }
        assert_eq!(cx.toasts, [format!("{}Project created successfully", super::super::INFO_PREFIX)]);
        assert!(st.form.is_none());
        assert_eq!(cx.generation, 1);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(st.projects[0].project.name, "New one");
        let domains: i64 = cx.conn.query_row("SELECT COUNT(*) FROM ad_domains", [], |r| r.get(0)).unwrap();
        assert_eq!(domains, 2, "chip and typed text");

        // A failing create keeps the form and shows the real error.
        cx.toasts.clear();
        st.form = Some(Form { name: "x".repeat(300), ..Form::default() });
        start_create(&mut st, &cx, &ctx);
        let t0 = Instant::now();
        while st.creating.is_some() {
            assert!(t0.elapsed() < Duration::from_secs(30), "create timed out");
            std::thread::sleep(Duration::from_millis(20));
            poll_create(&mut st, &mut cx);
        }
        assert_eq!(cx.toasts.len(), 1);
        assert!(cx.toasts[0].starts_with("Failed to create project: "), "{:?}", cx.toasts);
        assert!(cx.toasts[0].contains("1 to 255"), "{:?}", cx.toasts);
        assert!(st.form.is_some());
    }

    fn wait_job(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
        let t0 = Instant::now();
        while st.job.is_some() {
            assert!(t0.elapsed() < Duration::from_secs(30), "job timed out");
            std::thread::sleep(Duration::from_millis(20));
            poll_job(st, cx, ctx);
        }
    }

    fn temp_file(name: &str) -> std::path::PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("rustabars-dash-io-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn info(text: &str) -> String {
        format!("{}{text}", super::super::INFO_PREFIX)
    }

    #[test]
    fn import_toast_shows_the_first_warning_and_the_count() {
        assert_eq!(import_message("A", &[]), "Imported project A");
        assert_eq!(import_message("A", &["x".into()]), "Imported project A (1 warning: x)");
        assert_eq!(
            import_message("A", &["x".into(), "y".into(), "z".into()]),
            "Imported project A (3 warnings, first: x)"
        );
    }

    #[test]
    fn export_button_opens_a_save_picker() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let mut st = State::default();
        apply(&mut st, &mut cx, CardAction::Export, 3, "Acme Corp".into());
        assert!(matches!(st.picker, Some((_, Pick::Export { id: 3, .. }))));
        let n = export_file_name("Acme Corp");
        assert!(n.starts_with("Acme_Corp_") && n.ends_with(".rustabars.json"), "{n}");
        // Nothing starts while a job is running.
        st.picker = None;
        let (_tx, rx) = mpsc::channel();
        st.job = Some(rx);
        apply(&mut st, &mut cx, CardAction::Export, 3, "Acme Corp".into());
        assert!(st.picker.is_none());
        open_import(&mut st);
        assert!(st.picker.is_none());
    }

    #[test]
    fn import_button_opens_an_open_picker() {
        let mut st = State::default();
        open_import(&mut st);
        assert!(matches!(st.picker, Some((_, Pick::Import))));
    }

    #[test]
    fn export_job_writes_a_private_file_and_toasts() {
        use std::os::unix::fs::PermissionsExt;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let id = add_project(&cx, "Acme", "active");
        cx.conn.execute("INSERT INTO hosts (project_id, ip_address) VALUES (?1, '10.0.0.1')", [id]).unwrap();
        let (ctx, mut st) = (egui::Context::default(), State::default());
        let path = temp_file("acme.rustabars.json");
        start_job(&mut st, &cx, &ctx, Pick::Export { id, name: "Acme".into() }, path.clone());
        assert!(st.job.is_some());
        wait_job(&mut st, &mut cx, &ctx);
        assert_eq!(cx.toasts, [info(&format!("Exported project Acme to {}", path.display()))]);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["project"]["name"], "Acme");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn export_of_a_missing_project_shows_an_error() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let (ctx, mut st) = (egui::Context::default(), State::default());
        let path = temp_file("gone.rustabars.json");
        start_job(&mut st, &cx, &ctx, Pick::Export { id: 99, name: "Gone".into() }, path.clone());
        wait_job(&mut st, &mut cx, &ctx);
        assert_eq!(cx.toasts.len(), 1);
        assert!(cx.toasts[0].starts_with("Failed to export project: "), "{:?}", cx.toasts);
        assert!(!path.exists());
    }

    #[test]
    fn import_job_creates_a_project_and_reloads_the_list() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let id = add_project(&cx, "Acme", "active");
        let path = temp_file("acme.rustabars.json");
        rustabars::project_io::export_to_file(&cx.conn, id, &path).unwrap();
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(st.projects.len(), 1);
        start_job(&mut st, &cx, &ctx, Pick::Import, path);
        wait_job(&mut st, &mut cx, &ctx);
        assert_eq!(cx.toasts, [info("Imported project Acme (imported)")], "the stored name, as project_io renames a clash");
        assert_eq!(cx.generation, 1);
        frame(&ctx, &mut st, &mut cx);
        assert_eq!(st.projects.len(), 2, "the list reloads");
    }

    #[test]
    fn import_of_a_bad_file_shows_an_error_and_creates_nothing() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let path = temp_file("bad.rustabars.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (ctx, mut st) = (egui::Context::default(), State::default());
        start_job(&mut st, &cx, &ctx, Pick::Import, path);
        wait_job(&mut st, &mut cx, &ctx);
        assert_eq!(cx.toasts.len(), 1);
        assert!(cx.toasts[0].starts_with("Failed to import project: "), "{:?}", cx.toasts);
        assert_eq!(cx.generation, 0);
        let n: i64 = cx.conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn header_and_cards_render_with_picker_and_job() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        add_project(&cx, "Acme", "active");
        let (ctx, mut st) = (egui::Context::default(), State::default());
        frame(&ctx, &mut st, &mut cx);
        open_import(&mut st);
        frame(&ctx, &mut st, &mut cx);
        let (_tx, rx) = mpsc::channel();
        st.job = Some(rx);
        frame(&ctx, &mut st, &mut cx);
        drop(_tx);
        frame(&ctx, &mut st, &mut cx);
        assert!(st.job.is_none(), "a dropped worker is reported");
        assert!(cx.toasts[0].contains("stopped unexpectedly"));
    }

    #[test]
    fn click_opens_project() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let mut st = State::default();
        apply(&mut st, &mut cx, CardAction::Open, 7, "x".into());
        assert_eq!(cx.nav, Nav::Project(7));
    }
}
