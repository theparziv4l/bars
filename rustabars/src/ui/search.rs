//! Search screen. Owned by Task 35.
//!
//! The search runs on a blocking worker with its own connection; the UI polls a channel.
//! Matches are highlighted by re-running the query over `LogMatch.text` in the UI.

use super::{AppCtx, Nav};
use eframe::egui::{self, Color32, text::LayoutJob};
use regex::{Regex, RegexBuilder};
use rustabars::model::{DiscoveredFile, Host};
use rustabars::projects;
use rustabars::search::{self, LogHit, Scope, SearchResults};
use std::collections::HashSet;
use std::sync::mpsc;

/// Python's default `limit` (the React page never sends one).
const LIMIT: i64 = 500;
/// Matches shown per log card before the "+N more" expander.
const SHOWN_MATCHES: usize = 3;
const SCOPES: [(Scope, &str); 3] = [(Scope::Logs, "Logs"), (Scope::Files, "Files"), (Scope::Hosts, "Hosts")];

type Reply = Result<SearchResults, String>;

struct Results {
    data: SearchResults,
    hl: Option<Regex>,
}

pub struct State {
    query: String,
    regex: bool,
    project_id: Option<i64>,
    /// Same order as `SCOPES`.
    scopes: [bool; 3],
    projects: Vec<(i64, String)>,
    loaded_generation: Option<u64>,
    rx: Option<mpsc::Receiver<Reply>>,
    /// Query and mode of the search in flight, used to build the highlighter.
    submitted: (String, bool),
    results: Option<Results>,
    /// Execution ids whose "+N more" is expanded.
    expanded: HashSet<i64>,
}

impl Default for State {
    fn default() -> Self {
        State {
            query: String::new(),
            regex: false,
            project_id: None,
            scopes: [true; 3],
            projects: Vec::new(),
            loaded_generation: None,
            rx: None,
            submitted: (String::new(), false),
            results: None,
            expanded: HashSet::new(),
        }
    }
}

// ------------------------------------------------------------------ pure helpers

/// Search needs a project and a non-blank query (the query itself is sent untrimmed).
fn can_submit(project_id: Option<i64>, query: &str) -> bool {
    project_id.is_some() && !query.trim().is_empty()
}

fn selected_scopes(flags: &[bool; 3]) -> Vec<Scope> {
    SCOPES.iter().zip(flags).filter(|(_, on)| **on).map(|((s, _), _)| *s).collect()
}

/// The highlight matcher: case-insensitive substring in plain mode, the regex otherwise.
/// None when the pattern does not compile.
fn highlighter(query: &str, is_regex: bool) -> Option<Regex> {
    let pat = if is_regex { query.to_string() } else { regex::escape(query) };
    RegexBuilder::new(&pat).case_insensitive(true).multi_line(true).build().ok()
}

/// Splits `text` into `(segment, is_match)` pieces; empty matches are ignored.
fn segments<'a>(text: &'a str, hl: Option<&Regex>) -> Vec<(&'a str, bool)> {
    let mut out = Vec::new();
    let mut at = 0;
    if let Some(re) = hl {
        for m in re.find_iter(text).filter(|m| !m.is_empty()) {
            if m.start() > at {
                out.push((&text[at..m.start()], false));
            }
            out.push((m.as_str(), true));
            at = m.end();
        }
    }
    if at < text.len() {
        out.push((&text[at..], false));
    }
    out
}

/// How many matches to draw and how many are hidden behind "+N more".
fn visible_matches(total: usize, expanded: bool) -> (usize, usize) {
    if expanded || total <= SHOWN_MATCHES { (total, 0) } else { (SHOWN_MATCHES, total - SHOWN_MATCHES) }
}

/// hostname, else fqdn, else ip, else "Host #id" (Python `Host.display_name`).
fn host_label(h: &Host) -> String {
    let pick = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
    pick(&h.hostname)
        .or_else(|| pick(&h.fqdn))
        .or_else(|| pick(&h.ip_address))
        .unwrap_or_else(|| format!("Host #{}", h.id))
}

