//! Output viewer (task 39). Embeddable panel: `show(st, cx, ui, execution_id)`.
//!
//! While a run is active the text comes from `cx.live` (stdout and stderr interleaved,
//! D1); once it is terminal the viewer switches to the stored stdout/stderr. The text is
//! indexed once (newline offsets, extended incrementally while it grows) and only the
//! visible rows are laid out, so 5 MB of output stays responsive.
//!
//! Single trivial queries on the UI connection (no lib function exists for them):
//! the execution row by id, the run history of its checklist item, a cheap
//! `updated_at` probe on every generation change, and the delete of a finished run.

use super::{AppCtx, widgets};
use eframe::egui::{self, Color32, FontId, RichText, TextFormat, text::LayoutJob};
use rusqlite::OptionalExtension;
use rustabars::events::Event;
use rustabars::model::{ExecStatus, Execution, Severity};
use std::borrow::Cow;
use std::time::Duration;

/// Longest slice of one line that is laid out; the rest is replaced by a marker.
const MAX_LINE_BYTES: usize = 20_000;

// ------------------------------------------------------------------ pure logic

/// Newline offsets of a text, extended incrementally when the text only grows.
#[derive(Default)]
struct LineIndex {
    nl: Vec<usize>,
    scanned: usize,
}

impl LineIndex {
    fn update(&mut self, text: &str) {
        if text.len() < self.scanned {
            *self = Self::default();
        }
        // A different text with the same view key can leave `scanned` off a char boundary.
        let Some(tail) = text.get(self.scanned..) else {
            *self = Self::default();
            return self.update(text);
        };
        let from = self.scanned;
        self.nl.extend(tail.match_indices('\n').map(|(i, _)| from + i));
        self.scanned = text.len();
    }

    /// Lines of the text; a trailing newline does not start another line.
    fn count(&self) -> usize {
        let tail = self.scanned > self.nl.last().map_or(0, |n| n + 1);
        self.nl.len() + usize::from(tail)
    }

    fn line<'a>(&self, text: &'a str, i: usize) -> &'a str {
        let start = if i == 0 { 0 } else { self.nl[i - 1] + 1 };
        let end = self.nl.get(i).copied().unwrap_or(text.len());
        text[start..end].strip_suffix('\r').unwrap_or(&text[start..end])
    }
}

/// Lower-cases `s` keeping every byte offset (chars whose lower case has another
/// width stay as they are), so match offsets in the folded text apply to the original.
fn fold(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return if s.bytes().any(|b| b.is_ascii_uppercase()) { Cow::Owned(s.to_ascii_lowercase()) } else { Cow::Borrowed(s) };
    }
    Cow::Owned(
        s.chars()
            .map(|c| {
                let mut l = c.to_lowercase();
                match (l.next(), l.next()) {
                    (Some(x), None) if x.len_utf8() == c.len_utf8() => x,
                    _ => c,
                }
            })
            .collect(),
    )
}

