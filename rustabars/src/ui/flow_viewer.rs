//! Flow run screen (`Nav::FlowRun(flow_execution_id)`). Owned by Task 37.
//!
//! Read-only picture of one run: every step of the flow is a node (at its saved editor position)
//! with its own status (F28), wires follow the `{stage.var}` mappings and the saved edges.
//! Clicking a node opens the step's execution in the embedded output viewer. The header has the
//! run picker, refresh and the Execute / Pause+Stop / Resume+Stop controls. Everything is read
//! back from the database whenever `cx.generation` changes (the engine's events), so there is no
//! polling. Resume and start are async in the lib and run on the runtime; their result comes
//! back over a channel.
//!
//! The graph is drawn directly with the painter inside a scroll area (pan with the scroll bars
//! or by dragging the background): a viewer needs no node dragging or wire editing.
//!
//! Timestamps are shown as UTC date and minute, like the output viewer.
//!
//! Single trivial query on the UI connection (no lib function exists for it): the newest
//! execution of a step's item, for steps that have no row in the run yet.

use super::{AppCtx, Nav, flow_run, output, widgets};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use rustabars::flows::engine::{self, FlowStart, RunStatus, StepStatus};
use rustabars::flows::{self, FlowFull};
use rustabars::hosts::{self, HostFilter};
use rustabars::model::{ChecklistItem, ExecStatus, FlowExecution, FlowStatus, FlowStep, TargetMode};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{LazyLock, mpsc};
use std::time::Duration;

const NODE_W: f32 = 280.0;
const NODE_H: f32 = 92.0;
const MARGIN: f32 = 30.0;
/// Where steps without a saved position go (the React viewer's fallback).
const AUTO_X: f32 = 200.0;
const AUTO_Y: f32 = 50.0;
const AUTO_STEP_Y: f32 = 140.0;
const PREVIEW_CHARS: usize = 40;

// ---------------------------------------------------------------- pure logic

/// What a node shows: the step's own status (F28), or why it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeState {
    /// Not reached yet.
    Pending,
    /// Its condition was false: later stages ran (or the run completed) and it left no row.
    Skipped,
    Exec(ExecStatus),
}

fn node_state(step: &StepStatus, all: &[StepStatus], run: FlowStatus) -> NodeState {
    match step.status {
        Some(s) => NodeState::Exec(s),
        None if run == FlowStatus::Completed || all.iter().any(|o| o.order_index > step.order_index && o.status.is_some()) => {
            NodeState::Skipped
        }
        None => NodeState::Pending,
    }
}

impl NodeState {
    fn label(self) -> &'static str {
        match self {
            NodeState::Pending => "pending",
            NodeState::Skipped => "skipped",
            NodeState::Exec(s) => s.as_str(),
        }
    }

    fn colors(self) -> widgets::BadgeColors {
        match self {
            NodeState::Pending => widgets::status_colors(ExecStatus::Pending),
            NodeState::Skipped => widgets::BadgeColors {
                fill: Color32::from_rgb(0x1F, 0x29, 0x37),
                border: Color32::from_rgb(0x37, 0x41, 0x51),
                text: Color32::from_rgb(0x6B, 0x72, 0x80),
            },
            NodeState::Exec(s) => widgets::status_colors(s),
        }
    }
}

/// Colours of the run's overall status badge: the step colours plus purple for paused.
fn flow_colors(s: FlowStatus) -> widgets::BadgeColors {
    let exec = match s {
        FlowStatus::Pending => ExecStatus::Pending,
        FlowStatus::Running => ExecStatus::Running,
        FlowStatus::Completed => ExecStatus::Completed,
        FlowStatus::Failed => ExecStatus::Failed,
        FlowStatus::Cancelled => ExecStatus::Cancelled,
        FlowStatus::Paused => {
            return widgets::BadgeColors {
                fill: Color32::from_rgb(0x4C, 0x1D, 0x95),
                border: Color32::from_rgb(0x8B, 0x5C, 0xF6),
                text: Color32::from_rgb(0xC4, 0xB5, 0xFD),
            };
        }
    };
    widgets::status_colors(exec)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadgeKind {
    Mode,
    Time,
    Batch,
}

/// Text of one node, ready to draw.
#[derive(Debug, Clone, PartialEq)]
struct Card {
    title: String,
    command: String,
    state: NodeState,
    badges: Vec<(BadgeKind, String)>,
}

fn preview(command: &str) -> String {
    if command.chars().count() > PREVIEW_CHARS {
        format!("{}...", command.chars().take(PREVIEW_CHARS).collect::<String>())
    } else {
        command.to_string()
    }
}

fn card(step: &FlowStep, item: &ChecklistItem, status: Option<&StepStatus>, state: NodeState) -> Card {
    let mut badges = Vec::new();
    if step.target_mode != TargetMode::Inherit {
        badges.push((BadgeKind::Mode, step.target_mode.to_string()));
    }
    if let Some(t) = status.and_then(|s| s.started_at.as_deref()) {
        badges.push((BadgeKind::Time, widgets::short_time(t).to_string()));
    }
    if let Some(b) = status.and_then(|s| s.batch) {
        badges.push((BadgeKind::Batch, format!("{}/{} targets", b.successful, b.total)));
    }
    Card {
        title: if item.name.is_empty() { "Unknown".to_string() } else { item.name.clone() },
        command: preview(&item.command_template),
        state,
        badges,
    }
}

/// One step as the graph builder needs it.
struct Geo<'a> {
    order: i64,
    pos: &'a Value,
    mapping: &'a Value,
}

