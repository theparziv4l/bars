//! Flow editor screen (Nav::FlowEdit). Owned by Task 38.
//!
//! One node = one step (a checklist item), one input pin and one output pin. A wire is a
//! dependency; its variable mappings are edited from the connection list in the right panel
//! because egui-snarl cannot select a wire. Saving goes through `flows::save`, which derives each
//! step's stage (`order_index`) from the wires. Input mappings that are not `{stage.var}` edge
//! mappings (item-name references, literals, multi-placeholder values) ride along on the node
//! untouched and are merged back on save (F1).

use super::{AppCtx, Nav, widgets};
use eframe::egui;
use egui_snarl::ui::{PinInfo, SnarlStyle, SnarlViewer, SnarlWidget, get_selected_nodes};
use egui_snarl::{InPin, InPinId, NodeId, OutPin, OutPinId, Snarl};
use regex::Regex;
use rustabars::checklists::{self, ItemView};
use rustabars::flows::{self, FlowFull, StepInput};
use rustabars::model::{ChecklistGroup, Flow, OnFailure, TargetMode};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

const NODE_WIDTH: f32 = 250.0;
/// Where nodes without a saved position go (the React editor's fallback).
const AUTO_X: f32 = 250.0;
const AUTO_Y: f32 = 50.0;
const AUTO_STEP_Y: f32 = 150.0;
const PREVIEW_CHARS: usize = 50;
const SNARL_ID: &str = "flow_editor_snarl";

// ---------------------------------------------------------------- pure model

/// One variable mapping on a wire: the source step's output `source_var` feeds the target
/// step's input `target_var`, optionally narrowed by a parser regex.
#[derive(Debug, Clone, PartialEq)]
struct Mapping {
    target_var: String,
    source_var: String,
    parser: Option<String>,
}

/// Everything the editor keeps per step.
#[derive(Debug, Clone)]
struct StepNode {
    item_id: i64,
    name: String,
    command: String,
    /// `stdout` first, then the item's output_regex keys.
    outputs: Vec<String>,
    /// Placeholders of the command template.
    inputs: Vec<String>,
    target_mode: TargetMode,
    /// Comma separated tags (edit buffer for `target_filter.tags`).
    tags: String,
    target_filter: Value,
    on_failure: OnFailure,
    condition: String,
    /// Edit buffer; empty means the item's default.
    timeout: String,
    /// input_mapping entries that are not edge mappings, saved verbatim.
    preserved: Map<String, Value>,
}

type Edges = Vec<(usize, usize)>;

/// A flow converted for the canvas. Nodes are indexed by their position in `flows::get`.
struct Loaded {
    nodes: Vec<StepNode>,
    positions: Vec<(f32, f32)>,
    edges: Vec<(usize, usize)>,
    mappings: HashMap<(usize, usize), Vec<Mapping>>,
}

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\w+)\}").expect("valid regex"));
static EDGE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\{(\d+)\.(\w+)\}$").expect("valid regex"));

/// Where Back goes: a project flow returns to its project, a library template to the library.
fn back_target(flow: &Flow) -> Nav {
    flow.project_id.map_or(Nav::Library, Nav::Project)
}

/// Only library templates are edited (the React route is `/library/flow/:id`).
fn is_editable(flow: &Flow) -> bool {
    flow.project_id.is_none()
}

fn placeholders(command: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in PLACEHOLDER.captures_iter(command) {
        if !out.contains(&c[1].to_string()) {
            out.push(c[1].to_string());
        }
    }
    out
}

/// `stdout` plus the keys of the item's output_regex.
fn output_names(output_regex: &Value) -> Vec<String> {
    let mut out = vec!["stdout".to_string()];
    if let Some(m) = output_regex.as_object() {
        out.extend(m.keys().filter(|k| *k != "stdout").cloned());
    }
    out
}

fn preview(command: &str) -> String {
    if command.chars().count() > PREVIEW_CHARS {
        format!("{}...", command.chars().take(PREVIEW_CHARS).collect::<String>())
    } else {
        command.to_string()
    }
}

fn split_tags(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect()
}

/// `{stage.var}` or `{source: "{stage.var}", parser}` -> (stage, var, parser). Anything else (item
/// names, literals, several placeholders, extra keys) is not an edge mapping.
fn parse_edge_mapping(v: &Value) -> Option<(i64, String, Option<String>)> {
    let (expr, parser) = match v {
        Value::String(s) => (s.as_str(), None),
        Value::Object(o) if o.keys().all(|k| k == "source" || k == "parser") => {
            let parser = o.get("parser").and_then(Value::as_str).filter(|p| !p.is_empty()).map(String::from);
            (o.get("source")?.as_str()?, parser)
        }
        _ => return None,
    };
    let c = EDGE_REF.captures(expr)?;
    Some((c[1].parse().ok()?, c[2].to_string(), parser))
}

fn step_node(step: &rustabars::model::FlowStep, item: &rustabars::model::ChecklistItem) -> StepNode {
    let tags = step
        .target_filter
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    StepNode {
        item_id: item.id,
        name: item.name.clone(),
        command: item.command_template.clone(),
        outputs: output_names(&item.output_regex),
        inputs: placeholders(&item.command_template),
        target_mode: step.target_mode,
        tags,
        target_filter: step.target_filter.clone(),
        on_failure: step.on_failure,
        condition: step.condition.clone().unwrap_or_default(),
        timeout: step.timeout_override.map(|t| t.to_string()).unwrap_or_default(),
        preserved: Map::new(),
    }
}

/// Builds the canvas model: nodes, positions, edges from `{stage.var}` mappings and from
/// `flow_definition.edges` (both stage-level, expanded to every node of the stage), and the
/// mappings per edge. Every other input mapping is kept verbatim on its node.
fn load(full: &FlowFull) -> Loaded {
    let mut stages: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, (s, _)) in full.steps.iter().enumerate() {
        stages.entry(s.order_index).or_default().push(i);
    }
    let mut nodes: Vec<StepNode> = full.steps.iter().map(|(s, item)| step_node(s, item)).collect();

    let mut positions = Vec::with_capacity(nodes.len());
    let mut y = AUTO_Y;
    for (s, _) in &full.steps {
        match s.ui_position.get("x").and_then(Value::as_f64) {
            Some(x) => positions.push((x as f32, s.ui_position.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32)),
            None => {
                positions.push((AUTO_X, y));
                y += AUTO_STEP_Y;
            }
        }
    }

    let mut edges: Vec<(usize, usize)> = Vec::new();
    let add_edge = |edges: &mut Vec<(usize, usize)>, e: (usize, usize)| {
        if !edges.contains(&e) {
            edges.push(e);
        }
    };
    let mut mappings: HashMap<(usize, usize), Vec<Mapping>> = HashMap::new();
    for (i, (step, _)) in full.steps.iter().enumerate() {
        let Some(map) = step.input_mapping.as_object() else { continue };
        for (var, v) in map {
            let sources: Vec<usize> = parse_edge_mapping(v)
                .map(|(stage, ..)| stages.get(&stage).into_iter().flatten().copied().filter(|&s| s != i).collect())
                .unwrap_or_default();
            match parse_edge_mapping(v) {
                Some((_, source_var, parser)) if !sources.is_empty() => {
                    for s in sources {
                        add_edge(&mut edges, (s, i));
                        mappings.entry((s, i)).or_default().push(Mapping {
                            target_var: var.clone(),
                            source_var: source_var.clone(),
                            parser: parser.clone(),
                        });
                    }
                }
                _ => {
                    nodes[i].preserved.insert(var.clone(), v.clone());
                }
            }
        }
    }
    if let Some(saved) = full.flow.flow_definition.get("edges").and_then(Value::as_array) {
        for e in saved {
            let (Some(a), Some(b)) = (e.get("source").and_then(Value::as_i64), e.get("target").and_then(Value::as_i64)) else {
                continue;
            };
            for &s in stages.get(&a).into_iter().flatten() {
                for &t in stages.get(&b).into_iter().flatten() {
                    if s != t {
                        add_edge(&mut edges, (s, t));
                    }
                }
            }
        }
    }
    Loaded { nodes, positions, edges, mappings }
}

