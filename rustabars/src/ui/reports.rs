//! Reports screen (markdown only): pick a project, generate a report off the UI thread,
//! list the project's past reports, open one in a read-only view, save a copy elsewhere.

use super::AppCtx;
use super::widgets::{self, FilePicker, PickResult};
use anyhow::{Context, Result, bail};
use eframe::egui;
use rustabars::db::{self, Paths};
use rustabars::{projects, report};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::SystemTime;

/// One past report file shown in the list.
#[derive(Debug, Clone, PartialEq)]
struct ReportRow {
    path: PathBuf,
    name: String,
    size: u64,
    /// UTC "YYYY-MM-DD HH:MM".
    modified: String,
}

/// The Generate form: which project and whether to include execution logs.
#[derive(Debug, Clone, PartialEq)]
struct Form {
    project: Option<i64>,
    include_logs: bool,
}

impl Default for Form {
    fn default() -> Self {
        Self { project: None, include_logs: true }
    }
}

impl Form {
    /// The button is live once a project is chosen and no generation is running.
    fn can_export(&self, busy: bool) -> bool {
        self.project.is_some() && !busy
    }

    /// Keeps the chosen project while it still exists, else falls back to the first one.
    fn reconcile(&mut self, ids: &[i64]) {
        if !self.project.is_some_and(|p| ids.contains(&p)) {
            self.project = ids.first().copied();
        }
    }
}

/// An open read-only view of one report.
struct Viewer {
    name: String,
    lines: Vec<String>,
}

#[derive(Default)]
pub struct State {
    form: Form,
    /// (id, name) of every live project.
    projects: Vec<(i64, String)>,
    rows: Vec<ReportRow>,
    /// `(generation, project)` the cached lists were loaded for.
    loaded: Option<(u64, Option<i64>)>,
    generating: Option<Receiver<Result<PathBuf, String>>>,
    viewer: Option<Viewer>,
    /// Save-copy dialog together with the report being copied.
    picker: Option<(FilePicker, PathBuf)>,
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    poll_generation(st, cx, &ctx);
    reload_if_stale(st, cx);

    ui.heading("Reports");
    ui.label("Generate and manage penetration test reports (Markdown)");
    ui.add_space(8.0);

    generate_form(st, cx, ui, &ctx);
    ui.add_space(8.0);
    ui.separator();
    ui.strong("Generated Reports");
    report_list(st, cx, ui);

    show_viewer(st, &ctx);
    show_picker(st, cx, &ctx);
}

/// Reloads the project list and the selected project's reports when the data
/// generation or the selection changed.
fn reload_if_stale(st: &mut State, cx: &mut AppCtx) {
    if st.loaded == Some((cx.generation, st.form.project)) {
        return;
    }
    if let Some(list) = cx.report(projects::list(&cx.conn)) {
        st.projects = list.into_iter().map(|s| (s.project.id, s.project.name)).collect();
    }
    let ids: Vec<i64> = st.projects.iter().map(|p| p.0).collect();
    st.form.reconcile(&ids);
    st.rows = match st.form.project {
        Some(id) => cx.report(load_rows(&cx.paths, id)).unwrap_or_default(),
        None => Vec::new(),
    };
    st.loaded = Some((cx.generation, st.form.project));
}

fn poll_generation(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(rx) = &st.generating else { return };
    match rx.try_recv() {
        Ok(result) => {
            st.generating = None;
            match result {
                Ok(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    cx.toasts.push(format!("Report generated: {name}"));
                    st.loaded = None; // re-list
                }
                Err(e) => cx.toasts.push(format!("Failed to generate report: {e}")),
            }
        }
        Err(TryRecvError::Empty) => ctx.request_repaint(),
        Err(TryRecvError::Disconnected) => {
            st.generating = None;
            cx.toasts.push("Failed to generate report: worker stopped".into());
        }
    }
}

fn generate_form(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, ctx: &egui::Context) {
    let busy = st.generating.is_some();
    ui.horizontal(|ui| {
        ui.label("Project");
        let selected = st
            .projects
            .iter()
            .find(|p| Some(p.0) == st.form.project)
            .map_or("Select a project", |p| p.1.as_str());
        egui::ComboBox::from_id_salt("reports_project").width(260.0).selected_text(selected).show_ui(ui, |ui| {
            for (id, name) in &st.projects {
                ui.selectable_value(&mut st.form.project, Some(*id), name);
            }
        });
        ui.checkbox(&mut st.form.include_logs, "Include execution logs");
        if ui.add_enabled(st.form.can_export(busy), egui::Button::new("Export Markdown")).clicked()
            && let Some(id) = st.form.project
        {
            st.generating = Some(spawn_generate(cx, id, st.form.include_logs));
            ctx.request_repaint();
        }
        if busy {
            ui.spinner();
            ui.label("Generating...");
        }
    });
}

/// Runs report generation on a blocking thread with its own connection.
fn spawn_generate(cx: &AppCtx, project_id: i64, include_logs: bool) -> Receiver<Result<PathBuf, String>> {
    let (tx, rx) = channel();
    let paths = cx.paths.clone();
    cx.rt.spawn_blocking(move || {
        let r = db::open(&paths.db_file())
            .and_then(|c| report::generate_with(&c, &paths, project_id, include_logs))
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(r);
    });
    rx
}