/// Node positions and wires, indexed like the steps.
#[derive(Debug, Default, PartialEq)]
struct Graph {
    pos: Vec<(f32, f32)>,
    edges: Vec<(usize, usize)>,
}

static EDGE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\d+)\.(\w+)\}").expect("valid regex"));

fn step_pos(v: &Value) -> Option<(f32, f32)> {
    Some((v.get("x")?.as_f64()? as f32, v.get("y")?.as_f64()? as f32))
}

fn stage_of(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

/// Saved position, else the stacked default (only steps without one advance the row).
fn build_graph(steps: &[Geo], flow_definition: &Value) -> Graph {
    let mut y = AUTO_Y;
    let pos = steps
        .iter()
        .map(|s| {
            step_pos(s.pos).unwrap_or_else(|| {
                let p = (AUTO_X, y);
                y += AUTO_STEP_Y;
                p
            })
        })
        .collect();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut add = |from_stage: i64, to: &dyn Fn(usize) -> bool| {
        for s in (0..steps.len()).filter(|&s| steps[s].order == from_stage) {
            for t in (0..steps.len()).filter(|&t| to(t) && t != s) {
                if !edges.contains(&(s, t)) {
                    edges.push((s, t));
                }
            }
        }
    };
    // Mapping edges: the first `{stage.var}` of each mapping value feeds this step.
    for (t, step) in steps.iter().enumerate() {
        let Some(map) = step.mapping.as_object() else { continue };
        for m in map.values() {
            let expr = match m {
                Value::String(s) => s.as_str(),
                Value::Object(o) => o.get("source").and_then(Value::as_str).unwrap_or(""),
                _ => "",
            };
            if let Some(stage) = EDGE_REF.captures(expr).and_then(|c| c[1].parse().ok()) {
                add(stage, &|i| i == t);
            }
        }
    }
    // Saved wires: stage to stage.
    for e in flow_definition.get("edges").and_then(Value::as_array).into_iter().flatten() {
        if let (Some(src), Some(dst)) = (e.get("source").and_then(stage_of), e.get("target").and_then(stage_of)) {
            add(src, &|i| steps[i].order == dst);
        }
    }
    Graph { pos, edges }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Controls {
    Execute,
    PauseStop,
    ResumeStop,
}

/// Same as the React `isExecuting` / `isPaused` flags.
fn controls(s: FlowStatus) -> Controls {
    match s {
        FlowStatus::Running => Controls::PauseStop,
        FlowStatus::Paused => Controls::ResumeStop,
        _ => Controls::Execute,
    }
}

/// `abcdef12...` for the header.
fn short_run_id(id: &str) -> String {
    format!("{}...", id.chars().take(8).collect::<String>())
}

/// First three targets, then `+n`.
fn targets_summary(targets: &Value) -> String {
    let all: Vec<&str> = targets.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut s = all.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    if all.len() > 3 {
        s.push_str(&format!(" +{}", all.len() - 3));
    }
    s
}

fn target_count(targets: &Value) -> usize {
    targets.as_array().map_or(0, Vec::len)
}

/// The toast for a run that just ended (the React `flow_finished` toast). A user stop already
/// said so; `None` when nothing finished.
fn finish_message(prev: Option<FlowStatus>, run: &FlowExecution) -> Option<(bool, String)> {
    let prev = prev?;
    if prev.is_terminal() || !run.status.is_terminal() {
        return None;
    }
    match run.status {
        FlowStatus::Completed => Some((true, "Flow completed".into())),
        FlowStatus::Failed => Some((false, format!("Flow failed: {}", run.error.as_deref().unwrap_or("unknown error")))),
        _ => None,
    }
}

/// Where Back goes: a project flow returns to the Flows tab of its project, a template to the
/// library.
fn back_target(project: Option<i64>) -> (Nav, Option<&'static str>) {
    match project {
        Some(p) => (Nav::Project(p), Some("flows")),
        None => (Nav::Library, None),
    }
}

/// The execution a node opens: its own row in this run, else the item's newest one.
fn panel_target(own: Option<i64>, newest: Option<i64>) -> Option<i64> {
    own.or(newest)
}

// ---------------------------------------------------------------- state

struct HostChoice {
    id: i64,
    ip: String,
    hostname: Option<String>,
    tags: Vec<String>,
}

struct ExecModal {
    hosts: Vec<HostChoice>,
    /// The host list while it is being read.
    rx: Option<mpsc::Receiver<anyhow::Result<Vec<HostChoice>>>>,
    selected: BTreeSet<i64>,
    manual: String,
    vars: String,
    /// A start without targets waits here for the user's yes (the warning text with it).
    confirm: Option<(FlowStart, String)>,
}

/// The side panel: one step's output.
struct Panel {
    step_id: i64,
    name: String,
    execution: Option<i64>,
}

enum Done {
    Resumed,
    Paused,
    Stopped,
    Started(String),
}

/// An action running off the UI thread: the run it belongs to and its result channel.
type Pending = (String, mpsc::Receiver<anyhow::Result<Done>>);

#[derive(Default)]
pub struct State {
    run_id: Option<String>,
    /// `cx.generation` the cached data was read at; `None` = read now.
    gen_seen: Option<u64>,
    status: Option<RunStatus>,
    flow: Option<FlowFull>,
    graph: Graph,
    runs: Vec<FlowExecution>,
    panel: Option<Panel>,
    output: output::State,
    exec: Option<ExecModal>,
    /// Survives a switch to another run, so a late result is still reported.
    pending: Vec<Pending>,
    /// Message of the last failed load (the previous data stays on screen).
    error: Option<String>,
    /// The next load re-reads the flow and the run list too.
    force: bool,
}

// ---------------------------------------------------------------- loading and actions

/// Which steps a status covers; the graph is rebuilt only when this changes.
fn step_signature(s: &RunStatus) -> (i64, Vec<(i64, i64, i64)>) {
    (s.run.flow_id, s.steps.iter().map(|x| (x.step_id, x.order_index, x.item_id)).collect())
}

fn build_flow_graph(f: &FlowFull) -> Graph {
    let geo: Vec<Geo> = f.steps.iter().map(|(s, _)| Geo { order: s.order_index, pos: &s.ui_position, mapping: &s.input_mapping }).collect();
    build_graph(&geo, &f.flow.flow_definition)
}

/// Reads the run status on every call; the flow (and graph) only when its step set changed and
/// the run list only when this run's status changed. A failed read keeps what is on screen.
fn load(st: &mut State, cx: &mut AppCtx, id: &str) {
    st.gen_seen = Some(cx.generation);
    let force = std::mem::take(&mut st.force);
    let status = match engine::run_status(&cx.conn, id) {
        Ok(s) => s,
        Err(e) => {
            st.error = Some(format!("{e:#}"));
            return;
        }
    };
    st.error = None;
    let prev = st.status.as_ref().map(|s| s.run.status);
    if let Some((ok, msg)) = finish_message(prev, &status.run) {
        if ok {
            cx.info(msg);
        } else {
            cx.toasts.push(msg);
        }
    }
    let same_steps = st.status.as_ref().is_some_and(|p| step_signature(p) == step_signature(&status));
    if force || st.flow.is_none() || !same_steps {
        match flows::get(&cx.conn, status.run.flow_id) {
            Ok(f) => {
                st.graph = build_flow_graph(&f);
                st.flow = Some(f);
            }
            Err(e) => {
                st.error = Some(format!("{e:#}"));
                st.flow = None;
            }
        }
    }
    if force || st.runs.is_empty() || prev != Some(status.run.status) {
        st.runs = cx.report(engine::list_runs(&cx.conn, status.run.flow_id)).unwrap_or_default();
    }
    st.status = Some(status);
}

fn latest_execution(c: &Connection, item_id: i64, host_id: Option<i64>) -> anyhow::Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT id FROM executions WHERE item_id = ?1 AND deleted_at IS NULL AND (?2 IS NULL OR host_id = ?2)
         ORDER BY created_at DESC, id DESC LIMIT 1",
        rusqlite::params![item_id, host_id],
        |r| r.get(0),
    )
    .optional()?)
}

