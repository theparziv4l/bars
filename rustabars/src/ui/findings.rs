//! Findings screen (`Nav::Findings`): severity tiles, filters, a virtualized table of all
//! findings, and an expanded-finding panel with notes and evidence. Owned by Task 32.
//!
//! React shows the expanded details inside the card. A virtualized table has fixed-height
//! rows, so the details of the selected finding are shown in a panel under the table.

use super::widgets::{FilePicker, PickResult, confirm, esc_pressed, severity_badge, severity_colors};
use super::{AppCtx, Nav};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rusqlite::Connection;
use rustabars::db::Paths;
use rustabars::model::{Evidence, Finding, FindingStatus, Severity};
use rustabars::{evidence, findings};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const ROW_HEIGHT: f32 = 26.0;

#[derive(Default)]
pub struct State {
    /// Project this state belongs to; a different project resets everything.
    project: Option<i64>,
    /// Generation the cached data was loaded at.
    loaded: Option<u64>,
    /// Set by our own edits: reload next frame without resetting the view.
    dirty: bool,
    /// Evidence file copy running off the UI thread.
    attach_rx: Option<std::sync::mpsc::Receiver<anyhow::Result<i64>>>,
    /// The reload running off the UI thread.
    load_rx: Option<std::sync::mpsc::Receiver<anyhow::Result<Loaded>>>,
    findings: Vec<Finding>,
    summary: findings::Summary,
    sev_filter: Option<Severity>,
    status_filter: Option<FindingStatus>,
    /// Indices into `findings` that pass the filters.
    visible: Vec<usize>,
    detail: Option<Detail>,
    new_form: Option<NewForm>,
    new_error: Option<String>,
    delete_target: Option<(i64, String)>,
    picker: Option<FilePicker>,
    /// Text-evidence modal: the text being typed.
    text_modal: Option<String>,
}

/// The expanded finding.
struct Detail {
    id: i64,
    notes: String,
    evidence: Vec<Evidence>,
    /// Last result line ("Notes saved", ...).
    status: Option<String>,
}

enum Act {
    Toggle(i64),
    Patch(i64, &'static str, &'static str),
    Delete(i64, String),
    OpenHost(i64),
}

enum DetailAct {
    SaveNotes,
    AttachFile,
    AttachText,
    OpenEvidence(i64),
    RemoveEvidence(i64),
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::Findings(pid) = cx.nav else { return };
    let ctx = ui.ctx().clone();
    if begin_frame(st, pid, cx.generation) {
        reload(st, cx, &ctx, pid);
    }
    poll_load(st, cx);
    poll_attach(st, &ctx);

    header(st, cx, ui, pid);
    ui.add_space(6.0);
    tiles(st, ui);
    ui.add_space(6.0);
    filters(st, ui);
    ui.add_space(6.0);

    if st.findings.is_empty() {
        ui.weak("No findings yet. They appear automatically when a check's alert pattern matches, or add one manually.");
    } else if st.visible.is_empty() {
        ui.weak("No findings match the filters.");
    } else {
        // Leave room for the details panel when a finding is expanded.
        let max = if st.detail.is_some() { ui.available_height() * 0.45 } else { f32::INFINITY };
        if let Some(act) = table(st, ui, max) {
            apply(st, cx, act);
        }
    }
    if st.detail.is_some() {
        ui.separator();
        egui::ScrollArea::vertical().id_salt("finding_detail").auto_shrink([false, false]).show(ui, |ui| {
            if let Some(act) = detail_panel(st, ui) {
                apply_detail(st, cx, act);
            }
        });
    }
    modals(st, cx, &ctx, pid);
}

// ------------------------------------------------------------------ pure helpers

/// Indices into `all` of the findings that pass both filters. Works on every row (F27).
fn visible_indices(all: &[Finding], sev: Option<Severity>, status: Option<FindingStatus>) -> Vec<usize> {
    all.iter()
        .enumerate()
        .filter(|(_, f)| sev.is_none_or(|s| f.severity == s) && status.is_none_or(|s| f.status == s))
        .map(|(i, _)| i)
        .collect()
}

/// What a frame must do about the cached data.
#[derive(Debug, PartialEq)]
enum Refresh {
    /// Another project: drop the whole view state, then load.
    Reset,
    /// Same project, but stale or edited: load, keep filters, expanded panel and modals.
    Reload,
    Keep,
}

