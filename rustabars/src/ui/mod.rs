//! egui screens. Owned by the orchestrator; each screen file is owned by its UI task.
//! Every screen exposes `pub struct State` (Default) and
//! `pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui)`.
//! Screens reload cached data when `cx.generation` changes (bumped on every bus event).

pub mod ad_domains;
pub mod bulk_delete;
pub mod checklists;
pub mod dashboard;
pub mod findings;
pub mod flow_editor;
pub mod flow_run;
pub mod flow_viewer;
pub mod hosts;
pub mod library;
pub mod output;
pub mod project;
pub mod reports;
pub mod search;
pub mod shell;
pub mod variables;
pub mod widgets;

use eframe::egui;
use rusqlite::Connection;
use rustabars::db::Paths;
use rustabars::events::Bus;
use rustabars::exec::run::Engine;
use std::collections::HashMap;
use std::sync::Arc;

/// Toasts starting with this prefix are info, not errors.
pub const INFO_PREFIX: &str = "\u{2714} ";

#[derive(Debug, Clone, PartialEq)]
pub enum Nav {
    Dashboard,
    Project(i64),
    Findings(i64),
    Host(i64),
    FlowRun(String),
    Library,
    FlowEdit(i64),
    Group(i64),
    Search,
    Reports,
    /// Standalone output viewer for one execution.
    Execution(i64),
}

pub struct AppCtx {
    pub conn: Connection,
    pub paths: Paths,
    pub rt: tokio::runtime::Handle,
    pub bus: Bus,
    pub engine: Arc<Engine>,
    pub nav: Nav,
    /// Bumped on every bus event; screens compare it to refresh cached queries.
    pub generation: u64,
    /// One-shot hint for the Project page: which tab to open on the next visit
    /// (e.g. "assets" when coming back from a host). The Project page takes it.
    pub open_tab: Option<&'static str>,
    /// Live output per execution id, appended from Output events (one line each).
    pub live: HashMap<i64, String>,
    /// Messages shown to the user (errors, confirmations).
    pub toasts: Vec<String>,
}

impl AppCtx {
    /// Shows a lib error to the user instead of panicking.
    pub fn report<T>(&mut self, r: anyhow::Result<T>) -> Option<T> {
        r.map_err(|e| self.toasts.push(format!("{e:#}"))).ok()
    }

    /// Shows a success/info message (rendered green; errors are red).
    pub fn info(&mut self, msg: impl Into<String>) {
        self.toasts.push(format!("{INFO_PREFIX}{}", msg.into()));
    }
}

#[derive(Default)]
pub struct Screens {
    pub dashboard: dashboard::State,
    pub project: project::State,
    pub findings: findings::State,
    pub hosts: hosts::State,
    pub flow_viewer: flow_viewer::State,
    pub library: library::State,
    pub flow_editor: flow_editor::State,
    pub checklists: checklists::State,
    pub search: search::State,
    pub reports: reports::State,
    pub output: output::State,
    /// Where the router saw the navigation last frame, and where it was before that: the
    /// standalone execution screen goes back to the latter.
    nav_seen: Option<Nav>,
    nav_before: Option<Nav>,
}

/// Records a navigation change: `seen` is the screen shown last frame, `before` the one
/// shown before it.
fn track_nav(seen: &mut Option<Nav>, before: &mut Option<Nav>, now: &Nav) {
    if seen.as_ref() != Some(now) {
        *before = seen.replace(now.clone());
    }
}

/// Routes the central panel to the screen for `cx.nav`.
pub fn show(s: &mut Screens, cx: &mut AppCtx, ui: &mut egui::Ui) {
    track_nav(&mut s.nav_seen, &mut s.nav_before, &cx.nav);
    match cx.nav.clone() {
        Nav::Dashboard => dashboard::show(&mut s.dashboard, cx, ui),
        Nav::Project(_) => project::show(&mut s.project, cx, ui),
        Nav::Findings(_) => findings::show(&mut s.findings, cx, ui),
        Nav::Host(_) => hosts::show(&mut s.hosts, cx, ui),
        Nav::FlowRun(_) => flow_viewer::show(&mut s.flow_viewer, cx, ui),
        Nav::Library => library::show(&mut s.library, cx, ui),
        Nav::FlowEdit(_) => flow_editor::show(&mut s.flow_editor, cx, ui),
        Nav::Group(_) => checklists::show(&mut s.checklists, cx, ui),
        Nav::Search => search::show(&mut s.search, cx, ui),
        Nav::Reports => reports::show(&mut s.reports, cx, ui),
        Nav::Execution(id) => {
            if ui.button("\u{2190} Back").clicked() {
                cx.nav = s.nav_before.clone().unwrap_or(Nav::Dashboard);
            }
            output::show(&mut s.output, cx, ui, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_tracking_remembers_the_previous_screen() {
        let (mut seen, mut before) = (None, None);
        track_nav(&mut seen, &mut before, &Nav::Dashboard);
        assert_eq!((seen.clone(), before.clone()), (Some(Nav::Dashboard), None));
        // Staying on a screen changes nothing.
        track_nav(&mut seen, &mut before, &Nav::Dashboard);
        track_nav(&mut seen, &mut before, &Nav::Search);
        assert_eq!(before, Some(Nav::Dashboard));
        track_nav(&mut seen, &mut before, &Nav::Search);
        track_nav(&mut seen, &mut before, &Nav::Execution(4));
        assert_eq!((seen, before), (Some(Nav::Execution(4)), Some(Nav::Search)));
    }
}