fn open_step(st: &mut State, cx: &mut AppCtx, idx: usize) {
    let (Some(flow), Some(status)) = (&st.flow, &st.status) else { return };
    let Some((step, item)) = flow.steps.get(idx) else { return };
    let own = status.steps.iter().find(|s| s.step_id == step.id).and_then(|s| s.execution_id);
    let newest = if own.is_none() { cx.report(latest_execution(&cx.conn, item.id, status.run.host_id)).flatten() } else { None };
    st.panel = Some(Panel { step_id: step.id, name: item.name.clone(), execution: panel_target(own, newest) });
}

fn spawn_action(st: &mut State, cx: &AppCtx, ctx: &egui::Context, run_id: &str, job: impl std::future::Future<Output = anyhow::Result<Done>> + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    cx.rt.spawn(async move {
        let _ = tx.send(job.await);
        ctx.request_repaint();
    });
    st.pending.push((run_id.to_string(), rx));
}

/// For lib calls that take the run lock or a write transaction: off the UI thread.
fn spawn_blocking_action(st: &mut State, cx: &AppCtx, ctx: &egui::Context, run_id: &str, job: impl FnOnce() -> anyhow::Result<Done> + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    cx.rt.spawn_blocking(move || {
        let _ = tx.send(job());
        ctx.request_repaint();
    });
    st.pending.push((run_id.to_string(), rx));
}

fn resume(st: &mut State, cx: &AppCtx, ctx: &egui::Context, id: &str) {
    let (engine, rid) = (cx.engine.clone(), id.to_string());
    spawn_action(st, cx, ctx, id, async move { engine::resume(&engine, &rid).await.map(|()| Done::Resumed) });
}