/// `{depth.var}` text for one edge mapping, or the object form when a parser is set.
fn mapping_value(depth: i64, m: &Mapping) -> Value {
    let source = format!("{{{depth}.{}}}", m.source_var);
    match &m.parser {
        Some(p) => json!({"source": source, "parser": p}),
        None => Value::String(source),
    }
}

/// Graph to what `flows::save` takes. Edge mappings are written as `{depth.var}` using the
/// source node's longest-path depth and merged over the node's preserved mappings (an edge
/// mapping wins for the same input name). Fails on a cycle or a bad timeout.
fn to_save(
    nodes: &[StepNode],
    positions: &[(f32, f32)],
    edges: &[(usize, usize)],
    mappings: &HashMap<(usize, usize), Vec<Mapping>>,
) -> anyhow::Result<Vec<StepInput>> {
    let depth = flows::depths(nodes.len(), edges)?;
    let stuck: Vec<&str> = depth.iter().zip(nodes).filter(|(d, _)| d.is_none()).map(|(_, n)| n.name.as_str()).collect();
    if !stuck.is_empty() {
        anyhow::bail!("Connections form a cycle through: {}. Remove one before saving.", stuck.join(", "));
    }
    let mut inputs = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let mut input_mapping = n.preserved.clone();
        for &(a, b) in edges.iter().filter(|e| e.1 == i) {
            for m in mappings.get(&(a, b)).into_iter().flatten() {
                input_mapping.insert(m.target_var.clone(), mapping_value(depth[a].unwrap_or(0), m));
            }
        }
        let timeout_override = parse_timeout(&n.timeout)
            .map_err(|_| anyhow::anyhow!("Timeout of \"{}\" must be a whole number of seconds, 1 or more", n.name))?;
        let mut target_filter = n.target_filter.as_object().cloned().unwrap_or_default();
        if n.target_mode == TargetMode::Filtered {
            target_filter.insert("tags".into(), json!(split_tags(&n.tags)));
        }
        inputs.push(StepInput {
            checklist_item_id: n.item_id,
            input_mapping: Value::Object(input_mapping),
            condition: Some(n.condition.trim().to_string()).filter(|c| !c.is_empty()),
            on_failure: n.on_failure,
            timeout_override,
            target_mode: n.target_mode,
            target_filter: Value::Object(target_filter),
            ui_position: json!({"x": positions[i].0, "y": positions[i].1}),
        });
    }
    Ok(inputs)
}

/// Empty text is the item's default (None); otherwise a whole number of seconds, 1 or more.
fn parse_timeout(text: &str) -> Result<Option<i64>, ()> {
    match text.trim() {
        "" => Ok(None),
        t => t.parse::<i64>().ok().filter(|&v| v >= 1).map(Some).ok_or(()),
    }
}