/// The IP shown next to the name, only when a hostname is also shown.
fn host_ip_suffix(h: &Host) -> Option<&str> {
    match (h.hostname.as_deref(), h.ip_address.as_deref()) {
        (Some(n), Some(ip)) if !n.is_empty() && !ip.is_empty() => Some(ip),
        _ => None,
    }
}

fn file_path_label(f: &DiscoveredFile) -> String {
    format!("/{}{}", f.share_name, f.path)
}

/// Where clicking a host goes. Logs and files only link to their host.
fn host_target(host_id: i64) -> Nav {
    Nav::Host(host_id)
}

// ------------------------------------------------------------------ screen

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    reload_projects(st, cx);
    poll(st, cx, ui.ctx());

    ui.heading("Global Search");
    ui.label("Search across all project data with regex support");
    ui.add_space(8.0);

    form(st, cx, ui);
    ui.add_space(8.0);

    if st.results.is_some() {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| results(st, cx, ui));
    }
}

fn reload_projects(st: &mut State, cx: &mut AppCtx) {
    if st.loaded_generation == Some(cx.generation) {
        return;
    }
    st.loaded_generation = Some(cx.generation);
    let list = projects::list(&cx.conn);
    if let Some(list) = cx.report(list) {
        st.projects = list.into_iter().map(|s| (s.project.id, s.project.name)).collect();
        if st.project_id.is_some_and(|id| st.projects.iter().all(|(p, _)| *p != id)) {
            st.project_id = None;
            st.results = None;
        }
    }
}

fn poll(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(rx) = &st.rx else { return };
    match rx.try_recv() {
        Ok(reply) => {
            st.rx = None;
            match reply {
                Ok(data) => {
                    st.expanded.clear();
                    st.results = Some(Results { data, hl: highlighter(&st.submitted.0, st.submitted.1) });
                }
                Err(e) => cx.toasts.push(e),
            }
        }
        Err(mpsc::TryRecvError::Empty) => ctx.request_repaint(),
        Err(mpsc::TryRecvError::Disconnected) => {
            st.rx = None;
            cx.toasts.push("Search failed".into());
        }
    }
}

fn form(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let loading = st.rx.is_some();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Project");
            let current = st
                .project_id
                .and_then(|id| st.projects.iter().find(|(p, _)| *p == id))
                .map_or("Select a project", |(_, n)| n.as_str());
            egui::ComboBox::from_id_salt("search_project").selected_text(current).width(240.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut st.project_id, None, "Select a project");
                for (id, name) in &st.projects {
                    ui.selectable_value(&mut st.project_id, Some(*id), name);
                }
            });
            ui.add_space(16.0);
            ui.label("Search in");
            for ((_, label), on) in SCOPES.iter().zip(st.scopes.iter_mut()) {
                ui.checkbox(on, *label);
            }
        });
        ui.horizontal(|ui| {
            let hint = if st.regex { "Enter regex pattern..." } else { "Enter search query..." };
            let edit = ui.add(
                egui::TextEdit::singleline(&mut st.query).hint_text(hint).desired_width(ui.available_width() - 190.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.toggle_value(&mut st.regex, "Regex").on_hover_text("Toggle regex mode");
            let label = if loading { "Searching..." } else { "Search" };
            let clicked = ui.add_enabled(!loading, egui::Button::new(label)).clicked();
            if (clicked || enter) && !loading {
                submit(st, cx, ui.ctx());
            }
        });
    });
}

fn submit(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(project_id) = st.project_id.filter(|_| can_submit(st.project_id, &st.query)) else {
        cx.toasts.push("Please select a project and enter a search query".into());
        return;
    };
    let (query, regex, scopes) = (st.query.clone(), st.regex, selected_scopes(&st.scopes));
    st.submitted = (query.clone(), regex);
    let (tx, rx) = mpsc::channel();
    st.rx = Some(rx);
    let db_file = cx.paths.db_file();
    let ctx = ctx.clone();
    cx.rt.spawn_blocking(move || {
        let reply = rustabars::db::open(&db_file)
            .and_then(|c| search::search(&c, project_id, &query, &scopes, regex, LIMIT))
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(reply);
        ctx.request_repaint();
    });
}

