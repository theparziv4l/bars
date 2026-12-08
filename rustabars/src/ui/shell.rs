//! The app shell around the screens: sidebar, header (title, running count, notification bell),
//! toasts, and the intake of bus events (live output, generation, alerts). The pure parts are
//! plain functions with unit tests at the bottom.

use super::{AppCtx, INFO_PREFIX, Nav};
use eframe::egui;
use rustabars::events::Event;
use rustabars::model::Severity;
use std::time::{Duration, Instant};

/// Toasts disappear by themselves after this long (like the React toast); "Dismiss" is faster.
pub const TOAST_TTL: Duration = Duration::from_secs(4);
/// Most live output kept per run. Older text is dropped; the full output is read from the
/// database once the run ends.
pub const LIVE_CAP: usize = 2 * 1024 * 1024;
/// How far past the cap the buffer may grow before it is trimmed (so trimming is not per line).
const LIVE_SLACK: usize = 256 * 1024;
pub const LIVE_MARKER: &str = "\u{2026} output truncated, full output after completion\n";
/// Alert entries kept in the bell menu.
const MAX_NOTIFICATIONS: usize = 200;
const SOURCE_URL: &str = "https://github.com/saidtunc/bars";

/// What the forwarder hands to the UI thread.
pub enum Incoming {
    Event(Event),
    /// Events were dropped (the receiver lagged): refresh everything.
    Resync,
}

/// One alert hit, shown in the bell menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub execution_id: i64,
    pub severity: Severity,
    pub pattern: String,
    pub matched_text: String,
}

#[derive(Default)]
pub struct Shell {
    pub notifications: Vec<Notification>,
    /// When each toast of `cx.toasts` was first seen (parallel to it).
    toast_seen: Vec<Instant>,
}

impl Shell {
    /// Applies one message from the bus to the UI state.
    pub fn apply(&mut self, cx: &mut AppCtx, msg: Incoming) {
        match msg {
            Incoming::Resync => resync(cx),
            Incoming::Event(ev) => match ev {
                // Output lines only feed the live buffer; bumping the generation for them
                // would make every screen re-query the DB once per output line.
                Event::Output { execution_id, line, .. } => push_live(cx.live.entry(execution_id).or_default(), &line),
                Event::ExecutionStatus { execution_id, status, .. } => {
                    // A finished run is read from the DB from now on; free its live buffer.
                    if status.is_terminal() {
                        cx.live.remove(&execution_id);
                    }
                    cx.generation += 1;
                }
                Event::Alert { execution_id, alert } => {
                    if self.notifications.len() >= MAX_NOTIFICATIONS {
                        self.notifications.remove(0);
                    }
                    self.notifications.push(Notification {
                        execution_id,
                        severity: alert.severity,
                        pattern: alert.pattern,
                        matched_text: alert.matched_text,
                    });
                    cx.generation += 1;
                }
                _ => cx.generation += 1,
            },
        }
    }

    /// Opens the run an entry points to; its entries are cleared.
    pub fn open_notification(&mut self, cx: &mut AppCtx, execution_id: i64) {
        self.notifications.retain(|n| n.execution_id != execution_id);
        cx.nav = Nav::Execution(execution_id);
    }

    /// Drops toasts older than [`TOAST_TTL`]; call once a frame before drawing them.
    pub fn expire_toasts(&mut self, cx: &mut AppCtx, now: Instant) {
        expire_toasts(&mut cx.toasts, &mut self.toast_seen, now, TOAST_TTL);
    }