/// Nodes that sit on a cycle (empty when the graph is a DAG).
fn cycle_nodes(n: usize, edges: &[(usize, usize)]) -> Vec<usize> {
    flows::depths(n, edges).map(|d| (0..n).filter(|&i| d[i].is_none()).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- state

#[derive(Default)]
struct NewMapping {
    source: String,
    target: String,
    parser: String,
}

#[derive(Default)]
pub struct State {
    flow_id: Option<i64>,
    flow: Option<Flow>,
    snarl: Snarl<StepNode>,
    /// Mappings per wire, keyed by (source node id, target node id).
    mappings: HashMap<(usize, usize), Vec<Mapping>>,
    selected_edge: Option<(usize, usize)>,
    /// Step whose title was clicked last (egui-snarl selects only on Shift+click).
    focused: Option<NodeId>,
    new_mapping: NewMapping,
    dirty: bool,
    fit: bool,
    palette: Vec<(ChecklistGroup, Vec<ItemView>)>,
    palette_generation: Option<u64>,
    /// `cx.generation` the canvas was loaded at.
    loaded_generation: u64,
    /// egui frame the screen was last drawn in; a gap means the user left and came back.
    last_frame: u64,
    /// Part of the snarl widget id; bumped on every reload so the old selection and view are dropped.
    epoch: u64,
    /// Back was pressed with unsaved edits: waiting for the user to confirm leaving.
    confirm_leave: Option<Nav>,
}

/// Whether the canvas must be reloaded, and if so whether to re-fit the view. A different flow, or
/// coming back to the screen, reloads and fits (unsaved edits are dropped, as on opening in
/// React). A generation change reloads only when nothing is unsaved, keeping the view.
fn reload_decision(loaded: Option<i64>, wanted: i64, reentered: bool, generation_changed: bool, dirty: bool) -> Option<bool> {
    if loaded != Some(wanted) || reentered {
        Some(true)
    } else if generation_changed && !dirty {
        Some(false)
    } else {
        None
    }
}

impl State {
    /// Loads the flow from the database. Node ids are renumbered, and egui-snarl offers no way to
    /// clear its stored selection, so every reload starts a fresh snarl state (new epoch): no stale
    /// selection can point at another step, at the cost of pan/zoom (snarl frames the nodes itself).
    /// `fit` additionally asks for our own fit-to-view on the first frame.
    fn reload(&mut self, cx: &mut AppCtx, id: i64, fit: bool) {
        self.flow_id = Some(id);
        self.loaded_generation = cx.generation;
        self.epoch += 1;
        self.selected_edge = None;
        self.focused = None;
        self.dirty = false;
        self.snarl = Snarl::new();
        self.mappings.clear();
        self.flow = None;
        let Some(full) = cx.report(flows::get(&cx.conn, id)) else { return };
        let loaded = load(&full);
        let ids: Vec<NodeId> = loaded
            .nodes
            .into_iter()
            .zip(&loaded.positions)
            .map(|(n, &(x, y))| self.snarl.insert_node(egui::pos2(x, y), n))
            .collect();
        for &(a, b) in &loaded.edges {
            self.snarl.connect(OutPinId { node: ids[a], output: 0 }, InPinId { node: ids[b], input: 0 });
        }
        self.mappings = loaded.mappings.into_iter().map(|((a, b), v)| ((ids[a].0, ids[b].0), v)).collect();
        self.flow = Some(full.flow);
        self.fit = fit;
    }

    /// Wires as (source, target) node ids, in a stable order.
    fn wires(&self) -> Vec<(NodeId, NodeId)> {
        let mut w: Vec<(NodeId, NodeId)> = self.snarl.wires().map(|(o, i)| (o.node, i.node)).collect();
        w.sort();
        w
    }

    /// Node id to position in slab order, the index `flows::save` and `flows::depths` use.
    fn index(&self) -> HashMap<usize, usize> {
        self.snarl.nodes_pos_ids().enumerate().map(|(i, (id, ..))| (id.0, i)).collect()
    }

    /// Canvas to `flows::save` arguments (node order = slab order).
    fn snapshot(&self) -> anyhow::Result<(Vec<StepInput>, Edges)> {
        let index = self.index();
        let nodes: Vec<StepNode> = self.snarl.nodes_pos_ids().map(|(_, _, n)| n.clone()).collect();
        let positions: Vec<(f32, f32)> = self.snarl.nodes_pos_ids().map(|(_, p, _)| (p.x, p.y)).collect();
        let edges: Vec<(usize, usize)> = self.wires().iter().map(|(a, b)| (index[&a.0], index[&b.0])).collect();
        let mappings = self
            .mappings
            .iter()
            .filter_map(|(&(a, b), v)| Some(((*index.get(&a)?, *index.get(&b)?), v.clone())))
            .collect();
        Ok((to_save(&nodes, &positions, &edges, &mappings)?, edges))
    }

    /// Saves the canvas and reloads it. False when nothing was saved.
    fn save(&mut self, cx: &mut AppCtx) -> bool {
        let Some(id) = self.flow_id else { return false };
        let Some((steps, edges)) = cx.report(self.snapshot()) else { return false };
        let saved = flows::save(&mut cx.conn, id, &steps, &edges);
        if cx.report(saved).is_none() {
            return false;
        }
        cx.info("Flow saved");
        self.reload(cx, id, false);
        true
    }

    /// Palette "+": flush unsaved edits, append the step below the others, save.
    fn add_step(&mut self, cx: &mut AppCtx, item: &ItemView) {
        if self.dirty && !self.save(cx) {
            return;
        }
        let bottom = self.snarl.nodes_pos_ids().map(|(_, p, _)| p.y).fold(AUTO_Y - AUTO_STEP_Y, f32::max);
        let node = StepNode {
            item_id: item.item.id,
            name: item.item.name.clone(),
            command: item.item.command_template.clone(),
            outputs: output_names(&item.item.output_regex),
            inputs: placeholders(&item.item.command_template),
            target_mode: TargetMode::Inherit,
            tags: String::new(),
            target_filter: json!({}),
            on_failure: OnFailure::Stop,
            condition: String::new(),
            timeout: String::new(),
            preserved: Map::new(),
        };
        self.snarl.insert_node(egui::pos2(AUTO_X, bottom + AUTO_STEP_Y), node);
        // Unsaved until `save` succeeds, so a failed save leaves the dot on.
        self.dirty = true;
        self.save(cx);
    }

    /// Removes nodes with their wires and mappings; returns (nodes, connections) removed.
    fn delete_nodes(&mut self, ids: &[NodeId]) -> (usize, usize) {
        let wires = self.wires().into_iter().filter(|(a, b)| ids.contains(a) || ids.contains(b)).count();
        let gone = |k: &(usize, usize)| ids.iter().any(|n| n.0 == k.0 || n.0 == k.1);
        self.mappings.retain(|k, _| !gone(k));
        if self.selected_edge.is_some_and(|k| gone(&k)) {
            self.selected_edge = None;
        }
        if self.focused.is_some_and(|n| ids.contains(&n)) {
            self.focused = None;
        }
        let mut removed = 0;
        for &id in ids {
            if self.snarl.get_node(id).is_some() {
                self.snarl.remove_node(id);
                removed += 1;
            }
        }
        self.dirty = true;
        (removed, wires)
    }

    fn delete_wire(&mut self, a: NodeId, b: NodeId) {
        self.snarl.disconnect(OutPinId { node: a, output: 0 }, InPinId { node: b, input: 0 });
        self.mappings.remove(&(a.0, b.0));
        if self.selected_edge == Some((a.0, b.0)) {
            self.selected_edge = None;
        }
        self.dirty = true;
    }
}

// ---------------------------------------------------------------- viewer

struct Viewer<'a> {
    mappings: &'a mut HashMap<(usize, usize), Vec<Mapping>>,
    dirty: &'a mut bool,
    fit: &'a mut bool,
    focused: &'a mut Option<NodeId>,
    canvas: egui::Rect,
}

impl SnarlViewer<StepNode> for Viewer<'_> {
    fn title(&mut self, node: &StepNode) -> String {
        node.name.clone()
    }

    fn show_header(&mut self, node: NodeId, _: &[InPin], _: &[OutPin], ui: &mut egui::Ui, snarl: &mut Snarl<StepNode>) {
        ui.set_min_width(NODE_WIDTH - 40.0);
        let n = &snarl[node];
        ui.vertical(|ui| {
            let title = ui.add(egui::Label::new(egui::RichText::new(&n.name).strong()).sense(egui::Sense::click()));
            if title.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Edit this step").clicked() {
                *self.focused = Some(node);
            }
            if n.target_mode != TargetMode::Inherit {
                ui.small(egui::RichText::new(format!("targets: {}", n.target_mode)).color(egui::Color32::from_rgb(168, 130, 255)));
            }
        });
    }

    fn inputs(&mut self, _: &StepNode) -> usize {
        1
    }

    fn outputs(&mut self, _: &StepNode) -> usize {
        1
    }

    fn show_input(&mut self, _: &InPin, _: &mut egui::Ui, _: &mut Snarl<StepNode>) -> impl egui_snarl::ui::SnarlPin + 'static {
        PinInfo::circle()
    }

    fn show_output(&mut self, _: &OutPin, _: &mut egui::Ui, _: &mut Snarl<StepNode>) -> impl egui_snarl::ui::SnarlPin + 'static {
        PinInfo::circle()
    }

    fn has_body(&mut self, _: &StepNode) -> bool {
        true
    }

    fn show_body(&mut self, node: NodeId, _: &[InPin], _: &[OutPin], ui: &mut egui::Ui, snarl: &mut Snarl<StepNode>) {
        ui.set_max_width(NODE_WIDTH);
        ui.add(egui::Label::new(egui::RichText::new(preview(&snarl[node].command)).monospace().small().weak()).wrap());
    }

    fn connect(&mut self, from: &OutPin, to: &InPin, snarl: &mut Snarl<StepNode>) {
        if from.id.node == to.id.node {
            return;
        }
        if snarl.connect(from.id, to.id) {
            self.mappings.entry((from.id.node.0, to.id.node.0)).or_default();
            *self.dirty = true;
        }
    }

    fn disconnect(&mut self, from: &OutPin, to: &InPin, snarl: &mut Snarl<StepNode>) {
        snarl.disconnect(from.id, to.id);
        self.mappings.remove(&(from.id.node.0, to.id.node.0));
        *self.dirty = true;
    }

    fn drop_outputs(&mut self, pin: &OutPin, snarl: &mut Snarl<StepNode>) {
        snarl.drop_outputs(pin.id);
        self.mappings.retain(|k, _| k.0 != pin.id.node.0);
        *self.dirty = true;
    }

    fn drop_inputs(&mut self, pin: &InPin, snarl: &mut Snarl<StepNode>) {
        snarl.drop_inputs(pin.id);
        self.mappings.retain(|k, _| k.1 != pin.id.node.0);
        *self.dirty = true;
    }

    /// Fit-to-view: when requested, frames every node in the canvas.
    fn current_transform(&mut self, to_global: &mut egui::emath::TSTransform, snarl: &mut Snarl<StepNode>) {
        if !std::mem::take(self.fit) {
            return;
        }
        let mut bb = egui::Rect::NOTHING;
        for (_, pos, _) in snarl.nodes_pos_ids() {
            bb.extend_with(pos);
            bb.extend_with(pos + egui::vec2(NODE_WIDTH + 30.0, 110.0));
        }
        if !bb.is_finite() || !self.canvas.is_finite() {
            return;
        }
        let bb = bb.expand(30.0);
        let scaling = (self.canvas.size() / bb.size()).min_elem().clamp(0.2, 1.0);
        *to_global = egui::emath::TSTransform {
            scaling,
            translation: self.canvas.center().to_vec2() - bb.center().to_vec2() * scaling,
        };
    }
}