fn pause(st: &mut State, cx: &AppCtx, ctx: &egui::Context, id: &str) {
    let (engine, rid) = (cx.engine.clone(), id.to_string());
    spawn_blocking_action(st, cx, ctx, id, move || engine::pause(&engine, &rid).map(|()| Done::Paused));
}

fn stop(st: &mut State, cx: &AppCtx, ctx: &egui::Context, id: &str) {
    let (engine, rid) = (cx.engine.clone(), id.to_string());
    spawn_blocking_action(st, cx, ctx, id, move || engine::cancel(&engine, &rid).map(|()| Done::Stopped));
}

fn start(st: &mut State, cx: &AppCtx, ctx: &egui::Context, run_id: &str, flow_id: i64, s: FlowStart) {
    let engine = cx.engine.clone();
    spawn_action(st, cx, ctx, run_id, async move { engine::start(&engine, flow_id, s).await.map(Done::Started) });
}

/// Applies the results of pending actions as they arrive (also those of a run we left).
fn poll(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    for (run, rx) in std::mem::take(&mut st.pending) {
        match rx.try_recv() {
            Ok(Ok(done)) => {
                match done {
                    Done::Resumed => cx.info("Execution resumed"),
                    Done::Paused => cx.info("Execution paused"),
                    Done::Stopped => cx.info("Execution stopped"),
                    Done::Started(id) => {
                        cx.info("Flow execution started");
                        cx.nav = Nav::FlowRun(id);
                    }
                }
                st.gen_seen = None;
            }
            Ok(Err(e)) => cx.toasts.push(format!("{e:#}")),
            Err(mpsc::TryRecvError::Empty) => {
                st.pending.push((run, rx));
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }
}

/// The project's in-scope hosts that have an IP, by IP. Out-of-scope hosts are never offered;
/// no row cap (F27).
fn load_choices(c: &Connection, project: i64) -> anyhow::Result<Vec<HostChoice>> {
    let f = HostFilter { excluded: Some(false), sort: Some("ip_address".into()), ..HostFilter::default() };
    let mut choices = Vec::new();
    for row in hosts::list(c, project, &f)?.0 {
        let h = row.host;
        if let Some(ip) = h.ip_address {
            let tags = h.tags.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            choices.push(HostChoice { id: h.id, ip, hostname: h.hostname, tags });
        }
    }
    Ok(choices)
}

/// Opens the Execute modal at once; the host list is read on a blocking task.
fn open_exec_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context) {
    let Some(flow) = st.flow.as_ref() else { return };
    let rx = flow.flow.project_id.map(|project| {
        let (tx, rx) = mpsc::channel();
        let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
        cx.rt.spawn_blocking(move || {
            let _ = tx.send(rustabars::db::open(&db_file).map_err(Into::into).and_then(|c| load_choices(&c, project)));
            ctx.request_repaint();
        });
        rx
    });
    st.exec = Some(ExecModal { hosts: Vec::new(), rx, selected: BTreeSet::new(), manual: String::new(), vars: "{}".into(), confirm: None });
}

// ---------------------------------------------------------------- drawing

fn badge(ui: &mut egui::Ui, text: &str, c: widgets::BadgeColors) {
    egui::Frame::new()
        .fill(c.fill)
        .stroke(Stroke::new(1.0, c.border))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(text).small().color(c.text)));
}

fn colored_button(text: &str, fill: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(fill)
}