fn refresh_action(project: Option<i64>, loaded: Option<u64>, dirty: bool, pid: i64, generation: u64) -> Refresh {
    if project != Some(pid) {
        Refresh::Reset
    } else if dirty || loaded != Some(generation) {
        Refresh::Reload
    } else {
        Refresh::Keep
    }
}

/// Applies `refresh_action`; true when the caller must reload the data now.
fn begin_frame(st: &mut State, pid: i64, generation: u64) -> bool {
    match refresh_action(st.project, st.loaded, st.dirty, pid, generation) {
        Refresh::Reset => {
            *st = State { project: Some(pid), ..State::default() };
            true
        }
        Refresh::Reload => true,
        Refresh::Keep => false,
    }
}

/// Fields of the New Finding modal.
#[derive(Clone, Debug, PartialEq)]
struct NewForm {
    title: String,
    severity: Severity,
    description: String,
    remediation: String,
    cvss_vector: String,
    cvss_score: String,
    cwe: String,
    cve: String,
}

impl Default for NewForm {
    fn default() -> Self {
        Self {
            title: String::new(),
            severity: Severity::Medium,
            description: String::new(),
            remediation: String::new(),
            cvss_vector: String::new(),
            cvss_score: String::new(),
            cwe: String::new(),
            cve: String::new(),
        }
    }
}

impl NewForm {
    /// The `findings::create` payload, or the message to show the user.
    fn to_fields(&self) -> Result<Value, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("Title required".into());
        }
        let mut m = serde_json::Map::new();
        m.insert("title".into(), json!(title));
        m.insert("severity".into(), json!(self.severity));
        for (key, text) in [
            ("description", &self.description),
            ("remediation", &self.remediation),
            ("cvss_vector", &self.cvss_vector),
            ("cwe", &self.cwe),
            ("cve", &self.cve),
        ] {
            if !text.trim().is_empty() {
                m.insert(key.into(), json!(text.trim()));
            }
        }
        let score = self.cvss_score.trim();
        if !score.is_empty() {
            match score.parse::<f64>() {
                Ok(n) if n.is_finite() => m.insert("cvss_score".into(), json!(n)),
                _ => return Err("CVSS score must be a number".into()),
            };
        }
        Ok(Value::Object(m))
    }
}