// ---------------------------------------------------------------- screen

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::FlowEdit(id) = cx.nav else { return };
    let frame = ui.ctx().cumulative_frame_nr();
    let reentered = frame > st.last_frame + 1;
    st.last_frame = frame;
    if let Some(fit) = reload_decision(st.flow_id, id, reentered, st.loaded_generation != cx.generation, st.dirty) {
        st.reload(cx, id, fit);
        if fit {
            st.palette_generation = None;
        }
    }
    if st.palette_generation != Some(cx.generation) {
        if let Some(groups) = cx.report(checklists::list_groups(&cx.conn, None)) {
            st.palette = groups
                .into_iter()
                .filter(|(g, _)| !g.is_trashed)
                .map(|(g, items)| (g, items.into_iter().filter(|i| !i.item.is_trashed).collect()))
                .collect();
        }
        st.palette_generation = Some(cx.generation);
    }

    let Some(flow) = st.flow.clone() else {
        ui.horizontal(|ui| {
            if ui.button("< Back").clicked() {
                cx.nav = Nav::Library;
            }
            if ui.button("Retry").clicked() {
                st.reload(cx, id, true);
            }
        });
        ui.label("The flow could not be loaded.");
        return;
    };
    if !is_editable(&flow) {
        ui.heading(&flow.name);
        ui.label("Only library flow templates can be edited. Project flows are run from the flow viewer.");
        if ui.button("< Back").clicked() {
            cx.nav = back_target(&flow);
        }
        return;
    }

    let snarl_id = egui::Id::unique((SNARL_ID, st.epoch));
    let selected = get_selected_nodes(snarl_id, ui.ctx());
    let cycle = cycle_nodes(st.snarl.nodes().count(), &st_edges_by_index(st));

    palette_panel(st, cx, ui);
    side_panel(st, cx, ui, &selected);

    // Toolbar and canvas.
    let mut do_save = false;
    let mut do_refresh = false;
    ui.horizontal(|ui| {
        if ui.button("< Back").clicked() {
            if st.dirty {
                st.confirm_leave = Some(back_target(&flow));
            } else {
                cx.nav = back_target(&flow);
            }
        }
        ui.heading(&flow.name);
        if st.dirty {
            ui.colored_label(egui::Color32::YELLOW, "\u{25CF}").on_hover_text("Unsaved changes");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            do_save = ui.add_enabled(cycle.is_empty(), egui::Button::new("Save Flow")).clicked();
            if !selected.is_empty() && ui.button(format!("Delete ({})", selected.len())).on_hover_text("Delete selected steps").clicked() {
                let (nodes, wires) = st.delete_nodes(&selected);
                cx.info(format!("Deleted {nodes} steps and {wires} connections"));
            }
            if ui.button("Fit").on_hover_text("Fit all steps in view").clicked() {
                st.fit = true;
            }
            do_refresh = ui.button("Refresh").on_hover_text("Reload from the database, discarding edits").clicked();
        });
    });
    if !cycle.is_empty() {
        ui.colored_label(ui.visuals().error_fg_color, "The connections form a cycle. Remove one before saving.");
    }
    if do_save {
        st.save(cx);
    }
    if do_refresh {
        st.reload(cx, id, true);
    }
    if let Some(target) = st.confirm_leave.clone() {
        match widgets::confirm(ui.ctx(), "flow_editor_leave", "Unsaved changes will be lost. Leave anyway?") {
            Some(true) => {
                st.confirm_leave = None;
                cx.nav = target;
            }
            Some(false) => st.confirm_leave = None,
            None => {}
        }
    }

    let delete_key = ui.ctx().input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)) && !ui.ctx().egui_wants_keyboard_input();
    if delete_key && !selected.is_empty() {
        let (nodes, wires) = st.delete_nodes(&selected);
        cx.info(format!("Deleted {nodes} steps and {wires} connections"));
    }

    let before: Vec<(usize, egui::Pos2)> = st.snarl.nodes_pos_ids().map(|(i, p, _)| (i.0, p)).collect();
    let canvas = ui.available_rect_before_wrap();
    let mut viewer = Viewer { mappings: &mut st.mappings, dirty: &mut st.dirty, fit: &mut st.fit, focused: &mut st.focused, canvas };
    SnarlWidget::new().id(snarl_id).style(SnarlStyle::new()).show(&mut st.snarl, &mut viewer, ui);
    let after: Vec<(usize, egui::Pos2)> = st.snarl.nodes_pos_ids().map(|(i, p, _)| (i.0, p)).collect();
    if before != after {
        st.dirty = true;
    }
}