fn header(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, run: &FlowExecution) {
    let ctx = ui.ctx().clone();
    let (flow_name, project) = st.flow.as_ref().map_or(("Loading...".to_string(), None), |f| (f.flow.name.clone(), f.flow.project_id));
    let busy = st.pending.iter().any(|(r, _)| *r == run.id);
    ui.horizontal(|ui| {
        if ui.button("\u{2190} Back").clicked() {
            (cx.nav, cx.open_tab) = back_target(project);
        }
        ui.vertical(|ui| {
            ui.heading(flow_name);
            ui.horizontal(|ui| {
                badge(ui, run.status.as_str(), flow_colors(run.status));
                let n = target_count(&run.targets);
                if n > 0 {
                    ui.weak(format!("{n} targets"));
                }
                ui.weak(RichText::new(short_run_id(&run.id)).monospace());
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            match controls(run.status) {
                Controls::Execute => {
                    if ui.add_enabled(!busy && st.flow.is_some(), colored_button("\u{25B6} Execute Flow", Color32::from_rgb(0x16, 0xA3, 0x4A))).clicked() {
                        open_exec_modal(st, cx, &ctx);
                    }
                }
                Controls::PauseStop => {
                    if ui.add_enabled(!busy, colored_button("Stop", Color32::from_rgb(0xDC, 0x26, 0x26))).on_hover_text("Stop flow execution").clicked() {
                        stop(st, cx, &ctx, &run.id);
                    }
                    if ui.add_enabled(!busy, colored_button("Pause", Color32::from_rgb(0x93, 0x33, 0xEA))).on_hover_text("Pause flow execution").clicked() {
                        pause(st, cx, &ctx, &run.id);
                    }
                }
                Controls::ResumeStop => {
                    if ui.add_enabled(!busy, colored_button("Stop", Color32::from_rgb(0xDC, 0x26, 0x26))).on_hover_text("Stop flow execution").clicked() {
                        stop(st, cx, &ctx, &run.id);
                    }
                    if ui.add_enabled(!busy, colored_button("\u{25B6} Resume", Color32::from_rgb(0x16, 0xA3, 0x4A))).on_hover_text("Resume flow execution").clicked() {
                        resume(st, cx, &ctx, &run.id);
                    }
                }
            }
            if busy {
                ui.spinner();
            }
            if ui.button("Refresh").clicked() {
                st.gen_seen = None;
                st.force = true;
            }
            ui.menu_button("History", |ui| {
                ui.set_min_width(300.0);
                if st.runs.is_empty() {
                    ui.weak("No executions yet");
                }
                egui::ScrollArea::vertical().max_height(256.0).show(ui, |ui| {
                    for r in &st.runs {
                        ui.horizontal(|ui| {
                            badge(ui, r.status.as_str(), flow_colors(r.status));
                            if ui.selectable_label(r.id == run.id, &r.created_at).clicked() {
                                cx.nav = Nav::FlowRun(r.id.clone());
                                ui.close();
                            }
                        });
                        let t = targets_summary(&r.targets);
                        if !t.is_empty() {
                            ui.weak(t);
                        }
                    }
                });
            });
        });
    });
}

fn curve(painter: &egui::Painter, from: Pos2, to: Pos2, color: Color32) {
    let dy = ((to.y - from.y).abs() / 2.0).max(40.0);
    let pts = [from, from + Vec2::new(0.0, dy), to - Vec2::new(0.0, dy), to];
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(pts, false, Color32::TRANSPARENT, Stroke::new(2.0, color)));
    painter.add(egui::Shape::convex_polygon(vec![to, to + Vec2::new(-5.0, -9.0), to + Vec2::new(5.0, -9.0)], color, Stroke::NONE));
}

fn draw_card(painter: &egui::Painter, rect: Rect, c: &Card, selected: bool) {
    let colors = c.state.colors();
    painter.rect(rect, 8.0, colors.fill, Stroke::new(if selected { 3.0 } else { 2.0 }, colors.border), StrokeKind::Inside);
    let p = painter.with_clip_rect(rect.shrink(3.0));
    let (x, y) = (rect.min.x + 12.0, rect.min.y + 10.0);
    p.circle_filled(Pos2::new(x + 4.0, y + 8.0), 4.0, colors.text);
    p.text(Pos2::new(x + 16.0, y), Align2::LEFT_TOP, &c.title, FontId::proportional(14.0), colors.text);
    p.text(Pos2::new(rect.max.x - 10.0, y + 2.0), Align2::RIGHT_TOP, c.state.label(), FontId::proportional(10.0), colors.text.gamma_multiply(0.7));
    p.text(Pos2::new(x, y + 26.0), Align2::LEFT_TOP, &c.command, FontId::monospace(10.0), colors.text.gamma_multiply(0.6));
    let mut bx = x;
    let by = y + 50.0;
    for (kind, text) in &c.badges {
        let (fg, bg) = match kind {
            BadgeKind::Mode => (Color32::from_rgb(0xD8, 0xB4, 0xFE), Some(Color32::from_rgb(0xA8, 0x55, 0xF7))),
            BadgeKind::Batch => (Color32::from_rgb(0x93, 0xC5, 0xFD), Some(Color32::from_rgb(0x3B, 0x82, 0xF6))),
            BadgeKind::Time => (colors.text.gamma_multiply(0.5), None),
        };
        let galley = p.layout_no_wrap(text.clone(), FontId::proportional(10.0), fg);
        let r = Rect::from_min_size(Pos2::new(bx, by), galley.size() + Vec2::new(8.0, 2.0));
        if let Some(bg) = bg {
            p.rect_filled(r, 3.0, bg.gamma_multiply(0.2));
        }
        p.galley(r.min + Vec2::new(4.0, 1.0), galley, fg);
        bx = r.max.x + 6.0;
    }
}

/// Draws the whole graph; returns the index of the node clicked this frame.
fn draw_graph(ui: &mut egui::Ui, flow: &FlowFull, graph: &Graph, status: &RunStatus, selected: Option<i64>) -> Option<usize> {
    if flow.steps.is_empty() {
        ui.label(RichText::new("This flow has no steps.").italics().weak());
        return None;
    }
    let (min_x, min_y, max_x, max_y) = graph.pos.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |a, p| (a.0.min(p.0), a.1.min(p.1), a.2.max(p.0), a.3.max(p.1)));
    let size = Vec2::new(max_x - min_x + NODE_W + 2.0 * MARGIN, max_y - min_y + NODE_H + 2.0 * MARGIN);
    let mut clicked = None;
    egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
        let (resp, painter) = ui.allocate_painter(size, Sense::hover());
        let origin = resp.rect.min + Vec2::new(MARGIN - min_x, MARGIN - min_y);
        let rects: Vec<Rect> = graph.pos.iter().map(|p| Rect::from_min_size(origin + Vec2::new(p.0, p.1), Vec2::new(NODE_W, NODE_H))).collect();
        let step_status = |i: usize| status.steps.iter().find(|s| s.step_id == flow.steps[i].0.id);
        for &(s, t) in &graph.edges {
            let running = step_status(t).is_some_and(|x| x.status == Some(ExecStatus::Running));
            let color = if running { Color32::from_rgb(0x3B, 0x82, 0xF6) } else { Color32::from_rgb(0x4B, 0x55, 0x63) };
            curve(&painter, rects[s].center_bottom(), rects[t].center_top(), color);
        }
        for (i, (step, item)) in flow.steps.iter().enumerate() {
            let st = step_status(i);
            let state = st.map_or(NodeState::Pending, |s| node_state(s, &status.steps, status.run.status));
            draw_card(&painter, rects[i], &card(step, item, st, state), selected == Some(step.id));
            let r = ui.interact(rects[i], egui::Id::unique(("flow_node", step.id)), Sense::click());
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

fn side_panel(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Some(panel) = &st.panel else { return };
    let (name, execution) = (panel.name.clone(), panel.execution);
    let mut close = false;
    egui::Panel::right("flow_viewer_output").default_size(ui.available_width() / 3.0).min_size(320.0).resizable(true).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.strong(&name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui.small_button("\u{2716}").on_hover_text("Close").clicked();
            });
        });
        ui.separator();
        match execution {
            Some(id) => output::show(&mut st.output, cx, ui, id),
            None => {
                ui.label(RichText::new("No executions for this step yet.").italics().weak());
            }
        }
    });
    if close {
        st.panel = None;
    }
}