fn results(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Some(res) = &st.results else { return };
    let total = res.data.total();
    let mut clear = false;
    ui.horizontal(|ui| {
        ui.heading(format!("Results ({total})"));
        if ui.button("Clear").clicked() {
            clear = true;
        }
    });
    if !res.data.logs.is_empty() {
        section(ui, "Execution Logs", res.data.logs.len(), |ui| {
            for hit in &res.data.logs {
                log_card(ui, hit, res.hl.as_ref(), &mut st.expanded, &mut cx.nav);
            }
        });
    }
    if !res.data.files.is_empty() {
        section(ui, "Files", res.data.files.len(), |ui| {
            for f in &res.data.files {
                file_row(ui, f, &mut cx.nav);
            }
        });
    }
    if !res.data.hosts.is_empty() {
        section(ui, "Hosts", res.data.hosts.len(), |ui| {
            for h in &res.data.hosts {
                host_row(ui, h, &mut cx.nav);
            }
        });
    }
    if total == 0 {
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.label("No results found");
            ui.weak("Try a different search term or pattern");
        });
    }
    if clear {
        st.results = None;
        st.expanded.clear();
    }
}

fn section(ui: &mut egui::Ui, title: &str, n: usize, body: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(6.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.strong(format!("{title} ({n})"));
        ui.add_space(4.0);
        body(ui);
    });
}

fn host_link(ui: &mut egui::Ui, host_id: i64, nav: &mut Nav) {
    if ui.link(format!("Host #{host_id}")).clicked() {
        *nav = host_target(host_id);
    }
}

fn log_card(ui: &mut egui::Ui, hit: &LogHit, hl: Option<&Regex>, expanded: &mut HashSet<i64>, nav: &mut Nav) {
    egui::Frame::new().fill(ui.visuals().faint_bg_color).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            if ui.link(format!("Execution #{}", hit.execution_id)).clicked() {
                *nav = Nav::Execution(hit.execution_id);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match hit.host_id {
                Some(id) => host_link(ui, id, nav),
                None => {
                    ui.weak("No host");
                }
            });
        });
        ui.add(egui::Label::new(egui::RichText::new(&hit.command).monospace().small().weak()).truncate());
        let (shown, hidden) = visible_matches(hit.matches.len(), expanded.contains(&hit.execution_id));
        for m in &hit.matches[..shown] {
            egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(4.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(match_job(ui, &m.field, &m.text, hl));
            });
        }
        if hidden > 0 {
            if ui.small_button(format!("+{hidden} more matches")).clicked() {
                expanded.insert(hit.execution_id);
            }
        } else if expanded.contains(&hit.execution_id) && ui.small_button("Show less").clicked() {
            expanded.remove(&hit.execution_id);
        }
    });
    ui.add_space(4.0);
}

fn match_job(ui: &egui::Ui, field: &str, text: &str, hl: Option<&Regex>) -> LayoutJob {
    let font = egui::FontId::monospace(13.0);
    let plain = ui.visuals().text_color();
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width();
    job.append(&format!("{field}: "), 0.0, egui::TextFormat::simple(font.clone(), ui.visuals().weak_text_color()));
    for (seg, hit) in segments(text, hl) {
        let mut fmt = egui::TextFormat::simple(font.clone(), plain);
        if hit {
            fmt.color = Color32::from_rgb(250, 204, 21);
            fmt.background = Color32::from_rgba_unmultiplied(250, 204, 21, 60);
        }
        job.append(seg, 0.0, fmt);
    }
    job
}