/// Wires as plain index pairs (slab order), the shape `flows::depths` takes.
fn st_edges_by_index(st: &State) -> Vec<(usize, usize)> {
    let index = st.index();
    st.wires().iter().map(|(a, b)| (index[&a.0], index[&b.0])).collect()
}

fn palette_panel(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let mut add: Option<ItemView> = None;
    egui::Panel::left("flow_editor_palette").default_size(280.0).show(ui, |ui| {
        ui.heading("Add Steps");
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (group, items) in &st.palette {
                egui::CollapsingHeader::new(&group.name).id_salt(("palette_group", group.id)).show(ui, |ui| {
                    for it in items {
                        ui.horizontal(|ui| {
                            if ui.small_button("+").on_hover_text("Add to flow").clicked() {
                                add = Some(it.clone());
                            }
                            ui.label(&it.item.name);
                        });
                    }
                    if items.is_empty() {
                        ui.weak("No items");
                    }
                });
            }
            if st.palette.is_empty() {
                ui.weak("No checklist templates found.");
            }
        });
    });
    if let Some(item) = add {
        st.add_step(cx, &item);
    }
}

fn node_title(st: &State, id: NodeId) -> String {
    st.snarl.get_node(id).map_or_else(|| "?".into(), |n| format!("{} (#{})", n.name, id.0))
}

fn side_panel(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, selected: &[NodeId]) {
    egui::Panel::right("flow_editor_side").default_size(330.0).show(ui, |ui| {
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(one) = panel_node(selected, st.focused)
                && let Some(n) = st.snarl.get_node_mut(one)
            {
                if node_form(ui, n) {
                    st.dirty = true;
                }
                ui.separator();
            } else {
                ui.weak("Click a step's title to edit it. Shift+click or Shift+drag selects several.");
                ui.separator();
            }
            connections(st, cx, ui);
        });
    });
}

/// The step the side form edits: the one snarl selection, else the step whose title was clicked.
fn panel_node(selected: &[NodeId], focused: Option<NodeId>) -> Option<NodeId> {
    match selected {
        [one] => Some(*one),
        [] => focused,
        _ => None,
    }
}

/// The step properties form. True when something changed.
fn node_form(ui: &mut egui::Ui, n: &mut StepNode) -> bool {
    let mut changed = false;
    ui.heading("Step Properties");
    ui.label(egui::RichText::new(&n.name).weak());
    egui::Grid::new("node_form").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        ui.label("Target Mode");
        egui::ComboBox::from_id_salt("target_mode").selected_text(target_mode_label(n.target_mode)).show_ui(ui, |ui| {
            for &m in TargetMode::ALL {
                changed |= ui.selectable_value(&mut n.target_mode, m, target_mode_label(m)).changed();
            }
        });
        ui.end_row();
        if n.target_mode == TargetMode::Filtered {
            ui.label("Filter Tags");
            changed |= ui.add(egui::TextEdit::singleline(&mut n.tags).hint_text("e.g. web, linux").font(egui::TextStyle::Monospace)).changed();
            ui.end_row();
        }
        ui.label("On Failure");
        egui::ComboBox::from_id_salt("on_failure").selected_text(on_failure_label(n.on_failure)).show_ui(ui, |ui| {
            for &m in OnFailure::ALL {
                changed |= ui.selectable_value(&mut n.on_failure, m, on_failure_label(m)).changed();
            }
        });
        ui.end_row();
        ui.label("Condition");
        changed |= ui
            .add(egui::TextEdit::singleline(&mut n.condition).hint_text("e.g. \"{var}\" == \"x\"").font(egui::TextStyle::Monospace))
            .changed();
        ui.end_row();
        ui.label("Timeout (s)");
        changed |= ui.add(egui::TextEdit::singleline(&mut n.timeout).hint_text("Default").desired_width(80.0)).changed();
        ui.end_row();
    });
    if parse_timeout(&n.timeout).is_err() {
        ui.colored_label(ui.visuals().error_fg_color, "Timeout must be a whole number of seconds, 1 or more");
    }
    changed
}

fn target_mode_label(m: TargetMode) -> &'static str {
    match m {
        TargetMode::Inherit => "Inherit (from flow)",
        TargetMode::Single => "Single Host",
        TargetMode::All => "All Project Hosts",
        TargetMode::Filtered => "Filtered by Tags",
    }
}

fn on_failure_label(m: OnFailure) -> &'static str {
    match m {
        OnFailure::Stop => "Stop",
        OnFailure::Continue => "Continue",
        OnFailure::SkipRemaining => "Skip Remaining",
    }
}

/// The wire list with the mapping editor of the selected wire.
fn connections(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let wires = st.wires();
    ui.heading(format!("Connections ({})", wires.len()));
    ui.weak("Select a connection to edit its variable mappings.");
    if st.selected_edge.is_some_and(|k| !wires.iter().any(|(a, b)| (a.0, b.0) == k)) {
        st.selected_edge = None;
    }
    let mut remove: Option<(NodeId, NodeId)> = None;
    for &(a, b) in &wires {
        ui.horizontal(|ui| {
            let sel = st.selected_edge == Some((a.0, b.0));
            let count = st.mappings.get(&(a.0, b.0)).map_or(0, Vec::len);
            let label = format!("{}  \u{2192}  {}  [{count}]", node_title(st, a), node_title(st, b));
            if ui.selectable_label(sel, label).clicked() {
                st.selected_edge = if sel { None } else { Some((a.0, b.0)) };
            }
            if ui.small_button("\u{1F5D1}").on_hover_text("Delete connection").clicked() {
                remove = Some((a, b));
            }
        });
    }
    if let Some((a, b)) = remove {
        st.delete_wire(a, b);
    }
    if wires.is_empty() {
        ui.weak("No connections");
    }
    if let Some(key) = st.selected_edge {
        ui.separator();
        edge_editor(st, cx, ui, key);
    }
}