    pub fn sidebar(&mut self, cx: &mut AppCtx, ui: &mut egui::Ui) {
        egui::Panel::left("nav").resizable(false).show(ui, |ui| {
            ui.heading("Rustabars");
            ui.separator();
            let section = section_of(&cx.nav);
            for (label, nav) in [("Dashboard", Nav::Dashboard), ("Library", Nav::Library), ("Search", Nav::Search), ("Reports", Nav::Reports)] {
                if ui.selectable_label(section == nav, label).clicked() {
                    cx.nav = nav;
                }
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                // AGPL-3.0 section 13: whoever uses the program is offered its source.
                ui.hyperlink_to("Rustabars \u{2014} AGPL-3.0 \u{b7} Source", SOURCE_URL);
            });
        });
    }

    pub fn header(&mut self, cx: &mut AppCtx, ui: &mut egui::Ui) {
        egui::Panel::top("header").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(title_of(&cx.nav));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut open = None;
                    let label = if self.notifications.is_empty() { "Alerts".to_string() } else { format!("Alerts ({})", self.notifications.len()) };
                    ui.menu_button(label, |ui| {
                        if self.notifications.is_empty() {
                            ui.label("No new alerts");
                        }
                        for n in self.notifications.iter().rev() {
                            let text = format!("[{}] {}: {}  (run #{})", n.severity.as_str(), n.pattern, n.matched_text, n.execution_id);
                            if ui.button(text).clicked() {
                                open = Some(n.execution_id);
                                ui.close();
                            }
                        }
                        if !self.notifications.is_empty() && ui.button("Clear all").clicked() {
                            self.notifications.clear();
                            ui.close();
                        }
                    });
                    if let Some(id) = open {
                        self.open_notification(cx, id);
                    }
                    let running = cx.engine.running_ids().len();
                    if running > 0 {
                        ui.label(format!("{running} running"));
                    }
                });
            });
        });
    }

    pub fn toasts(&mut self, cx: &mut AppCtx, ui: &mut egui::Ui) {
        if cx.toasts.is_empty() {
            return;
        }
        // Wake up to remove them when the time is up.
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        egui::Panel::bottom("toasts").show(ui, |ui| {
            for t in &cx.toasts {
                let color = if t.starts_with(INFO_PREFIX) { egui::Color32::LIGHT_GREEN } else { egui::Color32::LIGHT_RED };
                ui.colored_label(color, t);
            }
            if ui.button("Dismiss").clicked() {
                cx.toasts.clear();
                self.toast_seen.clear();
            }
        });
    }
}

/// Bumps the generation so every screen reloads, and forgets the live output of runs that are
/// over (their terminal event may have been among the lost ones).
pub fn resync(cx: &mut AppCtx) {
    cx.generation += 1;
    let ids: Vec<i64> = cx.live.keys().copied().collect();
    for id in ids {
        let active: Result<bool, _> = cx.conn.query_row(
            "SELECT status IN ('pending', 'running') FROM executions WHERE id = ?1",
            [id],
            |r| r.get(0),
        );
        // A row that is gone has no output to show either.
        if matches!(active, Ok(false) | Err(rusqlite::Error::QueryReturnedNoRows)) {
            cx.live.remove(&id);
        }
    }
}

/// Appends a line to a run's live buffer, keeping about [`LIVE_CAP`] bytes: older whole lines
/// are dropped and the text starts with [`LIVE_MARKER`] from then on.
pub fn push_live(buf: &mut String, line: &str) {
    buf.push_str(line);
    if !line.ends_with('\n') {
        buf.push('\n');
    }
    if buf.len() <= LIVE_CAP + LIVE_SLACK {
        return;
    }
    let body = if buf.starts_with(LIVE_MARKER) { LIVE_MARKER.len() } else { 0 };
    let mut cut = buf.len() - LIVE_CAP;
    while !buf.is_char_boundary(cut) {
        cut += 1;
    }
    // Start the kept text at a line start.
    if let Some(nl) = buf[cut..].find('\n') {
        cut += nl + 1;
    }
    buf.replace_range(body..cut, "");
    if body == 0 {
        buf.insert_str(0, LIVE_MARKER);
    }
}