/// Case-insensitive, non-overlapping occurrences of `needle_lc` (already folded) in `line`.
fn find_ranges(line: &str, needle_lc: &str) -> Vec<(usize, usize)> {
    if needle_lc.is_empty() {
        return Vec::new();
    }
    fold(line).match_indices(needle_lc).map(|(i, m)| (i, i + m.len())).collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Match {
    line: usize,
    start: usize,
    end: usize,
}

/// Search hits, kept across frames; only new complete lines are scanned when text grows.
#[derive(Default)]
struct MatchCache {
    term: String,
    done: usize,
    list: Vec<Match>,
}

impl MatchCache {
    fn update(&mut self, text: &str, idx: &LineIndex, term: &str) {
        if term != self.term {
            *self = Self { term: term.to_string(), ..Self::default() };
        }
        let needle = fold(term).into_owned();
        if needle.is_empty() {
            return;
        }
        let done = self.done;
        self.list.retain(|m| m.line < done);
        for i in done..idx.count() {
            for (start, end) in find_ranges(idx.line(text, i), &needle) {
                self.list.push(Match { line: i, start, end });
            }
        }
        self.done = idx.nl.len();
    }
}

/// Next or previous match index with wraparound.
fn step_match(cur: usize, total: usize, forward: bool) -> usize {
    if total == 0 {
        0
    } else if forward {
        (cur + 1) % total
    } else {
        (cur + total - 1) % total
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Filter {
    term: String,
    inverted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Logic {
    #[default]
    And,
    Or,
}

/// Adds a trimmed filter unless an equal one (ignoring case) exists. Returns whether it was added.
fn add_filter(filters: &mut Vec<Filter>, input: &str) -> bool {
    let term = input.trim();
    if term.is_empty() || filters.iter().any(|f| f.term.to_lowercase() == term.to_lowercase()) {
        return false;
    }
    filters.push(Filter { term: term.to_string(), inverted: false });
    true
}

/// grep-like decision for one line: any exclude term hides it; include terms combine with AND/OR.
fn line_passes(line: &str, filters: &[Filter], logic: Logic) -> bool {
    let lc = fold(line);
    let has = |f: &Filter| lc.contains(fold(&f.term).as_ref());
    if filters.iter().any(|f| f.inverted && has(f)) {
        return false;
    }
    let mut inc = filters.iter().filter(|f| !f.inverted).peekable();
    if inc.peek().is_none() {
        return true;
    }
    match logic {
        Logic::And => inc.all(has),
        Logic::Or => inc.any(has),
    }
}

/// Indices of the lines that pass the filters; incremental like `MatchCache`.
#[derive(Default)]
struct FilterCache {
    sig: (Vec<Filter>, Logic),
    done: usize,
    lines: Vec<usize>,
}

impl FilterCache {
    fn update(&mut self, text: &str, idx: &LineIndex, filters: &[Filter], logic: Logic) {
        if self.sig.0 != filters || self.sig.1 != logic {
            *self = Self { sig: (filters.to_vec(), logic), ..Self::default() };
        }
        let done = self.done;
        self.lines.retain(|&l| l < done);
        for i in done..idx.count() {
            if line_passes(idx.line(text, i), filters, logic) {
                self.lines.push(i);
            }
        }
        self.done = idx.nl.len();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Src {
    Live,
    Stdout,
    Stderr,
    Parsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Stream {
    #[default]
    Stdout,
    Stderr,
}

/// D1: an active run shows the live buffer; a finished one shows the stored stream.
fn output_source(status: ExecStatus, stream: Stream) -> Src {
    match (status.is_terminal(), stream) {
        (false, _) => Src::Live,
        (true, Stream::Stdout) => Src::Stdout,
        (true, Stream::Stderr) => Src::Stderr,
    }
}

fn clamp_font(size: f32, delta: f32) -> f32 {
    (size + delta).clamp(8.0, 24.0)
}

/// "2026-12-08 12:34:56.789" -> "2026-12-08 12:34" (UTC, as stored).
fn short_time(ts: &str) -> &str {
    ts.get(..16).unwrap_or(ts)
}

// ------------------------------------------------------------------ state

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab {
    #[default]
    Output,
    Parsed,
    Alerts,
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Mode {
    #[default]
    Highlight,
    Filter,
}

/// Identity of the cached text: execution, source, and a version bumped whenever the row is reloaded.
type ViewKey = (i64, Src, u64);

/// Per-text view state: index, search and filter caches, scroll request.
#[derive(Default)]
struct View {
    key: Option<ViewKey>,
    idx: LineIndex,
    mode: Mode,
    search: String,
    cur: usize,
    matches: MatchCache,
    filters: Vec<Filter>,
    logic: Logic,
    filter_input: String,
    filtered: FilterCache,
    jump: Option<usize>,
}

struct HistoryRow {
    id: i64,
    version: i64,
    status: ExecStatus,
    started_at: Option<String>,
}

struct AlertRow {
    severity: Severity,
    pattern: String,
    matched_text: String,
    context_line: Option<String>,
}

pub struct State {
    arg: Option<i64>,
    selected: Option<i64>,
    gen_seen: u64,
    /// Bumped on every row (re)load so view caches never outlive their text.
    ver: u64,
    /// Fingerprint of the item's runs; the history is re-read only when it changes.
    hist_stamp: Option<HistStamp>,
    row: Option<Execution>,
    parsed: String,
    alerts: Vec<AlertRow>,
    history: Vec<HistoryRow>,
    tab: Tab,
    stream: Stream,
    font: f32,
    out_view: View,
    parsed_view: View,
    fullscreen: bool,
    viewport_h: f32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            arg: None,
            selected: None,
            gen_seen: u64::MAX,
            ver: 0,
            hist_stamp: None,
            row: None,
            parsed: String::new(),
            alerts: Vec::new(),
            history: Vec::new(),
            tab: Tab::Output,
            stream: Stream::Stdout,
            font: 12.0,
            out_view: View::default(),
            parsed_view: View::default(),
            fullscreen: false,
            viewport_h: 400.0,
        }
    }
}

// ------------------------------------------------------------------ loading

fn load_row(c: &rusqlite::Connection, id: i64) -> anyhow::Result<Option<Execution>> {
    Ok(c.query_row("SELECT * FROM executions WHERE id = ?1", [id], Execution::from_row).optional()?)
}

fn load_history(c: &rusqlite::Connection, item_id: i64) -> anyhow::Result<Vec<HistoryRow>> {
    let mut s = c.prepare("SELECT id, version, status, started_at FROM executions WHERE item_id = ?1 ORDER BY created_at DESC, id DESC")?;
    let rows =
        s.query_map([item_id], |r| Ok(HistoryRow { id: r.get(0)?, version: r.get(1)?, status: r.get(2)?, started_at: r.get(3)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// (item, run count, newest `updated_at`, newest id): changes whenever a run of the item is
/// added, removed, or updated (status changes bump `updated_at`).
type HistStamp = (i64, i64, Option<String>, Option<i64>);

fn history_stamp(c: &rusqlite::Connection, item_id: i64) -> rusqlite::Result<HistStamp> {
    c.query_row("SELECT COUNT(*), MAX(updated_at), MAX(id) FROM executions WHERE item_id = ?1", [item_id], |r| {
        Ok((item_id, r.get(0)?, r.get(1)?, r.get(2)?))
    })
}

fn parse_alerts(v: &serde_json::Value) -> Vec<AlertRow> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(AlertRow {
                        severity: x["severity"].as_str()?.parse().ok()?,
                        pattern: x["pattern"].as_str().unwrap_or_default().to_string(),
                        matched_text: x["matched_text"].as_str().unwrap_or_default().to_string(),
                        context_line: x["context_line"].as_str().map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn set_row(st: &mut State, row: Option<Execution>) {
    st.parsed = match &row {
        Some(r) if r.parsed_output.as_object().is_none_or(|o| !o.is_empty()) && !r.parsed_output.is_null() => {
            serde_json::to_string_pretty(&r.parsed_output).unwrap_or_default()
        }
        _ => String::new(),
    };
    st.alerts = row.as_ref().map(|r| parse_alerts(&r.alerts_triggered)).unwrap_or_default();
    st.row = row;
    st.ver += 1;
}

fn select(st: &mut State, id: Option<i64>) {
    st.selected = id;
    st.row = None;
    st.ver += 1;
    st.hist_stamp = None;
    st.parsed.clear();
    st.alerts.clear();
    st.gen_seen = u64::MAX; // forces a full reload
    st.stream = Stream::Stdout;
}

/// Keeps the cached row and history in step with the selection and `cx.generation`.
fn refresh(st: &mut State, cx: &mut AppCtx, execution_id: i64) {
    if st.arg != Some(execution_id) {
        st.arg = Some(execution_id);
        select(st, Some(execution_id));
    }
    let Some(id) = st.selected else { return };
    if st.gen_seen == cx.generation {
        return;
    }
    let full = st.gen_seen == u64::MAX;
    st.gen_seen = cx.generation;
    // Finished runs do not change; a cheap probe avoids re-reading megabytes of output.
    let stamp: Option<(String, String)> = cx
        .conn
        .query_row("SELECT updated_at, status FROM executions WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .unwrap_or(None);
    let unchanged = !full
        && match (&st.row, &stamp) {
            (Some(r), Some((u, s))) => r.updated_at == *u && r.status.as_str() == s,
            (None, None) => true,
            _ => false,
        };
    if !unchanged {
        let row = cx.report(load_row(&cx.conn, id)).flatten();
        set_row(st, row);
    }
    if let Some(item) = st.row.as_ref().map(|r| r.item_id) {
        let stamp = history_stamp(&cx.conn, item).ok();
        if stamp.is_none() || stamp != st.hist_stamp {
            st.history = cx.report(load_history(&cx.conn, item)).unwrap_or_default();
            st.hist_stamp = stamp;
        }
    }
}

/// Deletes a finished run (outputs and discovered files cascade). Returns false when nothing
/// was deleted: the run is pending or running (Python answers 409), or it does not exist.
fn delete_finished(c: &rusqlite::Connection, id: i64) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM executions WHERE id = ?1 AND status NOT IN ('pending', 'running')", [id])? > 0)
}

fn delete_run(st: &mut State, cx: &mut AppCtx, id: i64) {
    let item = st.row.as_ref().map(|r| r.item_id);
    match cx.report(delete_finished(&cx.conn, id)) {
        Some(false) => cx.toasts.push("Cannot delete a running or pending execution".into()),
        Some(true) => {
            cx.info("Execution deleted");
            if let Some(item_id) = item {
                let _ = cx.bus.send(Event::ItemUpdated { item_id });
            }
            if st.selected == Some(id) {
                let next = st.history.iter().find(|h| h.id != id).map(|h| h.id);
                select(st, next);
            } else {
                st.gen_seen = u64::MAX;
            }
            st.history.retain(|h| h.id != id);
        }
        None => {}
    }
}

// ------------------------------------------------------------------ rendering

const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);

/// Embeddable output panel for one execution (and its item's other runs via the dropdown).
pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, execution_id: i64) {
    refresh(st, cx, execution_id);
    if st.fullscreen {
        let ctx = ui.ctx().clone();
        if widgets::esc_pressed(&ctx) {
            st.fullscreen = false;
        }
        ui.label("Output is shown fullscreen.");
        if st.fullscreen {
            egui::Window::new("output_viewer_fullscreen")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .fixed_rect(ctx.content_rect())
                .show(&ctx, |ui| panel(st, cx, ui));
        }
    } else {
        panel(st, cx, ui);
    }
}

fn panel(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Some(id) = st.selected else {
        ui.label(RichText::new("No executions remaining").italics().weak());
        return;
    };
    let Some(row) = st.row.as_ref() else {
        if st.gen_seen == u64::MAX {
            ui.spinner(); // selection just changed; reloads on the next frame
            ui.ctx().request_repaint();
        } else {
            ui.label("Execution not found.");
        }
        return;
    };
    let status = row.status;
    let running = !status.is_terminal();
    let (command, exit_code) = (row.command.clone(), row.exit_code);
    if running {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }

    // Header: history, status, stop, tabs, stream, fullscreen.
    let mut pick = None;
    let mut del = None;
    let mut stop = false;
    ui.horizontal_wrapped(|ui| {
        history_combo(ui, st, id, &mut pick, &mut del);
        widgets::status_badge(ui, status);
        if let Some(c) = exit_code {
            ui.weak(format!("exit {c}"));
        }
        if running && ui.button("Stop").clicked() {
            stop = true;
        }
        ui.separator();
        let alerts = format!("Alerts ({})", st.alerts.len());
        ui.selectable_value(&mut st.tab, Tab::Output, "Output");
        ui.selectable_value(&mut st.tab, Tab::Parsed, "Parsed");
        ui.selectable_value(&mut st.tab, Tab::Alerts, alerts);
        if st.tab == Tab::Output {
            ui.separator();
            ui.add_enabled_ui(!running, |ui| {
                ui.selectable_value(&mut st.stream, Stream::Stdout, "stdout");
                ui.selectable_value(&mut st.stream, Stream::Stderr, "stderr");
            });
            if running {
                ui.weak("live: stdout + stderr");
            }
        }
        ui.separator();
        let label = if st.fullscreen { "Exit fullscreen" } else { "Fullscreen" };
        if ui.button(label).clicked() {
            st.fullscreen = !st.fullscreen;
        }
    });
    if stop {
        let r = cx.engine.cancel(id);
        cx.report(r);
    }
    if let Some(p) = pick {
        select(st, Some(p));
    }
    if let Some(d) = del {
        delete_run(st, cx, d);
    }

    // Command bar: click to copy.
    let bar = ui.horizontal(|ui| {
        ui.label(RichText::new("$").color(Color32::from_rgb(0x10, 0xB9, 0x81)).monospace().strong());
        ui.add(
            egui::Label::new(RichText::new(&command).monospace().color(Color32::from_rgb(0x38, 0xBD, 0xF8)))
                .wrap()
                .sense(egui::Sense::click()),
        )
        .on_hover_text("Click to copy command")
    });
    if bar.inner.clicked() {
        ui.ctx().copy_text(command);
        cx.info("Command copied");
    }
    ui.separator();

    let font = st.font;
    let mut copied = false;
    let mut new_font = font;
    match st.tab {
        Tab::Output => {
            let src = output_source(status, st.stream);
            let text = match src {
                Src::Live => cx.live.get(&id).map(String::as_str).unwrap_or(""),
                Src::Stdout => st.row.as_ref().and_then(|r| r.stdout.as_deref()).unwrap_or(""),
                _ => st.row.as_ref().and_then(|r| r.stderr.as_deref()).unwrap_or(""),
            };
            let out = viewer(ui, &mut st.out_view, (id, src, st.ver), text, &mut new_font, running, &mut st.viewport_h, "No output");
            copied = out;
        }
        Tab::Parsed => {
            let out = viewer(
                ui,
                &mut st.parsed_view,
                (id, Src::Parsed, st.ver),
                &st.parsed,
                &mut new_font,
                false,
                &mut st.viewport_h,
                "No parsed output",
            );
            copied = out;
        }
        Tab::Alerts => alerts_tab(ui, &st.alerts),
    }
    st.font = new_font;
    if copied {
        cx.info("Output copied");
    }
}

fn history_combo(ui: &mut egui::Ui, st: &State, id: i64, pick: &mut Option<i64>, del: &mut Option<i64>) {
    if st.history.is_empty() {
        return;
    }
    let cur = st.history.iter().find(|h| h.id == id);
    let title = match cur {
        Some(h) => format!("Run #{}{}", h.version, h.started_at.as_deref().map(|t| format!(" - {}", short_time(t))).unwrap_or_default()),
        None => "Run #?".to_string(),
    };
    egui::ComboBox::from_id_salt("output_history").selected_text(title).width(220.0).show_ui(ui, |ui| {
        for h in &st.history {
            ui.horizontal(|ui| {
                if h.status.is_terminal() {
                    if ui.small_button("\u{1F5D1}").on_hover_text("Delete this execution").clicked() {
                        *del = Some(h.id);
                    }
                } else {
                    ui.add_space(22.0);
                }
                widgets::status_badge(ui, h.status);
                let when = h.started_at.as_deref().map(short_time).unwrap_or("Pending");
                if ui.selectable_label(h.id == id, format!("Run #{}  {}", h.version, when)).clicked() {
                    *pick = Some(h.id);
                    ui.close();
                }
            });
        }
    });
}

fn alerts_tab(ui: &mut egui::Ui, alerts: &[AlertRow]) {
    if alerts.is_empty() {
        ui.label(RichText::new("No alerts").italics().weak());
        return;
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for a in alerts {
            ui.horizontal_wrapped(|ui| {
                widgets::severity_badge(ui, a.severity);
                ui.label(RichText::new(&a.pattern).monospace());
                if !a.matched_text.is_empty() {
                    ui.label(RichText::new(&a.matched_text).monospace().strong());
                }
            });
            if let Some(c) = &a.context_line {
                ui.label(RichText::new(c).monospace().weak());
            }
            ui.separator();
        }
    });
}

impl View {
    /// Re-points the caches at `text`; resets them when the source changed.
    fn sync(&mut self, key: ViewKey, text: &str) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.idx = LineIndex::default();
            self.matches = MatchCache::default();
            self.filtered = FilterCache::default();
            self.cur = 0;
        }
        self.idx.update(text);
        let filtering = self.mode == Mode::Filter && !self.filters.is_empty();
        if self.mode == Mode::Highlight && !self.search.is_empty() {
            self.matches.update(text, &self.idx, &self.search);
            self.cur = self.cur.min(self.matches.list.len().saturating_sub(1));
        }
        if filtering {
            self.filtered.update(text, &self.idx, &self.filters, self.logic);
        }
    }

    fn visible_text(&self, text: &str) -> String {
        if self.mode == Mode::Filter && !self.filters.is_empty() {
            let mut out = String::new();
            for (n, &i) in self.filtered.lines.iter().enumerate() {
                if n > 0 {
                    out.push('\n');
                }
                out.push_str(self.idx.line(text, i));
            }
            out
        } else {
            text.to_string()
        }
    }

    fn go_to_current_match(&mut self) {
        self.jump = self.matches.list.get(self.cur).map(|m| m.line);
    }
}

/// Toolbar plus virtualized text. Returns true when the visible text was copied.
#[allow(clippy::too_many_arguments)]
fn viewer(
    ui: &mut egui::Ui,
    v: &mut View,
    key: ViewKey,
    text: &str,
    font_size: &mut f32,
    running: bool,
    viewport_h: &mut f32,
    empty: &str,
) -> bool {
    // Handle toolbar input before syncing so this frame's caches match the new settings.
    let mut copied = false;
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut v.mode, Mode::Highlight, "Highlight").on_hover_text("Highlight mode");
        ui.selectable_value(&mut v.mode, Mode::Filter, "Filter").on_hover_text("Filter mode (grep)");
        match v.mode {
            Mode::Highlight => {
                let r = ui.add(egui::TextEdit::singleline(&mut v.search).hint_text("Search output...").desired_width(180.0));
                if r.changed() {
                    v.cur = 0;
                    v.matches = MatchCache::default();
                }
                if !v.search.is_empty() && ui.small_button("x").clicked() {
                    v.search.clear();
                    v.cur = 0;
                }
                let total = v.matches.list.len();
                if !v.search.is_empty() {
                    if total > 0 {
                        ui.label(format!("{} of {}", v.cur + 1, total));
                        let prev = ui.small_button("\u{25B2}").on_hover_text("Previous match").clicked();
                        let next = ui.small_button("\u{25BC}").on_hover_text("Next match").clicked();
                        if prev || next {
                            v.cur = step_match(v.cur, total, next);
                            v.go_to_current_match();
                        }
                    } else {
                        ui.label(RichText::new("No matches").italics().weak());
                    }
                }
                if r.changed() && !v.search.is_empty() {
                    v.jump = Some(usize::MAX); // resolved after sync, once matches exist
                }
            }
            Mode::Filter => {
                let r =
                    ui.add(egui::TextEdit::singleline(&mut v.filter_input).hint_text("Add filter (Enter to add)...").desired_width(200.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let plus = !v.filter_input.is_empty() && ui.small_button("+").on_hover_text("Add filter").clicked();
                if enter || plus {
                    add_filter(&mut v.filters, &v.filter_input);
                    v.filter_input.clear();
                    if enter {
                        r.request_focus();
                    }
                }
                if v.filters.len() > 1 {
                    let (label, c) = match v.logic {
                        Logic::And => ("AND", Color32::from_rgb(0x60, 0xA5, 0xFA)),
                        Logic::Or => ("OR", AMBER),
                    };
                    if ui.button(RichText::new(label).color(c).strong()).on_hover_text("Toggle AND/OR logic").clicked() {
                        v.logic = if v.logic == Logic::And { Logic::Or } else { Logic::And };
                    }
                }
                if !v.filters.is_empty() {
                    ui.weak(format!("{}/{} lines", v.filtered.lines.len(), v.idx.count()));
                }
            }
        }
        ui.separator();
        if ui.small_button("A-").on_hover_text("Decrease font size").clicked() {
            *font_size = clamp_font(*font_size, -2.0);
        }
        ui.weak(format!("{}", *font_size as i32));
        if ui.small_button("A+").on_hover_text("Increase font size").clicked() {
            *font_size = clamp_font(*font_size, 2.0);
        }
        let hint = if v.mode == Mode::Filter && !v.filters.is_empty() { "Copy filtered output" } else { "Copy output" };
        if ui.button("Copy").on_hover_text(hint).clicked() {
            let t = v.visible_text(text);
            if !t.is_empty() {
                ui.ctx().copy_text(t);
                copied = true;
            }
        }
    });

    if v.mode == Mode::Filter && !v.filters.is_empty() {
        ui.horizontal_wrapped(|ui| {
            let mut remove = None;
            for (i, f) in v.filters.iter_mut().enumerate() {
                let (label, color) = if f.inverted {
                    (format!("NOT {}", f.term), Color32::from_rgb(0xFC, 0xA5, 0xA5))
                } else {
                    (f.term.clone(), Color32::from_rgb(0x93, 0xC5, 0xFD))
                };
                let mut t = RichText::new(label).color(color);
                if f.inverted {
                    t = t.strikethrough();
                }
                if ui.small_button(t).on_hover_text(if f.inverted { "Click to include" } else { "Click to exclude (NOT)" }).clicked() {
                    f.inverted = !f.inverted;
                }
                if ui.small_button("x").on_hover_text("Remove filter").clicked() {
                    remove = Some(i);
                }
                ui.add_space(4.0);
            }
            if let Some(i) = remove {
                v.filters.remove(i);
            }
            if ui.small_button("Clear").on_hover_text("Clear all filters").clicked() {
                v.filters.clear();
            }
        });
    }
    ui.separator();

    v.sync(key, text);
    if v.jump == Some(usize::MAX) {
        v.cur = 0;
        v.go_to_current_match();
    }

    let total = v.idx.count();
    if total == 0 {
        v.jump = None;
        ui.label(RichText::new(empty).italics().weak());
        return copied;
    }
    let filtering = v.mode == Mode::Filter && !v.filters.is_empty();
    if filtering && v.filtered.lines.is_empty() {
        v.jump = None;
        ui.label(RichText::new(format!("No lines match filters ({total} lines total)")).italics().weak());
        return copied;
    }
    paint_rows(ui, v, text, *font_size, running, viewport_h);
    copied
}

fn paint_rows(ui: &mut egui::Ui, v: &mut View, text: &str, size: f32, running: bool, viewport_h: &mut f32) {
    let font = FontId::monospace(size);
    let row_h = ui.fonts_mut(|f| f.row_height(&font));
    let filtering = v.mode == Mode::Filter && !v.filters.is_empty();
    let n_rows = if filtering { v.filtered.lines.len() } else { v.idx.count() };
    let gutter_w = v.idx.count().to_string().len();
    let spacing = ui.spacing().item_spacing.y;

    let mut area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt("output_rows").stick_to_bottom(running && v.jump.is_none());
    if let Some(line) = v.jump.take() {
        let row = if filtering { v.filtered.lines.iter().position(|&l| l >= line).unwrap_or(0) } else { line };
        area = area.vertical_scroll_offset((row as f32 * (row_h + spacing) - *viewport_h / 2.0).max(0.0));
    }
    let include: Vec<String> =
        if filtering { v.filters.iter().filter(|f| !f.inverted).map(|f| fold(&f.term).into_owned()).collect() } else { Vec::new() };
    let cur = v.matches.list.get(v.cur).copied();
    let search_on = v.mode == Mode::Highlight && !v.search.is_empty();

    let out = area.show_rows(ui, row_h, n_rows, |ui, range| {
        for r in range {
            let i = if filtering { v.filtered.lines[r] } else { r };
            let line = v.idx.line(text, i);
            let mut marks: Vec<(usize, usize, bool)> = Vec::new();
            if search_on {
                let first = v.matches.list.partition_point(|m| m.line < i);
                for m in v.matches.list[first..].iter().take_while(|m| m.line == i) {
                    marks.push((m.start, m.end, Some(*m) == cur));
                }
            } else if filtering {
                for n in &include {
                    marks.extend(find_ranges(line, n).into_iter().map(|(s, e)| (s, e, false)));
                }
                marks.sort_unstable();
            }
            let gutter = filtering.then(|| format!("{:>w$} \u{2502} ", i + 1, w = gutter_w));
            let job = row_job(ui, &font, gutter, line, &marks);
            ui.add(egui::Label::new(job).extend());
        }
    });
    *viewport_h = out.inner_rect.height();
}

/// One row as a layout job: optional line-number gutter, text with highlighted ranges.
fn row_job(ui: &egui::Ui, font: &FontId, gutter: Option<String>, line: &str, marks: &[(usize, usize, bool)]) -> LayoutJob {
    let base = TextFormat::simple(font.clone(), ui.visuals().text_color());
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    if let Some(g) = gutter {
        job.append(&g, 0.0, TextFormat::simple(font.clone(), ui.visuals().weak_text_color()));
    }
    let (shown, cut) = if line.len() > MAX_LINE_BYTES {
        let mut e = MAX_LINE_BYTES;
        while !line.is_char_boundary(e) {
            e -= 1;
        }
        (&line[..e], line.len() - e)
    } else {
        (line, 0)
    };
    let mut pos = 0;
    for &(s, e, current) in marks {
        if s < pos || e > shown.len() {
            continue;
        }
        job.append(&shown[pos..s], 0.0, base.clone());
        let mut f = base.clone();
        if current {
            f.background = AMBER;
            f.color = Color32::BLACK;
        } else {
            f.background = Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 100);
            f.color = Color32::WHITE;
        }
        job.append(&shown[s..e], 0.0, f);
        pos = e;
    }
    job.append(&shown[pos..], 0.0, base.clone());
    if cut > 0 {
        let mut f = base;
        f.color = ui.visuals().weak_text_color();
        job.append(&format!(" ... [{cut} more bytes not shown; Copy has everything]"), 0.0, f);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(t: &str) -> LineIndex {
        let mut i = LineIndex::default();
        i.update(t);
        i
    }

    fn f(t: &str, inverted: bool) -> Filter {
        Filter { term: t.into(), inverted }
    }

    #[test]
    fn line_index_counts_and_slices() {
        let t = "a\nbb\r\n\nlast";
        let i = idx(t);
        assert_eq!(i.count(), 4);
        assert_eq!([i.line(t, 0), i.line(t, 1), i.line(t, 2), i.line(t, 3)], ["a", "bb", "", "last"]);
        // A trailing newline does not add a line.
        assert_eq!(idx("x\ny\n").count(), 2);
        assert_eq!(idx("").count(), 0);
    }

    #[test]
    fn line_index_grows_incrementally_and_resets() {
        let mut t = String::from("one\ntw");
        let mut i = idx(&t);
        assert_eq!(i.count(), 2);
        t.push_str("o\nthree\n");
        i.update(&t);
        assert_eq!(i.count(), 3);
        assert_eq!(i.line(&t, 1), "two");
        i.update("new\n");
        assert_eq!(i.count(), 1);
    }

    #[test]
    fn highlight_and_filter_logic() {
        // Case-insensitive, non-overlapping highlight ranges.
        assert_eq!(find_ranges("Foo foo FOO", "foo"), [(0, 3), (4, 7), (8, 11)]);
        assert_eq!(find_ranges("aaaa", "aa"), [(0, 2), (2, 4)]);
        assert!(find_ranges("abc", "").is_empty());
        // Non-ASCII: offsets stay valid for slicing the original.
        let l = "Stra\u{DF}e \u{C9}COLE x";
        for (s, e) in find_ranges(l, "\u{E9}cole") {
            assert_eq!(&l[s..e], "\u{C9}COLE");
        }

        // n-of-m navigation wraps both ways.
        assert_eq!(step_match(2, 3, true), 0);
        assert_eq!(step_match(0, 3, false), 2);
        assert_eq!(step_match(0, 0, true), 0);

        // Match cache over text: counts every occurrence, grows incrementally.
        let mut text = String::from("Foo bar foo\nnothing\nFOO\n");
        let i = idx(&text);
        let mut m = MatchCache::default();
        m.update(&text, &i, "foo");
        assert_eq!(m.list.len(), 3);
        assert_eq!(m.list[2], Match { line: 2, start: 0, end: 3 });
        text.push_str("more foo\n");
        let i = idx(&text);
        m.update(&text, &i, "foo");
        assert_eq!(m.list.len(), 4);
        assert_eq!(m.list[3].line, 3);

        // Filters: include AND/OR, exclude wins, case-insensitive.
        let inc = [f("open", false), f("ssh", false)];
        assert!(line_passes("22/tcp OPEN ssh", &inc, Logic::And));
        assert!(!line_passes("80/tcp open http", &inc, Logic::And));
        assert!(line_passes("80/tcp open http", &inc, Logic::Or));
        assert!(!line_passes("nothing", &inc, Logic::Or));
        let ex = [f("open", false), f("http", true)];
        assert!(!line_passes("80/tcp open http", &ex, Logic::And));
        assert!(line_passes("22/tcp open ssh", &ex, Logic::And));
        // Exclude-only keeps everything else.
        assert!(line_passes("anything", &[f("http", true)], Logic::And));

        // add_filter trims and dedupes ignoring case.
        let mut fs = Vec::new();
        assert!(add_filter(&mut fs, "  Open "));
        assert!(!add_filter(&mut fs, "open"));
        assert!(!add_filter(&mut fs, "   "));
        assert_eq!(fs.len(), 1);

        // Filter cache keeps original 0-based line numbers and extends on growth.
        let mut text = String::from("a open\nb\nc open\n");
        let i = idx(&text);
        let mut fc = FilterCache::default();
        fc.update(&text, &i, &[f("open", false)], Logic::And);
        assert_eq!(fc.lines, [0, 2]);
        text.push_str("d open\n");
        let i = idx(&text);
        fc.update(&text, &i, &[f("open", false)], Logic::And);
        assert_eq!(fc.lines, [0, 2, 3]);
        fc.update(&text, &i, &[f("open", false), f("d", false)], Logic::And);
        assert_eq!(fc.lines, [3]);

        // Font size stays within 8..=24.
        assert_eq!(clamp_font(8.0, -2.0), 8.0);
        assert_eq!(clamp_font(24.0, 2.0), 24.0);
        assert_eq!(clamp_font(12.0, 2.0), 14.0);
    }

    #[test]
    fn d1_modal_follows_live_output() {
        // Active run: live buffer, whatever stream is selected.
        assert_eq!(output_source(ExecStatus::Running, Stream::Stdout), Src::Live);
        assert_eq!(output_source(ExecStatus::Pending, Stream::Stderr), Src::Live);
        // Finished run: the stored stream (stderr only distinguishable now).
        assert_eq!(output_source(ExecStatus::Completed, Stream::Stdout), Src::Stdout);
        assert_eq!(output_source(ExecStatus::Failed, Stream::Stderr), Src::Stderr);
        assert_eq!(output_source(ExecStatus::Cancelled, Stream::Stdout), Src::Stdout);
    }

    #[test]
    fn five_megabytes_index_and_search_stay_cheap() {
        let text: String = (0..120_000).map(|i| format!("line {i:06} 10.0.0.{} open ssh banner banner\n", i % 255)).collect();
        assert!(text.len() > 5_000_000);
        let t = std::time::Instant::now();
        let i = idx(&text);
        let mut m = MatchCache::default();
        m.update(&text, &i, "OPEN");
        assert_eq!(i.count(), 120_000);
        assert_eq!(m.list.len(), 120_000);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn line_index_survives_different_text_for_same_key() {
        // The old scan offset (3) lands inside a two-byte char of the new text.
        let mut i = idx("ab\n");
        i.update("\u{e9}\u{e9}\u{e9}\nx\n");
        assert_eq!(i.count(), 2);
        let mut i = idx("abc");
        i.update("\u{e9}\u{e9}\u{e9}\u{e9}");
        assert_eq!(i.count(), 1);
    }

    #[test]
    fn delete_finished_refuses_active_and_cascades() {
        let c = rustabars::db::open_memory().unwrap();
        c.execute("INSERT INTO checklist_groups (name) VALUES ('g')", []).unwrap();
        c.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'i', 'x')", []).unwrap();
        for (id, st) in [(1, "running"), (2, "pending"), (3, "completed")] {
            c.execute("INSERT INTO executions (id, item_id, status, command) VALUES (?1, 1, ?2, 'x')", rusqlite::params![id, st]).unwrap();
        }
        c.execute("INSERT INTO execution_outputs (execution_id, \"key\", value) VALUES (3, 'k', 'v')", []).unwrap();
        assert!(!delete_finished(&c, 1).unwrap());
        assert!(!delete_finished(&c, 2).unwrap());
        assert!(!delete_finished(&c, 99).unwrap());
        let left: i64 = c.query_row("SELECT COUNT(*) FROM executions", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 3);
        let before = history_stamp(&c, 1).unwrap();
        assert!(delete_finished(&c, 3).unwrap());
        let (execs, outs): (i64, i64) = c
            .query_row("SELECT (SELECT COUNT(*) FROM executions), (SELECT COUNT(*) FROM execution_outputs)", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((execs, outs), (2, 0));
        assert_ne!(history_stamp(&c, 1).unwrap(), before);
    }

    #[test]
    fn short_time_trims_fraction() {
        assert_eq!(short_time("2026-12-08 12:34:56.789"), "2026-12-08 12:34");
        assert_eq!(short_time("bad"), "bad");
    }

    #[test]
    fn alerts_parse_from_stored_json() {
        let v = serde_json::json!([
            {"severity": "high", "pattern": "p", "matched_text": "m", "context_line": "ctx"},
            {"severity": "bogus", "pattern": "x"},
            {"severity": "info", "pattern": "q", "matched_text": "", "context_line": null},
        ]);
        let a = parse_alerts(&v);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].severity, Severity::High);
        assert_eq!(a[0].context_line.as_deref(), Some("ctx"));
        assert!(a[1].context_line.is_none());
    }
}