fn exec_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, run_id: &str, flow_id: i64) {
    let Some(m) = st.exec.as_mut() else { return };
    if let Some(rx) = &m.rx {
        match rx.try_recv() {
            Ok(Ok(hosts)) => {
                m.hosts = hosts;
                m.rx = None;
            }
            Ok(Err(e)) => {
                cx.toasts.push(format!("Failed to load hosts: {e:#}"));
                m.rx = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => m.rx = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    let loading = m.rx.is_some();
    let mut answer = None;
    let r = egui::Modal::new(egui::Id::unique("flow_viewer_execute")).show(ctx, |ui| {
        ui.set_width(540.0);
        ui.heading("Execute Flow");
        ui.add_space(6.0);
        if loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading hosts...");
            });
        }
        if !m.hosts.is_empty() {
            ui.label(RichText::new("Select Hosts").strong());
            egui::ScrollArea::vertical().max_height(160.0).id_salt("flow_viewer_hosts").show(ui, |ui| {
                for h in &m.hosts {
                    let mut on = m.selected.contains(&h.id);
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut on, &h.ip).changed() {
                            if on {
                                m.selected.insert(h.id);
                            } else {
                                m.selected.remove(&h.id);
                            }
                        }
                        if let Some(n) = &h.hostname {
                            ui.weak(format!("({n})"));
                        }
                        for t in &h.tags {
                            ui.weak(RichText::new(t).small());
                        }
                    });
                }
            });
            ui.add_space(6.0);
        }
        ui.label(RichText::new("Manual Targets (one per line)").strong());
        ui.add(egui::TextEdit::multiline(&mut m.manual).desired_rows(4).desired_width(f32::INFINITY).hint_text("10.10.10.1\n10.10.10.2\nexample.com").font(egui::TextStyle::Monospace));
        ui.add_space(6.0);
        ui.label(RichText::new("Variables (JSON)").strong());
        ui.add(egui::TextEdit::multiline(&mut m.vars).desired_rows(3).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            // Not while the host list is loading: the empty-start warning needs the host count.
            if ui.add_enabled(!loading, colored_button("\u{25B6} Execute", Color32::from_rgb(0x16, 0xA3, 0x4A))).clicked() {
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
    match answer {
        Some(true) => {
            let picker: Vec<(i64, &str)> = m.hosts.iter().map(|h| (h.id, h.ip.as_str())).collect();
            let selected: Vec<i64> = m.selected.iter().copied().collect();
            match flow_run::start_request(&picker, &selected, &m.manual, &m.vars) {
                Ok(req) => match flow_run::all_hosts_notice(&req, m.hosts.len()) {
                    Some(text) => m.confirm = Some((req, text)),
                    None => {
                        st.exec = None;
                        start(st, cx, ctx, run_id, flow_id, req);
                    }
                },
                Err(e) => cx.toasts.push(e),
            }
        }
        Some(false) => st.exec = None,
        None => {}
    }
    // The warning for a start without targets: nothing runs before the user says yes.
    if let Some(m) = st.exec.as_mut()
        && let Some((_, text)) = &m.confirm
    {
        match widgets::confirm(ctx, "flow_viewer_all_hosts", text) {
            Some(true) => {
                if let Some((req, _)) = m.confirm.take() {
                    st.exec = None;
                    start(st, cx, ctx, run_id, flow_id, req);
                }
            }
            Some(false) => m.confirm = None,
            None => {}
        }
    }
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::FlowRun(id) = cx.nav.clone() else { return };
    let ctx = ui.ctx().clone();
    if st.run_id.as_deref() != Some(id.as_str()) {
        // Results of actions started on the previous run are still reported.
        let pending = std::mem::take(&mut st.pending);
        *st = State { run_id: Some(id.clone()), pending, ..State::default() };
    }
    poll(st, cx, &ctx);
    if st.gen_seen != Some(cx.generation) {
        load(st, cx, &id);
    }
    let Some(run) = st.status.as_ref().map(|s| s.run.clone()) else {
        if ui.button("\u{2190} Back").clicked() {
            cx.nav = Nav::Dashboard;
        }
        ui.colored_label(Color32::LIGHT_RED, st.error.as_deref().unwrap_or("Flow run not found."));
        if ui.button("Refresh").clicked() {
            st.gen_seen = None;
            st.force = true;
        }
        return;
    };
    header(st, cx, ui, &run);
    if let Some(e) = &st.error {
        ui.colored_label(Color32::LIGHT_RED, format!("Could not refresh (showing the last data): {e}"));
    }
    ui.separator();
    if st.exec.is_some() {
        exec_modal(st, cx, &ctx, &run.id, run.flow_id);
    }
    side_panel(st, cx, ui);
    let mut clicked = None;
    if let (Some(flow), Some(status)) = (&st.flow, &st.status) {
        clicked = draw_graph(ui, flow, &st.graph, status, st.panel.as_ref().map(|p| p.step_id));
    }
    if let Some(i) = clicked {
        open_step(st, cx, i);
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::flows::engine::BatchProgress;
    use serde_json::json;

    fn status(step_id: i64, order: i64, s: Option<ExecStatus>) -> StepStatus {
        StepStatus { step_id, order_index: order, item_id: step_id, status: s, execution_id: s.map(|_| step_id * 10), started_at: None, completed_at: None, exit_code: None, batch: None }
    }

    /// F28: two steps of one stage keep their own status; a step that never ran is skipped once
    /// later stages ran or the run completed, otherwise pending.
    #[test]
    fn f28_per_step_status() {
        let all = vec![
            status(1, 0, Some(ExecStatus::Completed)),
            status(2, 0, Some(ExecStatus::Failed)),
            status(3, 1, None),
            status(4, 2, Some(ExecStatus::Running)),
            status(5, 3, None),
        ];
        let run = FlowStatus::Running;
        assert_eq!(node_state(&all[0], &all, run), NodeState::Exec(ExecStatus::Completed));
        assert_eq!(node_state(&all[1], &all, run), NodeState::Exec(ExecStatus::Failed));
        assert_eq!(node_state(&all[2], &all, run), NodeState::Skipped);
        assert_eq!(node_state(&all[4], &all, run), NodeState::Pending);
        assert_eq!(node_state(&all[4], &all, FlowStatus::Completed), NodeState::Skipped);
        assert_eq!(node_state(&all[4], &all, FlowStatus::Cancelled), NodeState::Pending);
    }

    #[test]
    fn node_card_and_colors() {
        assert_eq!(preview(&"a".repeat(40)), "a".repeat(40));
        assert_eq!(preview(&"a".repeat(41)), format!("{}...", "a".repeat(40)));
        assert_eq!(NodeState::Exec(ExecStatus::Timeout).colors().border, widgets::status_colors(ExecStatus::Failed).border);
        assert_eq!(NodeState::Pending.colors().fill, widgets::status_colors(ExecStatus::Pending).fill);
        assert_eq!(NodeState::Exec(ExecStatus::Running).label(), "running");
        assert_ne!(flow_colors(FlowStatus::Paused).border, flow_colors(FlowStatus::Running).border);
        let mut st = status(1, 0, Some(ExecStatus::Running));
        st.started_at = Some("2026-12-08 10:11:12.345".into());
        st.batch = Some(BatchProgress { total: 5, completed: 3, successful: 2 });
        let step = FlowStep {
            id: 1,
            flow_id: 1,
            checklist_item_id: 1,
            order_index: 0,
            input_mapping: json!({}),
            condition: None,
            on_failure: rustabars::model::OnFailure::Stop,
            timeout_override: None,
            target_mode: TargetMode::All,
            target_filter: json!({}),
            ui_position: json!({}),
        };
        let c = card(&step, &item("", "nmap {target}"), Some(&st), NodeState::Exec(ExecStatus::Running));
        assert_eq!(c.title, "Unknown");
        assert_eq!(
            c.badges,
            vec![(BadgeKind::Mode, "all".to_string()), (BadgeKind::Time, "2026-12-08 10:11".to_string()), (BadgeKind::Batch, "2/5 targets".to_string())]
        );
        let inherit = FlowStep { target_mode: TargetMode::Inherit, ..step };
        assert!(card(&inherit, &item("n", "c"), None, NodeState::Pending).badges.is_empty());
    }

    fn item(name: &str, command: &str) -> ChecklistItem {
        ChecklistItem {
            id: 1,
            group_id: 1,
            name: name.into(),
            description: None,
            command_template: command.into(),
            output_regex: json!({}),
            variables: json!({}),
            order_index: 0,
            enabled: true,
            is_trashed: false,
            timeout: 60,
            alert_patterns: json!([]),
            finding_template: json!({}),
            input_definitions: json!([]),
            storage_policy: json!({}),
            parameter_schema: json!({}),
            target_filter: json!({}),
            tags: json!([]),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn graph_layout_and_edges() {
        let (none, p) = (json!({}), json!({"x": 5.0, "y": 7.0}));
        let (m_a, m_b) = (json!({"t": "{0.stdout}"}), json!({"t": {"source": "{1.out} {0.x}", "parser": "x"}, "u": "literal"}));
        let steps = [
            Geo { order: 0, pos: &none, mapping: &none },
            Geo { order: 0, pos: &p, mapping: &none },
            Geo { order: 1, pos: &none, mapping: &m_a },
            Geo { order: 2, pos: &none, mapping: &m_b },
        ];
        let g = build_graph(&steps, &json!({"edges": [{"source": 0, "target": 2}, {"source": 2, "target": 1}, {"source": 9, "target": 1}]}));
        // Positioned steps do not advance the stacked row.
        assert_eq!(g.pos, vec![(200.0, 50.0), (5.0, 7.0), (200.0, 190.0), (200.0, 330.0)]);
        // Mapping edges: stage 0 -> step 2; first match only for step 3 (stage 1 -> step 3).
        // Saved edges: stage 0 -> stage 2 (both stage-0 steps to step 3), stage 2 -> stage 1.
        let mut e = g.edges.clone();
        e.sort_unstable();
        assert_eq!(e, vec![(0, 2), (0, 3), (1, 2), (1, 3), (2, 3), (3, 2)]);
    }

    #[test]
    fn control_state_machine() {
        assert_eq!(controls(FlowStatus::Running), Controls::PauseStop);
        assert_eq!(controls(FlowStatus::Paused), Controls::ResumeStop);
        for s in [FlowStatus::Pending, FlowStatus::Completed, FlowStatus::Failed, FlowStatus::Cancelled] {
            assert_eq!(controls(s), Controls::Execute);
        }
    }

    #[test]
    fn back_returns_to_the_flows_tab() {
        assert_eq!(back_target(Some(3)), (Nav::Project(3), Some("flows")));
        assert_eq!(back_target(None), (Nav::Library, None));
    }

    #[test]
    fn header_and_history() {
        assert_eq!(short_run_id("0123456789abcdef"), "01234567...");
        assert_eq!(targets_summary(&json!([])), "");
        assert_eq!(targets_summary(&json!(["a", "b", "c"])), "a, b, c");
        assert_eq!(targets_summary(&json!(["a", "b", "c", "d", "e"])), "a, b, c +2");
        assert_eq!(target_count(&json!(["a", "b"])), 2);
        assert_eq!(target_count(&Value::Null), 0);
    }

    fn run(status: FlowStatus, error: Option<&str>) -> FlowExecution {
        FlowExecution {
            id: "r".into(),
            flow_id: 1,
            status,
            variables: json!({}),
            target: None,
            targets: json!([]),
            host_id: None,
            started_at: None,
            completed_at: None,
            created_at: String::new(),
            error: error.map(String::from),
            paused_at_step: None,
        }
    }

    /// The finish toast fires once, on the transition, and not for a user stop or a first load.
    #[test]
    fn refresh_on_flow_events() {
        let done = run(FlowStatus::Completed, None);
        assert_eq!(finish_message(Some(FlowStatus::Running), &done), Some((true, "Flow completed".into())));
        assert_eq!(finish_message(Some(FlowStatus::Completed), &done), None);
        assert_eq!(finish_message(None, &done), None);
        assert_eq!(finish_message(Some(FlowStatus::Running), &run(FlowStatus::Running, None)), None);
        assert_eq!(finish_message(Some(FlowStatus::Paused), &run(FlowStatus::Cancelled, None)), None);
        assert_eq!(
            finish_message(Some(FlowStatus::Running), &run(FlowStatus::Failed, Some("boom"))),
            Some((false, "Flow failed: boom".into()))
        );
    }

    /// Status changes alone do not change the step signature; a different step set does.
    #[test]
    fn graph_rebuilt_only_for_a_new_step_set() {
        let a = RunStatus { run: run(FlowStatus::Running, None), steps: vec![status(1, 0, None), status(2, 1, None)] };
        let b = RunStatus { run: run(FlowStatus::Completed, None), steps: vec![status(1, 0, Some(ExecStatus::Completed)), status(2, 1, None)] };
        let c = RunStatus { run: run(FlowStatus::Running, None), steps: vec![status(1, 0, None), status(3, 1, None)] };
        assert_eq!(step_signature(&a), step_signature(&b));
        assert_ne!(step_signature(&a), step_signature(&c));
    }

    #[test]
    fn side_panel_history() {
        assert_eq!(panel_target(Some(3), Some(9)), Some(3));
        assert_eq!(panel_target(None, Some(9)), Some(9));
        assert_eq!(panel_target(None, None), None);
    }
}