/// The sidebar entry a screen belongs to.
pub fn section_of(nav: &Nav) -> Nav {
    match nav {
        Nav::Dashboard | Nav::Project(_) | Nav::Findings(_) | Nav::Host(_) | Nav::FlowRun(_) => Nav::Dashboard,
        Nav::Library | Nav::FlowEdit(_) | Nav::Group(_) => Nav::Library,
        Nav::Search | Nav::Execution(_) => Nav::Search,
        Nav::Reports => Nav::Reports,
    }
}

/// Header title (as the React layout: everything below a project is "Project").
pub fn title_of(nav: &Nav) -> &'static str {
    match nav {
        Nav::Dashboard => "Dashboard",
        Nav::Library | Nav::FlowEdit(_) | Nav::Group(_) => "Library",
        Nav::Reports => "Reports",
        Nav::Search => "Search",
        Nav::Execution(_) => "Execution",
        Nav::Project(_) | Nav::Findings(_) | Nav::Host(_) | Nav::FlowRun(_) => "Project",
    }
}

/// Removes toasts first seen `ttl` or more ago. `seen` stays parallel to `toasts`: toasts that
/// appeared since the last call are stamped with `now`.
pub fn expire_toasts(toasts: &mut Vec<String>, seen: &mut Vec<Instant>, now: Instant, ttl: Duration) {
    // Toasts only ever leave from the front here or are cleared by the shell; screens push.
    seen.truncate(toasts.len());
    seen.resize(toasts.len(), now);
    let mut keep = seen.iter().map(|at| now.duration_since(*at) < ttl);
    toasts.retain(|_| keep.next().unwrap_or(true));
    seen.retain(|at| now.duration_since(*at) < ttl);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_buffer_keeps_the_tail_with_a_marker() {
        let mut buf = String::new();
        let line = format!("{}\n", "x".repeat(99));
        let lines = (LIVE_CAP + LIVE_SLACK) / 100 + 50;
        for _ in 0..lines {
            push_live(&mut buf, &line);
        }
        assert!(buf.starts_with(LIVE_MARKER));
        assert!(buf.len() <= LIVE_CAP + LIVE_SLACK + LIVE_MARKER.len(), "{}", buf.len());
        assert!(buf.ends_with(&line));
        // Whole lines only after the marker.
        assert!(buf[LIVE_MARKER.len()..].starts_with(&line));
        // Trimming again keeps a single marker.
        for _ in 0..lines {
            push_live(&mut buf, &line);
        }
        assert_eq!(buf.matches(LIVE_MARKER).count(), 1);
    }

    #[test]
    fn live_buffer_adds_a_newline_only_when_missing() {
        let mut buf = String::new();
        push_live(&mut buf, "a\n");
        push_live(&mut buf, "b");
        assert_eq!(buf, "a\nb\n");
    }

    #[test]
    fn live_buffer_cuts_on_char_boundaries() {
        let mut buf = String::new();
        let line = format!("{}\n", "\u{e9}".repeat(1000));
        for _ in 0..(LIVE_CAP / 1000 + 400) {
            push_live(&mut buf, &line);
        }
        assert!(buf.starts_with(LIVE_MARKER));
    }

    #[test]
    fn toasts_expire_after_the_ttl() {
        let t0 = Instant::now();
        let ttl = Duration::from_secs(4);
        let mut toasts = vec!["a".to_string()];
        let mut seen = Vec::new();
        expire_toasts(&mut toasts, &mut seen, t0, ttl);
        assert_eq!(toasts, ["a"]);
        toasts.push("b".into());
        expire_toasts(&mut toasts, &mut seen, t0 + Duration::from_secs(3), ttl);
        assert_eq!(toasts, ["a", "b"]);
        expire_toasts(&mut toasts, &mut seen, t0 + Duration::from_secs(5), ttl);
        assert_eq!(toasts, ["b"], "a is 5 s old, b 2 s");
        expire_toasts(&mut toasts, &mut seen, t0 + Duration::from_secs(8), ttl);
        assert!(toasts.is_empty() && seen.is_empty());
    }

    /// A context over a real database file in a fresh temp dir; `rt` must outlive it.
    fn test_cx(rt: &tokio::runtime::Runtime) -> AppCtx {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("rustabars-shell-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = rustabars::db::Paths { data: dir.join("data"), projects: dir.join("projects") };
        paths.ensure().unwrap();
        let bus = rustabars::events::bus();
        AppCtx {
            conn: rustabars::db::open(&paths.db_file()).unwrap(),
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

    fn status(execution_id: i64, status: rustabars::model::ExecStatus) -> Incoming {
        Incoming::Event(Event::ExecutionStatus { execution_id, item_id: 1, project_id: None, status })
    }

    #[test]
    fn events_feed_live_output_and_generation() {
        use rustabars::model::ExecStatus;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let mut shell = Shell::default();
        shell.apply(&mut cx, Incoming::Event(Event::Output { execution_id: 7, stderr: false, line: "hello\n".into() }));
        assert_eq!(cx.live[&7], "hello\n", "no second newline per line");
        assert_eq!(cx.generation, 0, "output does not bump the generation");
        shell.apply(&mut cx, status(7, ExecStatus::Running));
        assert_eq!((cx.generation, cx.live.contains_key(&7)), (1, true));
        shell.apply(&mut cx, status(7, ExecStatus::Completed));
        assert_eq!((cx.generation, cx.live.contains_key(&7)), (2, false));
    }

    /// C4: after lost events the screens reload and the live buffers of ended runs are dropped.
    #[test]
    fn resync_bumps_generation_and_prunes_finished_runs() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        cx.conn.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        cx.conn.execute("INSERT INTO checklist_groups (project_id, name) VALUES (1, 'G')", []).unwrap();
        cx.conn.execute("INSERT INTO checklist_items (group_id, name, command_template) VALUES (1, 'I', 'true')", []).unwrap();
        cx.conn.execute("INSERT INTO executions (item_id, status, command) VALUES (1, 'completed', 'x'), (1, 'running', 'y')", []).unwrap();
        for id in [1, 2, 99] {
            cx.live.insert(id, "out\n".into());
        }
        Shell::default().apply(&mut cx, Incoming::Resync);
        assert_eq!(cx.generation, 1);
        let mut left: Vec<i64> = cx.live.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, [2], "the finished run and the vanished row lose their buffer");
    }

    #[test]
    fn alerts_become_notifications_that_clear_on_open() {
        use rustabars::model::Alert;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let mut shell = Shell::default();
        let alert = |p: &str| Alert { severity: Severity::High, pattern: p.into(), matched_text: "m".into(), context_line: None };
        for (id, p) in [(5, "a"), (6, "b"), (5, "c")] {
            shell.apply(&mut cx, Incoming::Event(Event::Alert { execution_id: id, alert: alert(p) }));
        }
        assert_eq!(shell.notifications.len(), 3);
        assert_eq!(shell.notifications[0], Notification { execution_id: 5, severity: Severity::High, pattern: "a".into(), matched_text: "m".into() });
        shell.open_notification(&mut cx, 5);
        assert_eq!(cx.nav, Nav::Execution(5));
        assert_eq!(shell.notifications.iter().map(|n| n.execution_id).collect::<Vec<_>>(), [6]);
    }

    #[test]
    fn sections_and_titles() {
        for nav in [Nav::Project(1), Nav::Findings(1), Nav::Host(1), Nav::FlowRun("r".into())] {
            assert_eq!(section_of(&nav), Nav::Dashboard);
            assert_eq!(title_of(&nav), "Project");
        }
        for nav in [Nav::FlowEdit(1), Nav::Group(1)] {
            assert_eq!(section_of(&nav), Nav::Library);
            assert_eq!(title_of(&nav), "Library");
        }
        assert_eq!(section_of(&Nav::Execution(3)), Nav::Search);
        assert_eq!(section_of(&Nav::Reports), Nav::Reports);
        assert_eq!(title_of(&Nav::Dashboard), "Dashboard");
    }
}