/// "CWE-79 · CVE-2024-1 · CVSS 7.5"; `None` when there is nothing to show.
fn cvss_line(f: &Finding) -> Option<String> {
    let score = f.cvss_score.filter(|s| *s != 0.0).map(|s| format!("CVSS {s}"));
    let parts: Vec<String> =
        [f.cwe.clone(), f.cve.clone(), score].into_iter().flatten().filter(|s| !s.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// "source: alert · discovered 2026-01-02 03:04:05 UTC".
fn source_line(f: &Finding) -> String {
    let mut s = format!("source: {}", f.source);
    if !f.discovered_at.is_empty() {
        let secs: String = f.discovered_at.chars().take(19).collect();
        s.push_str(&format!(" · discovered {secs} UTC"));
    }
    s
}

/// Evidence row text: the file name (or kind) for files, the first 80 characters for text.
fn evidence_label(ev: &Evidence) -> String {
    if ev.local_path.is_some() {
        ev.filename.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| ev.kind.clone())
    } else {
        ev.content.as_deref().unwrap_or_default().chars().take(80).collect()
    }
}

/// Sets one string field (`severity`, `status`, `notes`, ...) of a finding.
fn patch_field(c: &Connection, id: i64, key: &str, value: &str) -> anyhow::Result<()> {
    findings::update(c, id, &json!({ key: value }))
}

/// Attaches pasted text as an "Output excerpt". Empty text attaches nothing.
fn attach_text_evidence(c: &Connection, f: &Finding, content: &str) -> anyhow::Result<Option<i64>> {
    if content.is_empty() {
        return Ok(None);
    }
    evidence::attach_text(c, f.project_id, Some(f.id), "output_excerpt", content, Some("Output excerpt")).map(Some)
}

/// Attaches a file picked by the user to the finding's project.
fn attach_file_evidence(c: &Connection, paths: &Paths, f: &Finding, src: &Path) -> anyhow::Result<i64> {
    evidence::attach_file(c, paths, f.project_id, Some(f.id), None, src, None)
}

/// Opens a file with the desktop's default handler without blocking the UI.
fn open_with_desktop(path: &Path) -> anyhow::Result<()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("xdg-open: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// ------------------------------------------------------------------ data

/// What a reload reads: the list, the summary, and the open finding's evidence.
struct Loaded {
    findings: Vec<Finding>,
    summary: findings::Summary,
    detail_evidence: Option<Vec<Evidence>>,
}

/// Reads the project's findings on a blocking task (a project can have thousands); the result
/// is applied by [`poll_load`]. A newer request replaces an older one still running.
fn reload(st: &mut State, cx: &AppCtx, ctx: &egui::Context, pid: i64) {
    st.loaded = Some(cx.generation);
    st.dirty = false;
    let detail = st.detail.as_ref().map(|d| d.id);
    let (tx, rx) = std::sync::mpsc::channel();
    let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
    cx.rt.spawn_blocking(move || {
        let read = || -> anyhow::Result<Loaded> {
            let c = rustabars::db::open(&db_file)?;
            let findings = findings::list(&c, pid)?;
            let summary = findings::summary(&c, pid)?;
            let detail_evidence = match detail.filter(|id| findings.iter().any(|f| f.id == *id)) {
                Some(id) => Some(evidence::list_evidence(&c, id)?),
                None => None,
            };
            Ok(Loaded { findings, summary, detail_evidence })
        };
        let _ = tx.send(read());
        ctx.request_repaint();
    });
    st.load_rx = Some(rx);
}

/// Applies a finished reload.
fn poll_load(st: &mut State, cx: &mut AppCtx) {
    let Some(rx) = &st.load_rx else { return };
    match rx.try_recv() {
        Ok(Ok(l)) => {
            st.load_rx = None;
            apply_loaded(st, l);
        }
        Ok(Err(e)) => {
            st.load_rx = None;
            cx.toasts.push(format!("{e:#}"));
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => st.load_rx = None,
        Err(std::sync::mpsc::TryRecvError::Empty) => {}
    }
}

fn apply_loaded(st: &mut State, l: Loaded) {
    st.findings = l.findings;
    st.summary = l.summary;
    st.visible = visible_indices(&st.findings, st.sev_filter, st.status_filter);
    let still_there = st.detail.as_ref().is_some_and(|d| st.findings.iter().any(|f| f.id == d.id));
    if still_there {
        if let (Some(d), Some(list)) = (st.detail.as_mut(), l.detail_evidence) {
            d.evidence = list;
        }
    } else {
        st.detail = None;
    }
}

/// Reloads on the next frame (after our own change).
fn invalidate(st: &mut State) {
    st.dirty = true;
}

fn apply(st: &mut State, cx: &mut AppCtx, act: Act) {
    match act {
        Act::Toggle(id) => {
            if st.detail.as_ref().is_some_and(|d| d.id == id) {
                st.detail = None;
            } else if let Some(f) = st.findings.iter().find(|f| f.id == id) {
                let evidence = cx.report(evidence::list_evidence(&cx.conn, id)).unwrap_or_default();
                st.detail = Some(Detail { id, notes: f.notes.clone().unwrap_or_default(), evidence, status: None });
            }
        }
        Act::Patch(id, key, value) => {
            let r = patch_field(&cx.conn, id, key, value);
            cx.report(r);
            invalidate(st);
        }
        Act::Delete(id, title) => st.delete_target = Some((id, title)),
        Act::OpenHost(id) => cx.nav = Nav::Host(id),
    }
}

fn apply_detail(st: &mut State, cx: &mut AppCtx, act: DetailAct) {
    let Some(d) = st.detail.as_ref() else { return };
    let id = d.id;
    match act {
        DetailAct::SaveNotes => {
            let r = patch_field(&cx.conn, id, "notes", &d.notes);
            let ok = cx.report(r).is_some();
            if let Some(d) = st.detail.as_mut() {
                d.status = ok.then(|| "Notes saved".to_string());
            }
            invalidate(st);
        }
        DetailAct::AttachFile => {
            let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
            st.picker = Some(FilePicker::open(home));
        }
        DetailAct::AttachText => st.text_modal = Some(String::new()),
        DetailAct::OpenEvidence(ev_id) => {
            let r = evidence::resolve_file(&cx.conn, &cx.paths, ev_id).and_then(|p| open_with_desktop(&p));
            cx.report(r);
        }
        DetailAct::RemoveEvidence(ev_id) => {
            let r = evidence::delete_evidence(&cx.conn, ev_id);
            cx.report(r);
            invalidate(st);
        }
    }
}

// ------------------------------------------------------------------ drawing

fn header(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, pid: i64) {
    ui.horizontal(|ui| {
        ui.heading("Findings");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("+ New Finding").clicked() {
                st.new_form = Some(NewForm::default());
                st.new_error = None;
            }
        });
    });
    if ui.link("← Back to project").clicked() {
        cx.nav = Nav::Project(pid);
    }
}

fn tiles(st: &State, ui: &mut egui::Ui) {
    let s = &st.summary;
    ui.horizontal_wrapped(|ui| {
        for sev in Severity::ALL.iter().rev() {
            let n = match sev {
                Severity::Critical => s.critical,
                Severity::High => s.high,
                Severity::Medium => s.medium,
                Severity::Low => s.low,
                Severity::Info => s.info,
            };
            let c = severity_colors(*sev);
            tile(ui, &sev.as_str().to_uppercase(), n, c.fill, c.border, c.text);
        }
        tile(ui, "TOTAL", s.total, Color32::TRANSPARENT, Color32::from_gray(90), ui.visuals().text_color());
    });
}

fn tile(ui: &mut egui::Ui, label: &str, n: i64, fill: Color32, border: Color32, text: Color32) {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(label).small().color(text));
                ui.label(RichText::new(n.to_string()).size(22.0).strong().color(text));
            });
        });
}