fn file_row(ui: &mut egui::Ui, f: &DiscoveredFile, nav: &mut Nav) {
    ui.horizontal(|ui| {
        ui.label(&f.name);
        ui.weak(file_path_label(f));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| host_link(ui, f.host_id, nav));
    });
}

fn host_row(ui: &mut egui::Ui, h: &Host, nav: &mut Nav) {
    ui.horizontal(|ui| {
        if ui.link(host_label(h)).clicked() {
            *nav = host_target(h.id);
        }
        if let Some(ip) = host_ip_suffix(h) {
            ui.weak(ip);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn texts(text: &str, hl: Option<&Regex>) -> Vec<(String, bool)> {
        segments(text, hl).into_iter().map(|(s, m)| (s.to_string(), m)).collect()
    }

    fn host(id: i64, name: Option<&str>, fqdn: Option<&str>, ip: Option<&str>) -> Host {
        Host {
            id,
            project_id: 1,
            ip_address: ip.map(Into::into),
            hostname: name.map(Into::into),
            fqdn: fqdn.map(Into::into),
            os_info: None,
            status: "up".into(),
            notes: None,
            extra_data: json!({}),
            tags: json!([]),
            excluded: false,
            discovered_at: String::new(),
            updated_at: String::new(),
            deleted_at: None,
        }
    }

    #[test]
    fn form_state() {
        assert!(!can_submit(None, "abc"));
        assert!(!can_submit(Some(1), "   "));
        assert!(!can_submit(Some(1), ""));
        assert!(can_submit(Some(1), " x "));
        assert_eq!(selected_scopes(&[true, true, true]), vec![Scope::Logs, Scope::Files, Scope::Hosts]);
        assert_eq!(selected_scopes(&[false, true, false]), vec![Scope::Files]);
        assert!(selected_scopes(&[false; 3]).is_empty());
        assert_eq!(State::default().scopes, [true; 3]);
    }

    #[test]
    fn result_cards_and_highlight() {
        // plain mode: case-insensitive substring, regex metacharacters are literal
        let hl = highlighter("a.b", false);
        assert_eq!(
            texts("xA.Bx aXb", hl.as_ref()),
            vec![("x".into(), false), ("A.B".into(), true), ("x aXb".into(), false)]
        );
        // regex mode
        let hl = highlighter(r"\d+", true);
        assert_eq!(
            texts("port 445 open", hl.as_ref()),
            vec![("port ".into(), false), ("445".into(), true), (" open".into(), false)]
        );
        // invalid regex, no highlighter, empty-match pattern: whole text unmarked
        assert!(highlighter("(", true).is_none());
        assert_eq!(texts("abc", None), vec![("abc".into(), false)]);
        assert_eq!(texts("abc", highlighter("x*", true).as_ref()), vec![("abc".into(), false)]);
        // unicode text keeps valid char boundaries
        assert_eq!(texts("éa", highlighter("A", false).as_ref()), vec![("é".into(), false), ("a".into(), true)]);
        // first 3 matches, then "+N more"
        assert_eq!(visible_matches(2, false), (2, 0));
        assert_eq!(visible_matches(3, false), (3, 0));
        assert_eq!(visible_matches(10, false), (3, 7));
        assert_eq!(visible_matches(10, true), (10, 0));
        // host labels
        assert_eq!(host_label(&host(1, Some("dc01"), None, Some("10.0.0.1"))), "dc01");
        assert_eq!(host_label(&host(2, None, Some("x.corp"), Some("10.0.0.2"))), "x.corp");
        assert_eq!(host_label(&host(3, None, None, Some("10.0.0.3"))), "10.0.0.3");
        assert_eq!(host_label(&host(4, None, None, None)), "Host #4");
        assert_eq!(host_ip_suffix(&host(1, Some("dc01"), None, Some("10.0.0.1"))), Some("10.0.0.1"));
        assert_eq!(host_ip_suffix(&host(3, None, None, Some("10.0.0.3"))), None);
    }

    #[test]
    fn click_through_targets() {
        assert_eq!(host_target(7), Nav::Host(7));
    }
}