fn report_list(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    if st.form.project.is_none() {
        ui.weak("Create a project first, then generate its report here.");
        return;
    }
    if st.rows.is_empty() {
        ui.weak("No reports generated yet for this project");
        return;
    }
    let mut open: Option<PathBuf> = None;
    let mut save: Option<PathBuf> = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for row in &st.rows {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&row.name).strong());
                    ui.weak(format!("{}    {}", widgets::human_size(row.size), row.modified));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Save copy as").clicked() {
                        save = Some(row.path.clone());
                    }
                    if ui.button("Open").clicked() {
                        open = Some(row.path.clone());
                    }
                });
            });
            ui.separator();
        }
    });
    if let Some(path) = open {
        // Reading one report file is a single quick read; generation is what runs off-thread.
        let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()));
        if let Some(text) = cx.report(text) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            st.viewer = Some(Viewer { name, lines: text.lines().map(str::to_owned).collect() });
        }
    }
    if let Some(src) = save {
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let start = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        st.picker = Some((FilePicker::save(start, &name).with_filter(&["md"]), src));
    }
}

fn show_viewer(st: &mut State, ctx: &egui::Context) {
    let Some(v) = &st.viewer else { return };
    let mut close = false;
    let r = egui::Modal::new(egui::Id::unique("report_viewer")).show(ctx, |ui| {
        let area = ctx.content_rect().size();
        ui.set_width((area.x * 0.8).clamp(320.0, 1100.0));
        ui.horizontal(|ui| {
            ui.heading(&v.name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
        ui.separator();
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::ScrollArea::both()
            .max_height((area.y * 0.7).max(200.0))
            .auto_shrink([false, false])
            .show_rows(ui, row_h, v.lines.len(), |ui, range| {
                for line in &v.lines[range] {
                    ui.add(egui::Label::new(egui::RichText::new(line).monospace()).extend());
                }
            });
    });
    if close || (r.is_top_modal && !r.any_popup_open && widgets::esc_pressed(ctx)) {
        st.viewer = None;
    }
}

fn show_picker(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some((picker, src)) = st.picker.as_mut() else { return };
    match picker.show(ctx) {
        Some(PickResult::Chosen(dst)) => {
            let src = src.clone();
            st.picker = None;
            match copy_report(&src, &dst) {
                Ok(()) => cx.toasts.push(format!("Report saved to {}", dst.display())),
                Err(e) => cx.toasts.push(format!("Failed to save report: {e:#}")),
            }
        }
        Some(PickResult::Cancelled) => st.picker = None,
        None => {}
    }
}

/// Past reports of one project, newest first. A file that cannot be stat'ed is skipped.
fn load_rows(paths: &Paths, project_id: i64) -> Result<Vec<ReportRow>> {
    Ok(report::list(paths, project_id)?
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some(ReportRow {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                size: meta.len(),
                modified: meta.modified().map(format_utc).unwrap_or_default(),
                path,
            })
        })
        .collect())
}

/// Copies a report to a user-chosen path. Refuses to copy a file onto itself.
fn copy_report(src: &Path, dst: &Path) -> Result<()> {
    if dst == src || (dst.exists() && dst.canonicalize().ok() == src.canonicalize().ok()) {
        bail!("Choose a different file than the report itself");
    }
    std::fs::copy(src, dst).with_context(|| format!("copy to {}", dst.display()))?;
    Ok(())
}

/// "YYYY-MM-DD HH:MM" in UTC (civil-from-days).
fn format_utc(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rustabars-reports-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn export_form() {
        let mut f = Form::default();
        assert!(f.include_logs, "logs default on");
        assert!(!f.can_export(false), "no project selected");
        f.reconcile(&[7, 3]);
        assert_eq!(f.project, Some(7), "first project picked");
        assert!(f.can_export(false));
        assert!(!f.can_export(true), "disabled while generating");
        f.project = Some(3);
        f.reconcile(&[7, 3]);
        assert_eq!(f.project, Some(3), "selection kept");
        f.reconcile(&[9]);
        assert_eq!(f.project, Some(9), "deleted project falls back");
        f.reconcile(&[]);
        assert_eq!(f.project, None);
    }

    #[test]
    fn write_to_chosen_path() {
        let d = tmp("copy");
        let src = d.join("report_p1_x_20260101_000000.md");
        std::fs::write(&src, "# R\n").unwrap();
        let dst = d.join("copy.md");
        copy_report(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "# R\n");
        assert!(copy_report(&src, &src).is_err(), "same path refused");
        assert!(copy_report(&src, &d.join("no/such/dir/x.md")).is_err());
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "# R\n");
    }

    #[test]
    fn rows_come_from_report_list() {
        let paths = Paths::under(&tmp("rows"));
        assert!(load_rows(&paths, 1).unwrap().is_empty());
        std::fs::create_dir_all(paths.reports_dir()).unwrap();
        std::fs::write(paths.reports_dir().join("report_p1_a_20260101_000000.md"), "abc").unwrap();
        std::fs::write(paths.reports_dir().join("report_p2_b_20260101_000000.md"), "x").unwrap();
        let rows = load_rows(&paths, 1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "report_p1_a_20260101_000000.md");
        assert_eq!(rows[0].size, 3);
    }

    #[test]
    fn utc_format() {
        assert_eq!(format_utc(SystemTime::UNIX_EPOCH), "1970-01-01 00:00");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_782_000_000 + 61);
        assert_eq!(format_utc(t), "2026-06-21 00:01");
        let leap = SystemTime::UNIX_EPOCH + Duration::from_secs(951_782_400 + 3600 * 13 + 60 * 5);
        assert_eq!(format_utc(leap), "2000-02-29 13:05");
    }
}