fn filters(st: &mut State, ui: &mut egui::Ui) {
    let before = (st.sev_filter, st.status_filter);
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("findings_sev_filter")
            .selected_text(st.sev_filter.map_or("All severities", Severity::as_str))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut st.sev_filter, None, "All severities");
                for s in Severity::ALL.iter().rev() {
                    ui.selectable_value(&mut st.sev_filter, Some(*s), s.as_str());
                }
            });
        egui::ComboBox::from_id_salt("findings_status_filter")
            .selected_text(st.status_filter.map_or("All statuses", FindingStatus::as_str))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut st.status_filter, None, "All statuses");
                for s in FindingStatus::ALL {
                    ui.selectable_value(&mut st.status_filter, Some(*s), s.as_str());
                }
            });
    });
    if before != (st.sev_filter, st.status_filter) {
        st.visible = visible_indices(&st.findings, st.sev_filter, st.status_filter);
    }
}

fn table(st: &State, ui: &mut egui::Ui, max_height: f32) -> Option<Act> {
    let mut act = None;
    let selected = st.detail.as_ref().map(|d| d.id);
    TableBuilder::new(ui)
        .id_salt("findings_table")
        .striped(true)
        .max_scroll_height(max_height)
        .column(Column::exact(70.0))
        .column(Column::remainder().clip(true))
        .column(Column::exact(80.0))
        .column(Column::exact(100.0))
        .column(Column::exact(120.0))
        .column(Column::exact(60.0))
        .header(20.0, |mut h| {
            for t in ["Severity", "Title", "Host", "Set severity", "Set status", ""] {
                h.col(|ui| {
                    ui.strong(t);
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, st.visible.len(), |mut row| {
                let f = &st.findings[st.visible[row.index()]];
                row.set_selected(selected == Some(f.id));
                row.col(|ui| severity_badge(ui, f.severity));
                row.col(|ui| {
                    let mut title = RichText::new(&f.title);
                    if selected == Some(f.id) {
                        title = title.strong();
                    }
                    if ui.add(egui::Button::new(title).frame(false)).clicked() {
                        act = Some(Act::Toggle(f.id));
                    }
                    if f.occurrences > 1 {
                        ui.weak(format!("×{}", f.occurrences));
                    }
                });
                row.col(|ui| {
                    if let Some(h) = f.host_id
                        && ui.link(format!("host #{h}")).clicked()
                    {
                        act = Some(Act::OpenHost(h));
                    }
                });
                row.col(|ui| {
                    let mut sev = f.severity;
                    egui::ComboBox::from_id_salt(("sev", f.id)).selected_text(sev.as_str()).width(80.0).show_ui(ui, |ui| {
                        for s in Severity::ALL.iter().rev() {
                            ui.selectable_value(&mut sev, *s, s.as_str());
                        }
                    });
                    if sev != f.severity {
                        act = Some(Act::Patch(f.id, "severity", sev.as_str()));
                    }
                });
                row.col(|ui| {
                    let mut status = f.status;
                    egui::ComboBox::from_id_salt(("status", f.id)).selected_text(status.as_str()).width(100.0).show_ui(ui, |ui| {
                        for s in FindingStatus::ALL {
                            ui.selectable_value(&mut status, *s, s.as_str());
                        }
                    });
                    if status != f.status {
                        act = Some(Act::Patch(f.id, "status", status.as_str()));
                    }
                });
                row.col(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Delete").color(Color32::LIGHT_RED)).frame(false)).clicked() {
                        act = Some(Act::Delete(f.id, f.title.clone()));
                    }
                });
            });
        });
    act
}