fn edge_editor(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, key: (usize, usize)) {
    let (src, dst) = (NodeId(key.0), NodeId(key.1));
    let (Some(s), Some(t)) = (st.snarl.get_node(src).cloned(), st.snarl.get_node(dst).cloned()) else { return };
    ui.heading("Variable Mapping");
    ui.label(format!("{} \u{2192} {}", node_title(st, src), node_title(st, dst)));

    ui.label(egui::RichText::new("Source outputs (click to copy)").strong());
    ui.horizontal_wrapped(|ui| {
        for o in &s.outputs {
            if ui.add(egui::Button::new(egui::RichText::new(o).color(egui::Color32::LIGHT_GREEN)).small()).clicked() {
                ui.ctx().copy_text(o.clone());
                cx.info(format!("Copied: {o}"));
            }
        }
    });
    ui.label(egui::RichText::new("Target inputs").strong());
    ui.horizontal_wrapped(|ui| {
        for i in &t.inputs {
            ui.colored_label(egui::Color32::LIGHT_BLUE, i);
        }
        if t.inputs.is_empty() {
            ui.weak("none");
        }
    });

    ui.label(egui::RichText::new("Current mappings").strong());
    let mut remove: Option<usize> = None;
    let list = st.mappings.entry(key).or_default();
    for (i, m) in list.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.colored_label(egui::Color32::LIGHT_GREEN, &m.source_var);
            ui.label("\u{2192}");
            ui.colored_label(egui::Color32::LIGHT_BLUE, &m.target_var);
            if ui.small_button("\u{1F5D1}").on_hover_text("Remove mapping").clicked() {
                remove = Some(i);
            }
        });
        if let Some(p) = &m.parser {
            ui.label(egui::RichText::new(format!("Parser: {p}")).monospace().small().color(egui::Color32::YELLOW));
        }
    }
    if list.is_empty() {
        ui.weak("No mappings");
    }
    if let Some(i) = remove {
        list.remove(i);
        st.dirty = true;
    }

    ui.separator();
    ui.label(egui::RichText::new("Add mapping").strong());
    let nm = &mut st.new_mapping;
    ui.horizontal(|ui| {
        combo(ui, "new_source", &mut nm.source, &s.outputs, "Source output");
        ui.label("\u{2192}");
        combo(ui, "new_target", &mut nm.target, &t.inputs, "Target input");
    });
    ui.add(
        egui::TextEdit::singleline(&mut nm.parser)
            .hint_text("Parser regex (optional) e.g. \\d+\\.\\d+\\.\\d+\\.\\d+")
            .font(egui::TextStyle::Monospace)
            .desired_width(f32::INFINITY),
    );
    ui.weak("Extract/transform output before passing to input");
    if ui.button("Add Mapping").clicked() && !nm.source.is_empty() && !nm.target.is_empty() {
        let parser = nm.parser.trim().to_string();
        if !parser.is_empty()
            && let Err(e) = Regex::new(&parser)
        {
            cx.toasts.push(format!("Parser regex is invalid: {e}"));
            return;
        }
        let m = Mapping { target_var: nm.target.clone(), source_var: nm.source.clone(), parser: Some(parser).filter(|p| !p.is_empty()) };
        set_mapping(st.mappings.entry(key).or_default(), m);
        st.new_mapping = NewMapping::default();
        st.dirty = true;
    }
}

/// Adds a mapping; an existing one for the same target input is replaced.
fn set_mapping(list: &mut Vec<Mapping>, m: Mapping) {
    match list.iter_mut().find(|x| x.target_var == m.target_var) {
        Some(x) => *x = m,
        None => list.push(m),
    }
}

fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, options: &[String], placeholder: &str) {
    let text = if value.is_empty() { placeholder } else { value.as_str() };
    egui::ComboBox::from_id_salt(id).selected_text(text).width(110.0).show_ui(ui, |ui| {
        for o in options {
            ui.selectable_value(value, o.clone(), o);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, params};

    #[test]
    fn side_panel_edits_the_single_selected_or_the_clicked_step() {
        // egui-snarl selects only on Shift+click; a plain click on a title focuses the step.
        let (a, b) = (NodeId(1), NodeId(2));
        assert_eq!(panel_node(&[a], Some(b)), Some(a), "a snarl selection wins");
        assert_eq!(panel_node(&[], Some(b)), Some(b), "else the clicked title");
        assert_eq!(panel_node(&[a, b], Some(b)), None, "several selected: no single form");
        assert_eq!(panel_node(&[], None), None);
    }

    fn item(c: &Connection, project: Option<i64>, name: &str, command: &str, regex: &str) -> i64 {
        c.execute("INSERT INTO checklist_groups (project_id, name, is_template) VALUES (?1, 'G', ?2)", params![project, project.is_none()]).unwrap();
        let g = c.last_insert_rowid();
        c.execute(
            "INSERT INTO checklist_items (group_id, name, command_template, output_regex) VALUES (?1, ?2, ?3, ?4)",
            params![g, name, command, regex],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// Creates a flow with the given steps (`order_index`, `input_mapping`, `ui_position` as written).
    fn flow_with(c: &Connection, project: Option<i64>, steps: Value) -> i64 {
        flows::create(c, project, &json!({"name": "F", "steps": steps})).unwrap()
    }

    fn node(name: &str) -> StepNode {
        StepNode {
            item_id: 1,
            name: name.into(),
            command: String::new(),
            outputs: vec!["stdout".into()],
            inputs: vec![],
            target_mode: TargetMode::Inherit,
            tags: String::new(),
            target_filter: json!({}),
            on_failure: OnFailure::Stop,
            condition: String::new(),
            timeout: String::new(),
            preserved: Map::new(),
        }
    }

    fn mapping(t: &str, s: &str, p: Option<&str>) -> Mapping {
        Mapping { target_var: t.into(), source_var: s.into(), parser: p.map(String::from) }
    }

    #[test]
    fn reload_decision_rules() {
        // Same flow, nothing new: keep the canvas.
        assert_eq!(reload_decision(Some(1), 1, false, false, true), None);
        // First open, another flow, or coming back to the screen: reload and fit, even when dirty.
        assert_eq!(reload_decision(None, 1, false, false, false), Some(true));
        assert_eq!(reload_decision(Some(2), 1, false, false, false), Some(true));
        assert_eq!(reload_decision(Some(1), 1, true, false, true), Some(true));
        // Data changed elsewhere: reload without re-fitting, only when nothing is unsaved.
        assert_eq!(reload_decision(Some(1), 1, false, true, false), Some(false));
        assert_eq!(reload_decision(Some(1), 1, false, true, true), None);
    }

    #[test]
    fn open_template_only() {
        let c = rustabars::db::open_memory().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        let tmpl = flows::create(&c, None, &json!({"name": "T"})).unwrap();
        let proj = flows::create(&c, Some(1), &json!({"name": "PF"})).unwrap();
        assert!(is_editable(&flows::get(&c, tmpl).unwrap().flow));
        assert!(!is_editable(&flows::get(&c, proj).unwrap().flow));
        // Back returns to where the flow lives.
        assert_eq!(back_target(&flows::get(&c, tmpl).unwrap().flow), Nav::Library);
        assert_eq!(back_target(&flows::get(&c, proj).unwrap().flow), Nav::Project(1));
    }

    #[test]
    fn node_model_and_auto_layout() {
        let c = rustabars::db::open_memory().unwrap();
        let long = format!("nmap {{target}} {}", "x".repeat(80));
        let a = item(&c, None, "Scan", &long, r#"{"ip": "\\d+"}"#);
        let b = item(&c, None, "Probe", "curl {url} {url} {port}", "{}");
        let d = item(&c, None, "Placed", "id", "{}");
        let id = flow_with(
            &c,
            None,
            json!([
                {"checklist_item_id": a, "order_index": 0, "input_mapping": {}},
                {"checklist_item_id": b, "order_index": 1, "input_mapping": {}},
                {"checklist_item_id": d, "order_index": 2, "input_mapping": {}, "ui_position": {"x": 10.5, "y": -20.0}},
            ]),
        );
        let l = load(&flows::get(&c, id).unwrap());
        assert_eq!(l.nodes[0].name, "Scan");
        assert_eq!(l.nodes[0].outputs, ["stdout", "ip"]);
        assert_eq!(l.nodes[0].inputs, ["target"]);
        assert_eq!(l.nodes[1].inputs, ["url", "port"]);
        // Unpositioned nodes stack at x=250, y += 150 (placed ones do not advance y).
        assert_eq!(l.positions, vec![(250.0, 50.0), (250.0, 200.0), (10.5, -20.0)]);
        assert_eq!(preview(&long).chars().count(), PREVIEW_CHARS + 3);
        assert!(preview(&long).ends_with("..."));
        assert_eq!(preview("short"), "short");
    }

    #[test]
    fn topological_depth_and_cycle_error() {
        let nodes: Vec<StepNode> = ["a", "b", "c", "d"].iter().map(|n| node(n)).collect();
        let pos = vec![(0.0, 0.0); 4];
        let none = HashMap::new();
        // a -> b -> c and a -> c: c is at depth 2 (longest path). d is free: depth 0.
        let steps = to_save(&nodes, &pos, &[(0, 1), (1, 2), (0, 2)], &none).unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(flows::depths(4, &[(0, 1), (1, 2), (0, 2)]).unwrap(), vec![Some(0), Some(1), Some(2), Some(0)]);
        // b <-> c cycle: error naming the nodes, and cycle_nodes finds them.
        let err = to_save(&nodes, &pos, &[(0, 1), (1, 2), (2, 1)], &none).unwrap_err().to_string();
        assert!(err.contains("cycle") && err.contains('b') && err.contains('c') && !err.contains("a,"), "{err}");
        assert_eq!(cycle_nodes(4, &[(0, 1), (1, 2), (2, 1)]), vec![1, 2]);
        assert!(cycle_nodes(4, &[(0, 1)]).is_empty());
    }

    #[test]
    fn load_edges_and_keep_mappings() {
        let c = rustabars::db::open_memory().unwrap();
        let a = item(&c, None, "A", "a", "{}");
        let b = item(&c, None, "B", "b {x}", "{}");
        let d = item(&c, None, "D", "d {x} {y} {z} {w}", "{}");
        let id = flow_with(
            &c,
            None,
            json!([
                {"checklist_item_id": a, "order_index": 0, "input_mapping": {}},
                {"checklist_item_id": b, "order_index": 1, "input_mapping": {}},
                {"checklist_item_id": d, "order_index": 2, "input_mapping": {
                    "x": "{1.ip}",
                    "y": {"source": "{0.out}", "parser": "\\d+"},
                    "z": "{Item Name.key}",
                    "w": "{1.a} and {0.b}",
                    "lit": "literal",
                    "gone": "{7.nobody}",
                }},
            ]),
        );
        let l = load(&flows::get(&c, id).unwrap());
        assert_eq!(l.edges, vec![(1, 2), (0, 2)]);
        assert_eq!(l.mappings[&(1, 2)], vec![mapping("x", "ip", None)]);
        assert_eq!(l.mappings[&(0, 2)], vec![mapping("y", "out", Some("\\d+"))]);
        let kept = &l.nodes[2].preserved;
        assert_eq!(kept.len(), 4);
        assert_eq!(kept["z"], json!("{Item Name.key}"));
        assert_eq!(kept["w"], json!("{1.a} and {0.b}"));
        assert_eq!(kept["lit"], json!("literal"));
        assert_eq!(kept["gone"], json!("{7.nobody}"));
    }

    #[test]
    fn load_stage_edges_from_flow_definition_expand() {
        let c = rustabars::db::open_memory().unwrap();
        let a = item(&c, None, "A", "a", "{}");
        let b = item(&c, None, "B", "b", "{}");
        let d = item(&c, None, "D", "d", "{}");
        let id = flow_with(
            &c,
            None,
            json!([
                {"checklist_item_id": a, "order_index": 0, "input_mapping": {}},
                {"checklist_item_id": b, "order_index": 0, "input_mapping": {}},
                {"checklist_item_id": d, "order_index": 1, "input_mapping": {}},
            ]),
        );
        flows::update(&c, id, &json!({"flow_definition": {"edges": [{"source": 0, "target": 1}, {"source": 5, "target": 1}]}})).unwrap();
        let l = load(&flows::get(&c, id).unwrap());
        assert_eq!(l.edges, vec![(0, 2), (1, 2)]);
    }

    #[test]
    fn f1_save_merges_edge_and_preserved_mappings() {
        let mut nodes: Vec<StepNode> = ["a", "b", "c"].iter().map(|n| node(n)).collect();
        nodes[2].preserved.insert("keep".into(), json!("{Some Item.key}"));
        nodes[2].preserved.insert("clash".into(), json!("old"));
        let pos = vec![(1.0, 2.0); 3];
        let mut maps = HashMap::new();
        maps.insert((0, 2), vec![mapping("clash", "ip", None), mapping("p", "stdout", Some("\\d+"))]);
        maps.insert((1, 2), vec![mapping("q", "out", None)]);
        // a (depth 0) -> b (depth 1) -> c (depth 2); a -> c.
        let edges = [(0, 1), (1, 2), (0, 2)];
        let steps = to_save(&nodes, &pos, &edges, &maps).unwrap();
        let m = steps[2].input_mapping.as_object().unwrap();
        assert_eq!(m["keep"], json!("{Some Item.key}"));
        assert_eq!(m["clash"], json!("{0.ip}")); // edge mapping wins over the preserved one
        assert_eq!(m["p"], json!({"source": "{0.stdout}", "parser": "\\d+"}));
        assert_eq!(m["q"], json!("{1.out}")); // source depth, not node number
        assert_eq!(steps[2].ui_position, json!({"x": 1.0, "y": 2.0}));
        assert!(steps[0].input_mapping.as_object().unwrap().is_empty());
    }

    #[test]
    fn save_round_trip_through_flows_save() {
        let mut c = rustabars::db::open_memory().unwrap();
        let a = item(&c, None, "A", "a", r#"{"ip": "x"}"#);
        let b = item(&c, None, "B", "b {host}", "{}");
        let id = flow_with(
            &c,
            None,
            json!([
                {"checklist_item_id": a, "order_index": 0, "input_mapping": {}},
                {"checklist_item_id": b, "order_index": 1, "input_mapping": {"host": "{0.ip}", "who": "{A.ip}"}},
            ]),
        );
        let l = load(&flows::get(&c, id).unwrap());
        let steps = to_save(&l.nodes, &l.positions, &l.edges, &l.mappings).unwrap();
        flows::save(&mut c, id, &steps, &l.edges).unwrap();
        let full = flows::get(&c, id).unwrap();
        assert_eq!(full.steps[1].0.input_mapping, json!({"who": "{A.ip}", "host": "{0.ip}"}));
        assert_eq!(full.steps[1].0.order_index, 1);
        assert_eq!(full.flow.flow_definition["edges"], json!([{"source": 0, "target": 1}]));
    }

    #[test]
    fn node_panel_fields() {
        let mut n = node("a");
        n.target_mode = TargetMode::Filtered;
        n.tags = " web, ,linux ,".into();
        n.on_failure = OnFailure::SkipRemaining;
        n.condition = "  ".into();
        n.timeout = " 90 ".into();
        n.target_filter = json!({"other": 1});
        let steps = to_save(&[n.clone()], &[(0.0, 0.0)], &[], &HashMap::new()).unwrap();
        assert_eq!(steps[0].target_filter, json!({"other": 1, "tags": ["web", "linux"]}));
        assert_eq!(steps[0].on_failure, OnFailure::SkipRemaining);
        assert_eq!(steps[0].condition, None);
        assert_eq!(steps[0].timeout_override, Some(90));
        assert_eq!(steps[0].target_mode, TargetMode::Filtered);
        // Not filtered: the stored filter is left alone.
        n.target_mode = TargetMode::All;
        let steps = to_save(&[n.clone()], &[(0.0, 0.0)], &[], &HashMap::new()).unwrap();
        assert_eq!(steps[0].target_filter, json!({"other": 1}));
        // Empty timeout is the default; a bad one blocks the save.
        n.timeout = String::new();
        assert_eq!(to_save(&[n.clone()], &[(0.0, 0.0)], &[], &HashMap::new()).unwrap()[0].timeout_override, None);
        n.condition = "x == 1".into();
        n.timeout = "0".into();
        assert!(to_save(&[n.clone()], &[(0.0, 0.0)], &[], &HashMap::new()).is_err());
        n.timeout = "abc".into();
        assert!(to_save(&[n], &[(0.0, 0.0)], &[], &HashMap::new()).is_err());
    }

    #[test]
    fn edge_mapping_panel() {
        let mut list = vec![mapping("host", "ip", None)];
        set_mapping(&mut list, mapping("port", "port", Some("\\d+")));
        set_mapping(&mut list, mapping("host", "stdout", None));
        assert_eq!(list, vec![mapping("host", "stdout", None), mapping("port", "port", Some("\\d+"))]);
        assert_eq!(output_names(&json!({"ip": "x", "stdout": "y"})), ["stdout", "ip"]);
        assert_eq!(output_names(&json!(null)), ["stdout"]);
        assert_eq!(placeholders("a {x} {y} {x} {1.z} {}"), ["x", "y"]);
        assert_eq!(parse_edge_mapping(&json!("{3.ip}")), Some((3, "ip".into(), None)));
        assert_eq!(parse_edge_mapping(&json!({"source": "{3.ip}", "parser": ""})), Some((3, "ip".into(), None)));
        assert_eq!(parse_edge_mapping(&json!({"source": "{3.ip}", "extra": 1})), None);
        assert_eq!(parse_edge_mapping(&json!("x {3.ip}")), None);
    }

    #[test]
    fn add_step_from_palette_and_delete_nodes() {
        let c = rustabars::db::open_memory().unwrap();
        let a = item(&c, None, "A", "a", "{}");
        let b = item(&c, None, "B", "b", "{}");
        let id = flow_with(
            &c,
            None,
            json!([
                {"checklist_item_id": a, "order_index": 0, "input_mapping": {}, "ui_position": {"x": 5.0, "y": 100.0}},
                {"checklist_item_id": b, "order_index": 1, "input_mapping": {"v": "{0.ip}"}, "ui_position": {"x": 5.0, "y": 300.0}},
            ]),
        );
        let l = load(&flows::get(&c, id).unwrap());
        let mut st = State::default();
        let ids: Vec<NodeId> = l.nodes.into_iter().zip(&l.positions).map(|(n, &(x, y))| st.snarl.insert_node(egui::pos2(x, y), n)).collect();
        for &(x, y) in &l.edges {
            st.snarl.connect(OutPinId { node: ids[x], output: 0 }, InPinId { node: ids[y], input: 0 });
        }
        st.mappings = l.mappings.into_iter().map(|((x, y), v)| ((ids[x].0, ids[y].0), v)).collect();
        assert_eq!(st.wires().len(), 1);
        let (nodes, wires) = st.delete_nodes(&[ids[0]]);
        assert_eq!((nodes, wires), (1, 1));
        assert!(st.mappings.is_empty() && st.wires().is_empty() && st.dirty);
        assert_eq!(st.snarl.nodes().count(), 1);
        // A new node reuses the freed slab id: no stale mapping may attach to it.
        let reused = st.snarl.insert_node(egui::pos2(0.0, 0.0), node("n"));
        assert_eq!(reused, ids[0]);
        assert!(!st.mappings.keys().any(|k| k.0 == reused.0 || k.1 == reused.0));
    }

    #[test]
    fn toolbar_actions_wire_delete_and_dirty() {
        let mut st = State::default();
        let a = st.snarl.insert_node(egui::pos2(0.0, 0.0), node("a"));
        let b = st.snarl.insert_node(egui::pos2(0.0, 0.0), node("b"));
        st.snarl.connect(OutPinId { node: a, output: 0 }, InPinId { node: b, input: 0 });
        st.mappings.insert((a.0, b.0), vec![mapping("x", "y", None)]);
        st.selected_edge = Some((a.0, b.0));
        st.delete_wire(a, b);
        assert!(st.wires().is_empty() && st.mappings.is_empty() && st.selected_edge.is_none() && st.dirty);
        let (steps, edges) = st.snapshot().unwrap();
        assert_eq!((steps.len(), edges.len()), (2, 0));
    }

    /// Runs the canvas, the node form and fit-to-view through a few headless frames.
    #[test]
    fn canvas_renders_headless_and_fit_frames_nodes() {
        let mut st = State::default();
        let a = st.snarl.insert_node(egui::pos2(-2000.0, 0.0), node("a"));
        let b = st.snarl.insert_node(egui::pos2(2000.0, 900.0), node("b"));
        st.snarl.connect(OutPinId { node: a, output: 0 }, InPinId { node: b, input: 0 });
        st.fit = true;
        let ctx = egui::Context::default();
        let mut form_changed = false;
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let canvas = ui.available_rect_before_wrap();
                let mut viewer = Viewer { mappings: &mut st.mappings, dirty: &mut st.dirty, fit: &mut st.fit, focused: &mut st.focused, canvas };
                SnarlWidget::new().id(egui::Id::unique(SNARL_ID)).show(&mut st.snarl, &mut viewer, ui);
                form_changed |= node_form(ui, &mut node("x"));
            });
            out.textures_delta.clear();
        }
        assert!(!st.fit, "the fit request is consumed");
        assert!(!form_changed);
    }
}