fn detail_panel(st: &mut State, ui: &mut egui::Ui) -> Option<DetailAct> {
    let id = st.detail.as_ref()?.id;
    let f = st.findings.iter().find(|f| f.id == id)?.clone();
    let d = st.detail.as_mut()?;
    let mut act = None;

    ui.label(RichText::new(&f.title).strong());
    if let Some(t) = f.description.as_deref().filter(|t| !t.is_empty()) {
        ui.label(RichText::new("Description").weak());
        ui.label(t);
    }
    if let Some(t) = f.evidence_text.as_deref().filter(|t| !t.is_empty()) {
        egui::ScrollArea::horizontal().id_salt("finding_evidence_text").show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(t).monospace().small()).extend());
        });
    }
    if let Some(t) = f.remediation.as_deref().filter(|t| !t.is_empty()) {
        ui.label(RichText::new("Remediation").weak());
        ui.label(t);
    }
    if let Some(l) = cvss_line(&f) {
        ui.label(RichText::new(l).small());
    }
    ui.label(RichText::new(source_line(&f)).small().weak());
    ui.separator();

    ui.label(RichText::new("Notes").small().weak());
    ui.add(
        egui::TextEdit::multiline(&mut d.notes)
            .hint_text("Analyst notes…")
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    ui.horizontal(|ui| {
        if ui.button("Save notes").clicked() {
            act = Some(DetailAct::SaveNotes);
        }
        if let Some(s) = &d.status {
            ui.weak(s);
        }
    });
    ui.separator();

    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Evidence ({})", d.evidence.len())).small().weak());
        if ui.link("+ File").clicked() {
            act = Some(DetailAct::AttachFile);
        }
        if ui.link("+ Text/Output").clicked() {
            act = Some(DetailAct::AttachText);
        }
    });
    for ev in &d.evidence {
        ui.horizontal(|ui| {
            let label = evidence_label(ev);
            if ev.local_path.is_some() {
                if ui.link(label).on_hover_text("Open with the default application").clicked() {
                    act = Some(DetailAct::OpenEvidence(ev.id));
                }
            } else {
                let r = ui.label(RichText::new(label).monospace().small());
                if let Some(full) = ev.content.as_deref() {
                    r.on_hover_text(full);
                }
            }
            if let Some(c) = ev.caption.as_deref().filter(|c| !c.is_empty()) {
                ui.weak(format!("— {c}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("remove").color(Color32::LIGHT_RED)).frame(false)).clicked() {
                    act = Some(DetailAct::RemoveEvidence(ev.id));
                }
            });
        });
    }
    act
}

fn modals(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    new_finding_modal(st, cx, ctx, pid);

    if let Some((id, title)) = st.delete_target.clone() {
        match confirm(ctx, "finding-delete", &format!("Delete finding \"{title}\"?")) {
            Some(true) => {
                st.delete_target = None;
                let r = findings::delete(&cx.conn, id);
                cx.report(r);
                invalidate(st);
            }
            Some(false) => st.delete_target = None,
            None => {}
        }
    }

    if let Some(p) = st.picker.as_mut() {
        match p.show(ctx) {
            Some(PickResult::Chosen(path)) => {
                st.picker = None;
                attach_picked_file(st, cx, &path);
            }
            Some(PickResult::Cancelled) => st.picker = None,
            None => {}
        }
    }

    text_modal(st, cx, ctx);
}

fn attach_picked_file(st: &mut State, cx: &mut AppCtx, path: &Path) {
    let Some(id) = st.detail.as_ref().map(|d| d.id) else { return };
    let (paths, path) = (cx.paths.clone(), path.to_path_buf());
    let (tx, rx) = std::sync::mpsc::channel();
    // The copy can be up to 25 MiB: do it on a blocking thread with its own connection.
    cx.rt.spawn_blocking(move || {
        let r = rustabars::db::open(&paths.db_file()).and_then(|c| {
            let f = findings::get(&c, id)?;
            attach_file_evidence(&c, &paths, &f, &path)
        });
        let _ = tx.send(r);
    });
    st.attach_rx = Some(rx);
    if let Some(d) = st.detail.as_mut() {
        d.status = Some("Attaching file…".to_string());
    }
}

/// Collects the result of a background file attach.
fn poll_attach(st: &mut State, ctx: &egui::Context) {
    let Some(rx) = st.attach_rx.as_ref() else { return };
    match rx.try_recv() {
        Ok(r) => {
            st.attach_rx = None;
            let msg = match r {
                Ok(_) => "Evidence added".to_string(),
                Err(e) => format!("Attach failed: {e:#}"),
            };
            if let Some(d) = st.detail.as_mut() {
                d.status = Some(msg);
            }
            invalidate(st);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint(),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => st.attach_rx = None,
    }
}

fn text_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(text) = st.text_modal.as_mut() else { return };
    let mut attach = false;
    let mut cancel = false;
    let r = egui::Modal::new(egui::Id::unique("finding_text_evidence")).show(ctx, |ui| {
        ui.set_width(480.0);
        ui.heading("Attach text evidence");
        ui.label("Paste evidence text / command output:");
        ui.add(egui::TextEdit::multiline(text).desired_rows(8).desired_width(f32::INFINITY).code_editor());
        ui.horizontal(|ui| {
            if ui.add_enabled(!text.is_empty(), egui::Button::new("Attach")).clicked() {
                attach = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if r.is_top_modal && !r.any_popup_open && esc_pressed(ctx) {
        cancel = true;
    }
    if attach {
        let content = st.text_modal.take().unwrap_or_default();
        let id = st.detail.as_ref().map(|d| d.id);
        let f = id.and_then(|id| st.findings.iter().find(|f| f.id == id));
        if let Some(f) = f {
            let ok = cx.report(attach_text_evidence(&cx.conn, f, &content)).is_some();
            if let Some(d) = st.detail.as_mut() {
                d.status = ok.then(|| "Text attached".to_string());
            }
            invalidate(st);
        }
    } else if cancel {
        st.text_modal = None;
    }
}

fn new_finding_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, pid: i64) {
    let Some(form) = st.new_form.as_mut() else { return };
    let mut submit = false;
    let mut cancel = false;
    let error = st.new_error.clone();
    let r = egui::Modal::new(egui::Id::unique("new_finding")).show(ctx, |ui| {
        ui.set_width(480.0);
        ui.heading("New Finding");
        let title = ui.add(egui::TextEdit::singleline(&mut form.title).hint_text("Title").desired_width(f32::INFINITY));
        if title.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
        }
        egui::ComboBox::from_id_salt("new_finding_sev").selected_text(form.severity.as_str()).show_ui(ui, |ui| {
            for s in Severity::ALL.iter().rev() {
                ui.selectable_value(&mut form.severity, *s, s.as_str());
            }
        });
        ui.add(egui::TextEdit::multiline(&mut form.description).hint_text("Description").desired_rows(3).desired_width(f32::INFINITY));
        ui.add(egui::TextEdit::multiline(&mut form.remediation).hint_text("Remediation").desired_rows(3).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut form.cwe).hint_text("CWE").desired_width(90.0));
            ui.add(egui::TextEdit::singleline(&mut form.cve).hint_text("CVE").desired_width(130.0));
            ui.add(egui::TextEdit::singleline(&mut form.cvss_score).hint_text("CVSS score").desired_width(80.0));
        });
        ui.add(egui::TextEdit::singleline(&mut form.cvss_vector).hint_text("CVSS vector").desired_width(f32::INFINITY));
        if let Some(e) = &error {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        ui.horizontal(|ui| {
            if ui.button("Create").clicked() {
                submit = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if r.is_top_modal && !r.any_popup_open && esc_pressed(ctx) {
        cancel = true;
    }
    if submit {
        match form.to_fields() {
            Err(e) => st.new_error = Some(e),
            Ok(fields) => {
                if cx.report(findings::create(&cx.conn, pid, &fields)).is_some() {
                    st.new_form = None;
                    st.new_error = None;
                    invalidate(st);
                }
            }
        }
    } else if cancel {
        st.new_form = None;
        st.new_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::{evidence, findings};
    use serde_json::json;

    fn db() -> (Connection, i64) {
        let c = rustabars::db::open_memory().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('p')", []).unwrap();
        (c, 1)
    }

    fn mk(c: &Connection, title: &str, sev: &str, status: &str) -> i64 {
        findings::create(c, 1, &json!({"title": title, "severity": sev, "status": status})).unwrap()
    }

    #[test]
    fn f27_filters_over_all_rows() {
        let (c, p) = db();
        // Far more than the old 200-row window; the one match is deep in the list.
        for i in 0..650 {
            mk(&c, &format!("f{i}"), "info", "open");
        }
        mk(&c, "needle", "critical", "confirmed");
        let all = findings::list(&c, p).unwrap();
        assert_eq!(all.len(), 651);
        assert_eq!(visible_indices(&all, None, None).len(), 651);
        let hit = visible_indices(&all, Some(Severity::Critical), Some(FindingStatus::Confirmed));
        assert_eq!(hit.len(), 1);
        assert_eq!(all[hit[0]].title, "needle");
        assert_eq!(visible_indices(&all, Some(Severity::Info), None).len(), 650);
        assert_eq!(visible_indices(&all, None, Some(FindingStatus::Confirmed)).len(), 1);
        assert!(visible_indices(&all, Some(Severity::Low), None).is_empty());
    }

    #[test]
    fn new_finding_form() {
        let mut f = NewForm::default();
        assert_eq!(f.severity, Severity::Medium);
        assert_eq!(f.to_fields().unwrap_err(), "Title required");
        f.title = "   ".into();
        assert_eq!(f.to_fields().unwrap_err(), "Title required");
        f.title = "  SQLi  ".into();
        assert_eq!(f.to_fields().unwrap(), json!({"title": "SQLi", "severity": "medium"}));
        f.severity = Severity::High;
        f.description = "d".into();
        f.remediation = "r".into();
        f.cwe = "CWE-89".into();
        f.cve = "CVE-1".into();
        f.cvss_vector = "AV:N".into();
        f.cvss_score = " 9.8 ".into();
        assert_eq!(
            f.to_fields().unwrap(),
            json!({"title": "SQLi", "severity": "high", "description": "d", "remediation": "r",
                   "cvss_vector": "AV:N", "cvss_score": 9.8, "cwe": "CWE-89", "cve": "CVE-1"})
        );
        f.cvss_score = "high".into();
        assert!(f.to_fields().unwrap_err().contains("CVSS"));
        // The payload is accepted by the library.
        let (c, p) = db();
        f.cvss_score = "9.8".into();
        let id = findings::create(&c, p, &f.to_fields().unwrap()).unwrap();
        assert_eq!(findings::get(&c, id).unwrap().cvss_score, Some(9.8));
    }

    #[test]
    fn row_actions() {
        let (c, _) = db();
        let id = mk(&c, "t", "low", "open");
        patch_field(&c, id, "severity", "critical").unwrap();
        patch_field(&c, id, "status", "false_positive").unwrap();
        let f = findings::get(&c, id).unwrap();
        assert_eq!((f.severity, f.status), (Severity::Critical, FindingStatus::FalsePositive));
        assert!(patch_field(&c, id, "severity", "bogus").is_err());
        findings::delete(&c, id).unwrap();
        assert!(findings::get(&c, id).is_err());
    }

    #[test]
    fn expanded_row_notes_save() {
        let (c, _) = db();
        let id = mk(&c, "t", "low", "open");
        patch_field(&c, id, "notes", "check the admin panel").unwrap();
        assert_eq!(findings::get(&c, id).unwrap().notes.as_deref(), Some("check the admin panel"));

        let mut f = findings::get(&c, id).unwrap();
        assert_eq!(cvss_line(&f), None);
        f.cwe = Some("CWE-79".into());
        f.cve = Some(String::new());
        f.cvss_score = Some(7.5);
        assert_eq!(cvss_line(&f).as_deref(), Some("CWE-79 · CVSS 7.5"));
        f.cvss_score = Some(9.0);
        f.cwe = None;
        assert_eq!(cvss_line(&f).as_deref(), Some("CVSS 9"));
        f.cvss_score = Some(0.0);
        assert_eq!(cvss_line(&f), None);

        f.source = "alert".into();
        f.discovered_at = "2026-01-02 03:04:05.678".into();
        assert_eq!(source_line(&f), "source: alert · discovered 2026-01-02 03:04:05 UTC");
        f.discovered_at = String::new();
        assert_eq!(source_line(&f), "source: alert");
    }

    #[test]
    fn evidence_panel() {
        let (c, p) = db();
        let id = mk(&c, "t", "low", "open");
        let f = findings::get(&c, id).unwrap();

        // Text: empty attaches nothing, otherwise an output excerpt with the React caption.
        assert_eq!(attach_text_evidence(&c, &f, "").unwrap(), None);
        let long = "x".repeat(200);
        let ev_id = attach_text_evidence(&c, &f, &long).unwrap().unwrap();

        // File: stored in the evidence store, listed newest first.
        let root = std::env::temp_dir().join(format!("rustabars-findings-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::under(&root);
        paths.ensure().unwrap();
        let src = root.join("shot.png");
        std::fs::write(&src, b"png").unwrap();
        let file_id = attach_file_evidence(&c, &paths, &f, &src).unwrap();

        let list = evidence::list_evidence(&c, id).unwrap();
        assert_eq!(list.iter().map(|e| e.id).collect::<Vec<_>>(), vec![file_id, ev_id]);
        assert_eq!(list[0].project_id, Some(p));
        assert_eq!(evidence_label(&list[0]), "shot.png");
        assert_eq!(evidence_label(&list[1]), "x".repeat(80));
        assert_eq!(list[1].caption.as_deref(), Some("Output excerpt"));
        assert!(evidence::resolve_file(&c, &paths, file_id).unwrap().is_file());

        // File evidence without a name falls back to its kind.
        let mut nameless = list[0].clone();
        nameless.filename = None;
        assert_eq!(evidence_label(&nameless), "screenshot");

        evidence::delete_evidence(&c, ev_id).unwrap();
        assert_eq!(evidence::list_evidence(&c, id).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_on_finding_created() {
        assert_eq!(refresh_action(None, None, false, 1, 0), Refresh::Reset);
        assert_eq!(refresh_action(Some(1), Some(5), false, 1, 5), Refresh::Keep);
        // Any bus event (e.g. FindingCreated) bumps the generation.
        assert_eq!(refresh_action(Some(1), Some(5), false, 1, 6), Refresh::Reload);
        assert_eq!(refresh_action(Some(1), Some(5), true, 1, 5), Refresh::Reload);
        assert_eq!(refresh_action(Some(1), Some(5), false, 2, 5), Refresh::Reset);
    }

    /// A reload that arrives after the finding was deleted closes its detail panel.
    #[test]
    fn finished_reload_drops_the_detail_of_a_vanished_finding() {
        let mut st = State { detail: Some(Detail { id: 7, notes: String::new(), evidence: vec![], status: None }), ..State::default() };
        apply_loaded(&mut st, Loaded { findings: vec![], summary: Default::default(), detail_evidence: None });
        assert!(st.detail.is_none() && st.visible.is_empty());
    }

    #[test]
    fn own_edit_keeps_view_state_but_project_switch_resets() {
        let mut st = State::default();
        assert!(begin_frame(&mut st, 1, 0));
        st.loaded = Some(0);
        st.sev_filter = Some(Severity::High);
        st.status_filter = Some(FindingStatus::Open);
        st.detail = Some(Detail { id: 7, notes: "n".into(), evidence: vec![], status: Some("Notes saved".into()) });
        st.text_modal = Some("typed".into());
        assert!(!begin_frame(&mut st, 1, 0));

        // An edit (or a bus event) reloads but keeps filters, panel, feedback and modals.
        invalidate(&mut st);
        assert!(begin_frame(&mut st, 1, 0));
        assert_eq!(st.sev_filter, Some(Severity::High));
        assert_eq!(st.status_filter, Some(FindingStatus::Open));
        assert_eq!(st.detail.as_ref().map(|d| (d.id, d.status.clone())), Some((7, Some("Notes saved".to_string()))));
        assert_eq!(st.text_modal.as_deref(), Some("typed"));
        st.dirty = false; // what `reload` does
        st.loaded = Some(1);
        assert!(begin_frame(&mut st, 1, 2));
        assert_eq!(st.sev_filter, Some(Severity::High));

        // Another project starts from scratch.
        assert!(begin_frame(&mut st, 2, 2));
        assert_eq!((st.project, st.sev_filter, st.detail.is_none(), st.text_modal), (Some(2), None, true, None));
    }
}
