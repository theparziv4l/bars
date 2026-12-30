//! Checklist group detail screen (`Nav::Group(id)`) and the task form. Owned by Task 34.
//!
//! Ports `ChecklistGroupDetail.jsx` and `ChecklistItemForm.jsx`. Beyond the React form
//! the editor also exposes description, timeout, tags, enabled and the target filter (F3).
//! The JSON-valued target filter is edited as JSON text. The stored alert patterns and
//! finding template are not editable (the features are gone), and a save leaves them as they
//! are because the patch never carries those keys.

use super::{AppCtx, Nav};
use eframe::egui::{self, Color32, RichText};
use regex::{Regex, RegexBuilder};
use rustabars::checklists::{self, ItemView};
use rustabars::model::{ChecklistGroup, ChecklistItem};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

const ACCENT: Color32 = Color32::from_rgb(96, 165, 250);

// ------------------------------------------------------------------ pure logic

static VAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_]+)\}").expect("static regex"));

/// Unique `{word}` placeholders of a command, in first-appearance order.
pub fn detect_vars(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in VAR_RE.captures_iter(cmd) {
        let name = c[1].to_string();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// `{}` for null (the DB column default), so editors always start from an object.
fn obj(v: &Value) -> Value {
    if v.is_null() { json!({}) } else { v.clone() }
}

/// Makes `v` an object (replacing anything else) and returns its map.
fn as_map(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().expect("just made an object")
}

/// `schema[key][field] = value`, starting from `{type: string}` for a new key.
pub fn update_schema(schema: &mut Value, key: &str, field: &str, value: Value) {
    let entry = as_map(schema).entry(key).or_insert_with(|| json!({"type": "string"}));
    as_map(entry).insert(field.to_string(), value);
}

/// Whether the pattern is a `cmd:` command, and its text without the marker.
pub fn split_pattern(raw: &str) -> (bool, &str) {
    match raw.strip_prefix("cmd:") {
        Some(rest) => (true, rest),
        None => (false, raw),
    }
}

pub fn join_pattern(is_cmd: bool, text: &str) -> String {
    if is_cmd { format!("cmd:{text}") } else { text.to_string() }
}

/// Adds an empty pattern; an existing key is reset in place. A blank key is ignored.
pub fn add_pattern(patterns: &mut Vec<(String, String)>, key: &str) {
    if key.trim().is_empty() {
        return;
    }
    match patterns.iter_mut().find(|(k, _)| k == key) {
        Some((_, p)) => p.clear(),
        None => patterns.push((key.to_string(), String::new())),
    }
}

/// Drops a pattern together with its variable mapping entry.
pub fn remove_pattern(patterns: &mut Vec<(String, String)>, policy: &mut Value, key: &str) {
    patterns.retain(|(k, _)| k != key);
    if let Some(m) = policy.get_mut("variable_mapping").and_then(Value::as_object_mut) {
        m.shift_remove(key);
    }
}

/// Maps an output key to a project variable name; an empty name removes the entry.
pub fn set_mapping(policy: &mut Value, key: &str, var_name: &str) {
    let mapping = as_map(as_map(policy).entry("variable_mapping").or_insert_with(|| json!({})));
    if var_name.is_empty() {
        mapping.shift_remove(key);
    } else {
        mapping.insert(key.to_string(), json!(var_name));
    }
}

fn mapping_of<'a>(policy: &'a Value, key: &str) -> &'a str {
    policy.get("variable_mapping").and_then(|m| m.get(key)).and_then(Value::as_str).unwrap_or("")
}

/// Runs every pattern over `sample` (case-insensitive, multi-line, like the backend).
/// Result: `{key: [matches]}` with group 1 when the pattern has groups, else the whole
/// match; keys without a match are left out; `cmd:` patterns get a notice. The first
/// invalid pattern turns the whole result into `{"error": message}`. `None` for an empty sample.
pub fn run_tester(patterns: &[(String, String)], sample: &str) -> Option<Value> {
    if sample.is_empty() {
        return None;
    }
    let mut out = Map::new();
    for (key, raw) in patterns {
        if raw.starts_with("cmd:") {
            out.insert(key.clone(), json!("[Command testing requires running the command]"));
            continue;
        }
        let re = match RegexBuilder::new(raw).case_insensitive(true).multi_line(true).build() {
            Ok(re) => re,
            Err(e) => return Some(json!({"error": e.to_string()})),
        };
        let hits: Vec<Value> = re
            .captures_iter(sample)
            .map(|c| {
                let m = if c.len() > 1 { c.get(1) } else { c.get(0) };
                json!(m.map_or("", |m| m.as_str()))
            })
            .collect();
        if !hits.is_empty() {
            out.insert(key.clone(), Value::Array(hits));
        }
    }
    Some(Value::Object(out))
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(&obj(v)).unwrap_or_else(|_| "{}".into())
}

/// Parses a JSON-object text field; blank means `{}`.
fn parse_obj(label: &str, text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(_) => Err(format!("{label} must be a JSON object")),
        Err(e) => Err(format!("{label}: invalid JSON ({e})")),
    }
}

/// Editable copy of a checklist item (the task form).
pub struct Form {
    /// `None` for a new task.
    pub item_id: Option<i64>,
    pub name: String,
    pub command_template: String,
    pub description: String,
    /// Blank means "use global default_timeout" (stored as 0).
    pub timeout: String,
    /// Comma separated.
    pub tags: String,
    pub enabled: bool,
    /// Key to raw pattern (with the `cmd:` marker for commands), in file order.
    pub output_regex: Vec<(String, String)>,
    pub variables: Value,
    pub input_definitions: Value,
    pub storage_policy: Value,
    pub parameter_schema: Value,
    /// JSON text.
    pub target_filter: String,
    pub test_sample: String,
    pub test_result: Option<Value>,
    /// `Some` while the "Add Pattern" key prompt is open.
    pub new_key: Option<String>,
    pub error: Option<String>,
}

impl Form {
    pub fn new() -> Self {
        Self {
            item_id: None,
            name: String::new(),
            command_template: String::new(),
            description: String::new(),
            timeout: String::new(),
            tags: String::new(),
            enabled: true,
            output_regex: Vec::new(),
            variables: json!({}),
            input_definitions: json!({}),
            storage_policy: json!({}),
            parameter_schema: json!({}),
            target_filter: "{}".into(),
            test_sample: String::new(),
            test_result: None,
            new_key: None,
            error: None,
        }
    }

    pub fn from_item(i: &ChecklistItem) -> Self {
        let tags: Vec<&str> = i.tags.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let output_regex = i
            .output_regex
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect())
            .unwrap_or_default();
        Self {
            item_id: Some(i.id),
            name: i.name.clone(),
            command_template: i.command_template.clone(),
            description: i.description.clone().unwrap_or_default(),
            timeout: if i.timeout > 0 { i.timeout.to_string() } else { String::new() },
            tags: tags.join(", "),
            enabled: i.enabled,
            output_regex,
            variables: obj(&i.variables),
            input_definitions: obj(&i.input_definitions),
            storage_policy: obj(&i.storage_policy),
            parameter_schema: obj(&i.parameter_schema),
            target_filter: pretty(&i.target_filter),
            ..Self::new()
        }
    }

    /// The full field set for `create_item` / `update_item`, or a message for the user.
    pub fn to_patch(&self) -> Result<Value, String> {
        if self.name.trim().is_empty() {
            return Err("Task name is required".into());
        }
        if self.command_template.trim().is_empty() {
            return Err("Command template is required".into());
        }
        let target_filter = parse_obj("target_filter", &self.target_filter)?;
        let timeout = parse_item_timeout(&self.timeout)?;
        let output_regex: Map<String, Value> = self.output_regex.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        let tags: Vec<&str> = self.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
        let description = if self.description.trim().is_empty() { Value::Null } else { json!(self.description) };
        Ok(json!({
            "name": self.name,
            "command_template": self.command_template,
            "description": description,
            "timeout": timeout,
            "tags": tags,
            "enabled": self.enabled,
            "output_regex": output_regex,
            "variables": self.variables,
            "input_definitions": self.input_definitions,
            "storage_policy": self.storage_policy,
            "parameter_schema": self.parameter_schema,
            "target_filter": target_filter,
        }))
    }
}

fn parse_item_timeout(text: &str) -> Result<i64, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|t| *t >= 1)
        .ok_or_else(|| "Timeout must be blank (global default) or a whole number of seconds, 1 or more".into())
}

impl Default for Form {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ screen

#[derive(Default)]
pub struct State {
    group_id: Option<i64>,
    loaded_gen: u64,
    dirty: bool,
    group: Option<ChecklistGroup>,
    items: Vec<ItemView>,
    form: Option<Form>,
    /// Item awaiting delete confirmation.
    delete: Option<i64>,
    /// egui frame the screen last drew in; a gap means the user left and came back.
    seen_frame: Option<u64>,
    /// Why the group could not be loaded (shown instead of the list).
    load_error: Option<String>,
}

enum Act {
    Back,
    Add,
    Edit(i64),
    Delete(i64),
    Save,
    Cancel,
}

/// Loads the group and its tasks. Returns false (and leaves the screen) when the group is gone.
fn reload(st: &mut State, cx: &mut AppCtx, id: i64) -> bool {
    st.dirty = false;
    st.loaded_gen = cx.generation;
    match checklists::get_group(&cx.conn, id) {
        Ok(g) => {
            let items = checklists::list_items(&cx.conn, id);
            st.items = cx.report(items).unwrap_or_default();
            st.group = Some(g);
            st.load_error = None;
            true
        }
        Err(e) if e.to_string() == "Group not found" => {
            cx.toasts.push("Template not found".into());
            cx.nav = Nav::Library;
            false
        }
        Err(e) => {
            st.load_error = Some(format!("{e:#}"));
            st.group = None;
            false
        }
    }
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    let Nav::Group(id) = cx.nav else { return };
    let ctx = ui.ctx().clone();
    // Coming back to the page (even to the same group) is a fresh mount: an open form goes.
    let frame = ctx.cumulative_frame_nr();
    let remounted = super::widgets::remounted(st.seen_frame, frame);
    if st.group_id != Some(id) || remounted {
        *st = State { group_id: Some(id), dirty: true, ..State::default() };
    }
    st.seen_frame = Some(frame);
    if (st.dirty || st.loaded_gen != cx.generation) && !reload(st, cx, id) && st.load_error.is_none() {
        return;
    }
    if let Some(e) = st.load_error.clone() {
        ui.colored_label(ui.visuals().error_fg_color, e);
        ui.horizontal(|ui| {
            if ui.button("< Back").clicked() {
                cx.nav = Nav::Library;
            }
            if ui.button("Retry").clicked() {
                st.dirty = true;
            }
        });
        return;
    }
    let mut act = None;

    if st.form.is_some() {
        egui::Panel::right("group_item_form").default_size(560.0).min_size(380.0).resizable(true).show(ui, |ui| {
            if let Some(form) = st.form.as_mut() {
                act = form_ui(form, ui);
            }
        });
    }
    list_ui(st, ui, &mut act);

    if let Some(item_id) = st.delete {
        match super::widgets::confirm(&ctx, "group_delete_item", "Delete this task?") {
            Some(true) => {
                st.delete = None;
                let r = checklists::delete_item(&cx.conn, item_id, true);
                if cx.report(r).is_some() {
                    cx.info("Task deleted");
                    if st.form.as_ref().and_then(|f| f.item_id) == Some(item_id) {
                        st.form = None;
                    }
                    st.dirty = true;
                }
            }
            Some(false) => st.delete = None,
            None => {}
        }
    }

    match act {
        None => {}
        Some(Act::Back) => cx.nav = Nav::Library,
        Some(Act::Add) => st.form = Some(Form::new()),
        Some(Act::Edit(item_id)) => {
            st.form = st.items.iter().find(|v| v.item.id == item_id).map(|v| Form::from_item(&v.item));
        }
        Some(Act::Delete(item_id)) => st.delete = Some(item_id),
        Some(Act::Cancel) => st.form = None,
        Some(Act::Save) => save(st, cx, id),
    }
}

fn save(st: &mut State, cx: &mut AppCtx, group_id: i64) {
    let Some(form) = st.form.as_mut() else { return };
    let result = form.to_patch().and_then(|patch| {
        let r = match form.item_id {
            Some(item) => checklists::update_item(&cx.conn, item, &patch).map(|()| "Task updated"),
            None => checklists::create_item(&cx.conn, group_id, &patch).map(|_| "Task created"),
        };
        r.map_err(|e| format!("{e:#}"))
    });
    match result {
        Ok(msg) => {
            cx.info(msg);
            st.form = None;
            st.dirty = true;
        }
        Err(e) => form.error = Some(e),
    }
}

fn list_ui(st: &State, ui: &mut egui::Ui, act: &mut Option<Act>) {
    let Some(group) = &st.group else { return };
    ui.horizontal(|ui| {
        if ui.button("< Library").clicked() {
            *act = Some(Act::Back);
        }
        ui.vertical(|ui| {
            ui.heading(&group.name);
            ui.weak("Template Configuration");
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("+ Add Task").clicked() {
                *act = Some(Act::Add);
            }
        });
    });
    ui.add_space(8.0);
    let editing = st.form.as_ref().and_then(|f| f.item_id);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (index, v) in st.items.iter().enumerate() {
            let item = &v.item;
            let mut frame = egui::Frame::group(ui.style());
            if editing == Some(item.id) {
                frame = frame.stroke(egui::Stroke::new(1.5, ACCENT));
            }
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.weak(RichText::new(format!("#{}", index + 1)).monospace());
                    let name = ui.add(egui::Label::new(RichText::new(&item.name).strong()).sense(egui::Sense::click()));
                    if name.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        *act = Some(Act::Edit(item.id));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Delete").clicked() {
                            *act = Some(Act::Delete(item.id));
                        }
                        if ui.small_button("Edit").clicked() {
                            *act = Some(Act::Edit(item.id));
                        }
                    });
                });
                ui.label(RichText::new(&item.command_template).monospace().color(ACCENT));
                if let Some(keys) = item.output_regex.as_object().filter(|m| !m.is_empty()) {
                    ui.horizontal_wrapped(|ui| {
                        for k in keys.keys() {
                            egui::Frame::new()
                                .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                                .corner_radius(10)
                                .inner_margin(egui::Margin::symmetric(6, 1))
                                .show(ui, |ui| ui.weak(k));
                        }
                    });
                }
            });
        }
        if st.items.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.weak("No tasks defined yet."));
        }
    });
}

// ------------------------------------------------------------------ task form

const DELIMITERS: [(&str, &str); 4] = [(" ", "Space"), (",", "Comma"), ("newline", "New Line"), ("none", "None")];

fn section(ui: &mut egui::Ui, title: &str, hint: Option<&str>, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong());
        if let Some(h) = hint {
            ui.weak(h);
        }
        add(ui);
    });
    ui.add_space(6.0);
}

fn json_editor(ui: &mut egui::Ui, id: i64, title: &str, hint: &str, text: &mut String) {
    egui::CollapsingHeader::new(title)
        .id_salt(("json_field", id, title))
        .default_open(text.trim() != "{}" && !text.trim().is_empty())
        .show(ui, |ui| {
            ui.weak(hint);
            ui.add(egui::TextEdit::multiline(text).code_editor().desired_rows(4).desired_width(f32::INFINITY).hint_text("{}"));
        });
}

/// Draws the task form. Returns the button the user pressed, if any.
fn form_ui(form: &mut Form, ui: &mut egui::Ui) -> Option<Act> {
    let mut act = None;
    egui::Panel::bottom("group_item_form_actions").show(ui, |ui| {
        ui.add_space(4.0);
        if let Some(e) = &form.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Save Task").clicked() {
                act = Some(Act::Save);
            }
            if ui.button("Cancel").clicked() {
                act = Some(Act::Cancel);
            }
        });
    });
    let id = form.item_id.unwrap_or(0);
    egui::ScrollArea::vertical().id_salt(("form_scroll", id)).auto_shrink([false, false]).show(ui, |ui| {
        ui.push_id(id, |ui| form_body(form, ui));
    });
    act
}

fn form_body(form: &mut Form, ui: &mut egui::Ui) {
    ui.heading(if form.item_id.is_some() { "Edit Task" } else { "New Task" });
    ui.add_space(6.0);

    ui.label("Task Name");
    ui.add(egui::TextEdit::singleline(&mut form.name).desired_width(f32::INFINITY));
    ui.label("Command Template  (use {var} for variables)");
    ui.add(
        egui::TextEdit::multiline(&mut form.command_template)
            .font(egui::TextStyle::Monospace)
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .hint_text("nmap -p {ports} {target}"),
    );
    ui.label("Description");
    ui.add(egui::TextEdit::multiline(&mut form.description).desired_rows(2).desired_width(f32::INFINITY));
    ui.horizontal(|ui| {
        ui.label("Timeout (s)");
        ui.add(egui::TextEdit::singleline(&mut form.timeout).hint_text("Default").desired_width(90.0));
        ui.checkbox(&mut form.enabled, "Enabled");
    });
    ui.label("Tags  (comma separated)");
    ui.add(egui::TextEdit::singleline(&mut form.tags).desired_width(f32::INFINITY));
    ui.add_space(8.0);

    variable_config(form, ui);
    output_extraction(form, ui);
    variable_storage(form, ui);

    let id = form.item_id.unwrap_or(0);
    json_editor(ui, id, "Target filter", r#"e.g. {"tags": ["smb"]}, used to resolve {targets}"#, &mut form.target_filter);
}

fn variable_config(form: &mut Form, ui: &mut egui::Ui) {
    let vars = detect_vars(&form.command_template);
    if vars.is_empty() {
        return;
    }
    section(ui, "Variable Configuration", Some("Configure how variables are passed to the shell."), |ui| {
        for key in &vars {
            let cfg = form.parameter_schema.get(key.as_str()).cloned().unwrap_or_else(|| json!({}));
            let ty = cfg.get("type").and_then(Value::as_str).unwrap_or("string").to_string();
            let mut new_ty = ty.clone();
            let mut change: Option<(&str, Value)> = None;
            ui.horizontal(|ui| {
                ui.label(RichText::new(key).monospace().color(ACCENT));
                let label = if ty == "file" { "File (Path)" } else { "String (Raw)" };
                egui::ComboBox::from_id_salt(("var_type", key)).selected_text(label).show_ui(ui, |ui| {
                    ui.selectable_value(&mut new_ty, "string".to_string(), "String (Raw)");
                    ui.selectable_value(&mut new_ty, "file".to_string(), "File (Path)");
                });
                if new_ty != ty {
                    change = Some(("type", json!(new_ty)));
                }
                if ty == "string" {
                    ui.label("Delimiter:");
                    let cur = cfg.get("delimiter").and_then(Value::as_str).unwrap_or(" ").to_string();
                    let label = DELIMITERS.iter().find(|(v, _)| *v == cur).map_or("Space", |(_, l)| *l);
                    egui::ComboBox::from_id_salt(("var_delim", key)).selected_text(label).show_ui(ui, |ui| {
                        for (v, l) in DELIMITERS {
                            if ui.selectable_label(cur == v, l).clicked() {
                                change = Some(("delimiter", json!(v)));
                            }
                        }
                    });
                } else {
                    ui.label("Ext:");
                    let mut ext = cfg.get("extension").and_then(Value::as_str).unwrap_or("").to_string();
                    if ui.add(egui::TextEdit::singleline(&mut ext).desired_width(60.0).hint_text(".txt")).changed() {
                        change = Some(("extension", json!(ext)));
                    }
                }
            });
            if let Some((field, value)) = change {
                update_schema(&mut form.parameter_schema, key, field, value);
            }
        }
    });
}

fn output_extraction(form: &mut Form, ui: &mut egui::Ui) {
    let mut remove = None;
    let mut add = None;
    let mut run_test = false;
    section(ui, "Output Extraction", None, |ui| {
        match &mut form.new_key {
            None => {
                if ui.button("+ Add Pattern").clicked() {
                    form.new_key = Some(String::new());
                }
            }
            Some(key) => {
                ui.horizontal(|ui| {
                    ui.label("Variable name:");
                    let r = ui.add(egui::TextEdit::singleline(key).hint_text("e.g. open_ports").desired_width(180.0));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Add").clicked() || enter {
                        add = Some(key.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        add = Some(String::new());
                    }
                });
            }
        }
        for (key, raw) in form.output_regex.iter_mut() {
            let (is_cmd, text) = split_pattern(raw);
            let mut cmd = is_cmd;
            let mut text = text.to_string();
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.add_sized([110.0, 18.0], egui::Label::new(RichText::new(&*key).monospace().color(ACCENT)).truncate())
                    .on_hover_text(&*key);
                egui::ComboBox::from_id_salt(("pat_kind", &*key))
                    .width(80.0)
                    .selected_text(if is_cmd { "Command" } else { "Regex" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut cmd, false, "Regex");
                        ui.selectable_value(&mut cmd, true, "Command");
                    });
                changed |= cmd != is_cmd;
                let hint = if cmd { "grep ... | cut ..." } else { "Regex pattern..." };
                // Leave room for the Delete button: an infinite-width field pushed it (and the
                // whole editor column) past the panel edge.
                let width = (ui.available_width() - 70.0).max(80.0);
                let r = ui.add(egui::TextEdit::singleline(&mut text).font(egui::TextStyle::Monospace).hint_text(hint).desired_width(width));
                changed |= r.changed();
                if ui.button("Delete").clicked() {
                    remove = Some(key.clone());
                }
            });
            if changed {
                *raw = join_pattern(cmd, &text);
            }
        }
        if form.output_regex.is_empty() {
            ui.weak("No patterns defined.");
        }

        ui.separator();
        ui.label("Regex Tester");
        ui.columns(2, |cols| {
            cols[0].add(
                egui::TextEdit::multiline(&mut form.test_sample)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(5)
                    .desired_width(f32::INFINITY)
                    .hint_text("Paste sample output here..."),
            );
            if cols[1].button("Run Test").clicked() {
                run_test = true;
            }
            egui::ScrollArea::vertical().id_salt("tester_result").max_height(90.0).show(&mut cols[1], |ui| match &form.test_result {
                Some(v) => {
                    ui.label(RichText::new(serde_json::to_string_pretty(v).unwrap_or_default()).monospace());
                }
                None => {
                    ui.weak("Results will appear here...");
                }
            });
        });
    });
    if let Some(key) = remove {
        remove_pattern(&mut form.output_regex, &mut form.storage_policy, &key);
    }
    if let Some(key) = add {
        add_pattern(&mut form.output_regex, &key);
        form.new_key = None;
    }
    if run_test && !form.test_sample.is_empty() {
        form.test_result = run_tester(&form.output_regex, &form.test_sample);
    }
}

fn variable_storage(form: &mut Form, ui: &mut egui::Ui) {
    section(ui, "Variable Storage", Some("Map extracted outputs to Project Variables."), |ui| {
        if form.output_regex.is_empty() {
            ui.weak("Define output patterns first.");
        }
        for (key, _) in &form.output_regex {
            ui.horizontal(|ui| {
                ui.add_sized([110.0, 18.0], egui::Label::new(RichText::new(key).monospace()).truncate()).on_hover_text(key);
                ui.label("->");
                let mut name = mapping_of(&form.storage_policy, key).to_string();
                let edit = egui::TextEdit::singleline(&mut name).hint_text(format!("Defaults to {key}")).desired_width(f32::INFINITY);
                if ui.add(edit).changed() {
                    set_mapping(&mut form.storage_policy, key, &name);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::checklists as cl;
    use serde_json::json;

    fn pats(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn detects_variables_unique_in_order() {
        assert_eq!(detect_vars("nmap -p {ports} {target} {ports} {a_1}"), ["ports", "target", "a_1"]);
        assert!(detect_vars("echo {} { x } {a-b}").is_empty());
        assert!(detect_vars("").is_empty());
    }

    #[test]
    fn schema_defaults_to_string_and_keeps_other_fields() {
        let mut s = json!({});
        update_schema(&mut s, "ports", "delimiter", json!(","));
        assert_eq!(s, json!({"ports": {"type": "string", "delimiter": ","}}));
        update_schema(&mut s, "ports", "type", json!("file"));
        update_schema(&mut s, "ports", "extension", json!(".txt"));
        assert_eq!(s["ports"], json!({"type": "file", "delimiter": ",", "extension": ".txt"}));
        let mut null = Value::Null;
        update_schema(&mut null, "x", "type", json!("file"));
        assert_eq!(null, json!({"x": {"type": "file"}}));
    }

    #[test]
    fn pattern_kind_prefix() {
        assert_eq!(split_pattern("cmd:grep a"), (true, "grep a"));
        assert_eq!(split_pattern("a+"), (false, "a+"));
        assert_eq!(join_pattern(true, "grep a"), "cmd:grep a");
        assert_eq!(join_pattern(false, "a+"), "a+");
    }

    #[test]
    fn output_patterns_crud() {
        let mut p = pats(&[("ports", "(\\d+)/open"), ("os", "OS: (.*)")]);
        let mut policy = json!({"variable_mapping": {"ports": "open_ports", "os": "os_name"}, "keep": 1});
        // Re-adding an existing key resets its pattern in place.
        add_pattern(&mut p, "ports");
        assert_eq!(p, pats(&[("ports", ""), ("os", "OS: (.*)")]));
        // Blank key is ignored, new key is appended.
        add_pattern(&mut p, "  ");
        add_pattern(&mut p, "new");
        assert_eq!(p.len(), 3);
        assert_eq!(p[2], ("new".to_string(), String::new()));
        // Removing also drops the storage mapping entry, other policy keys stay.
        remove_pattern(&mut p, &mut policy, "ports");
        assert_eq!(p.len(), 2);
        assert_eq!(policy, json!({"variable_mapping": {"os": "os_name"}, "keep": 1}));
    }

    #[test]
    fn variable_mapping_set_and_clear() {
        let mut policy = json!({});
        set_mapping(&mut policy, "ports", "open_ports");
        assert_eq!(policy, json!({"variable_mapping": {"ports": "open_ports"}}));
        set_mapping(&mut policy, "ports", "");
        assert_eq!(policy, json!({"variable_mapping": {}}));
        let mut null = Value::Null;
        set_mapping(&mut null, "k", "v");
        assert_eq!(null, json!({"variable_mapping": {"k": "v"}}));
    }

    #[test]
    fn regex_tester() {
        let p = pats(&[("ports", r"(\d+)/tcp\s+open"), ("whole", "HELLO"), ("none", "zzz"), ("cmd", "cmd:grep x")]);
        assert_eq!(run_tester(&p, ""), None);
        let r = run_tester(&p, "22/tcp open ssh\n80/tcp  open http\nhello").unwrap();
        // Group 1 when the pattern has one, the whole match otherwise, no entry without matches.
        assert_eq!(r["ports"], json!(["22", "80"]));
        assert_eq!(r["whole"], json!(["hello"]));
        assert!(r.get("none").is_none());
        assert!(r["cmd"].as_str().unwrap().contains("Command"));
        // Multi-line anchors work.
        let r = run_tester(&pats(&[("l", "^b$")]), "a\nb\nc").unwrap();
        assert_eq!(r["l"], json!(["b"]));
    }

    #[test]
    fn regex_tester_reports_invalid_pattern() {
        let r = run_tester(&pats(&[("bad", "(unclosed")]), "x").unwrap();
        assert!(r["error"].as_str().is_some_and(|e| !e.is_empty()));
        // Lookaround is not supported by the regex crate (D3): same error path.
        let r = run_tester(&pats(&[("look", "a(?=b)")]), "ab").unwrap();
        assert!(r.get("error").is_some());
    }

    #[test]
    fn new_form_defaults() {
        let f = Form::new();
        assert_eq!(f.item_id, None);
        let e = f.to_patch().unwrap_err();
        assert!(e.contains("name"));
    }

    #[test]
    fn form_requires_name_and_command() {
        let mut f = Form::new();
        f.name = "x".into();
        assert!(f.to_patch().unwrap_err().contains("ommand"));
        f.command_template = "echo {a}".into();
        let p = f.to_patch().unwrap();
        assert_eq!(p["name"], "x");
        assert_eq!(p["timeout"], 0);
        assert_eq!(p["enabled"], true);
        assert_eq!(p["output_regex"], json!({}));
        assert_eq!(p["tags"], json!([]));
        f.timeout = "0".into();
        assert!(f.to_patch().is_err());
        f.timeout = "abc".into();
        assert!(f.to_patch().is_err());
        f.timeout = " 90 ".into();
        assert_eq!(f.to_patch().unwrap()["timeout"], 90);
    }

    #[test]
    fn form_rejects_bad_json_fields() {
        let mut f = Form::new();
        f.name = "x".into();
        f.command_template = "c".into();
        f.target_filter = "[1]".into();
        assert!(f.to_patch().unwrap_err().contains("target_filter"));
        f.target_filter = "{oops".into();
        assert!(f.to_patch().unwrap_err().contains("target_filter"));
        f.target_filter = "  ".into();
        assert_eq!(f.to_patch().unwrap()["target_filter"], json!({}));
    }

    /// F3: the formerly hidden fields survive an edit round trip; the alert patterns and finding
    /// template, which the form no longer carries, stay as stored.
    #[test]
    fn f03_editor_roundtrips_hidden_fields() {
        let c = rustabars::db::open_memory().unwrap();
        let gid = cl::create_group(&c, None, &json!({"name": "G", "is_template": true})).unwrap();
        let id = cl::create_item(
            &c,
            gid,
            &json!({
                "name": "scan", "command_template": "nmap {target}", "description": "d", "timeout": 120,
                "tags": ["a", "b"], "enabled": false,
                "alert_patterns": {"critical": ["root"]}, "target_filter": {"tags": ["smb"]},
                "finding_template": {"title": "T", "severity": "high", "cwe": "CWE-1", "references": ["u"]},
                "output_regex": {"k": "x(.)"}, "variables": {"v": 1}, "input_definitions": {"i": 2},
                "storage_policy": {"variable_mapping": {"k": "kk"}, "extra": true},
                "parameter_schema": {"target": {"type": "file", "extension": ".txt"}}
            }),
        )
        .unwrap();
        let item = cl::get_item(&c, id).unwrap().item;
        let mut f = Form::from_item(&item);
        assert_eq!(f.item_id, Some(id));
        assert_eq!(f.tags, "a, b");
        let patch = f.to_patch().unwrap();
        assert!(patch.get("alert_patterns").is_none() && patch.get("finding_template").is_none());
        // Saving untouched changes nothing.
        cl::update_item(&c, id, &f.to_patch().unwrap()).unwrap();
        let after = cl::get_item(&c, id).unwrap().item;
        assert_eq!(after.finding_template, item.finding_template);
        assert_eq!(after.alert_patterns, item.alert_patterns);
        assert_eq!(after.target_filter, item.target_filter);
        assert_eq!(after.storage_policy, item.storage_policy);
        assert_eq!(after.parameter_schema, item.parameter_schema);
        assert_eq!(after.variables, item.variables);
        assert_eq!(after.input_definitions, item.input_definitions);
        assert_eq!(after.output_regex, item.output_regex);
        assert_eq!((after.timeout, after.enabled, after.description.as_deref()), (120, false, Some("d")));
        assert_eq!(after.tags, json!(["a", "b"]));
        // Editing the target filter and tags persists.
        f.target_filter = r#"{"tags": ["http"]}"#.into();
        f.tags = "x,  y ,,z".into();
        f.timeout = "5".into();
        f.description = String::new();
        cl::update_item(&c, id, &f.to_patch().unwrap()).unwrap();
        let after = cl::get_item(&c, id).unwrap().item;
        assert_eq!(after.target_filter, json!({"tags": ["http"]}));
        assert_eq!(after.finding_template, item.finding_template);
        assert_eq!(after.alert_patterns, item.alert_patterns);
        assert_eq!(after.tags, json!(["x", "y", "z"]));
        assert_eq!(after.timeout, 5);
        assert_eq!(after.description, None);
        // Clearing timeout reverts to global default (0).
        f.timeout = String::new();
        cl::update_item(&c, id, &f.to_patch().unwrap()).unwrap();
        assert_eq!(cl::get_item(&c, id).unwrap().item.timeout, 0);
    }

    #[test]
    fn new_item_created_from_form() {
        let c = rustabars::db::open_memory().unwrap();
        let gid = cl::create_group(&c, None, &json!({"name": "G", "is_template": true})).unwrap();
        let mut f = Form::new();
        f.name = "n".into();
        f.command_template = "echo hi".into();
        f.target_filter = r#"{"tags": ["smb"]}"#.into();
        let id = cl::create_item(&c, gid, &f.to_patch().unwrap()).unwrap();
        let item = cl::get_item(&c, id).unwrap().item;
        assert_eq!(item.target_filter, json!({"tags": ["smb"]}));
        assert_eq!((item.alert_patterns, item.finding_template), (json!({}), json!({})));
    }

    // ---- headless smoke tests: run real frames through the screen code

    use rustabars::exec::run::Engine;

    fn test_cx(name: &str) -> (AppCtx, tokio::runtime::Runtime) {
        let root = std::env::temp_dir().join(format!("rustabars-ui-cl-{}-{name}", std::process::id()));
        let paths = rustabars::db::Paths::under(&root);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let bus = rustabars::events::bus();
        let cx = AppCtx {
            conn: rustabars::db::open_memory().unwrap(),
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
        (cx, rt)
    }

    fn frames(st: &mut State, cx: &mut AppCtx, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(st, cx, ui));
            out.textures_delta.clear(); // dropping unreleased textures panics in egui
        }
    }

    #[test]
    fn group_detail_lists_edits_and_deletes_tasks() {
        let (mut cx, _rt) = test_cx("detail");
        let gid = cl::create_group(&cx.conn, None, &json!({"name": "Tpl", "is_template": true})).unwrap();
        let first = cl::create_item(
            &cx.conn,
            gid,
            &json!({"name": "scan", "command_template": "nmap {target} {ports}", "output_regex": {"ports": "(\\d+)/open"},
                    "target_filter": {"tags": ["smb"]}}),
        )
        .unwrap();
        cx.nav = Nav::Group(gid);
        let mut st = State::default();
        frames(&mut st, &mut cx, 2);
        assert_eq!(st.group.as_ref().unwrap().name, "Tpl");
        assert_eq!(st.items.len(), 1);

        // Edit: the form opens on the item, renders, and a save persists changes.
        st.form = Some(Form::from_item(&st.items[0].item));
        st.form.as_mut().unwrap().test_sample = "22/open".into();
        st.form.as_mut().unwrap().test_result = run_tester(&st.form.as_ref().unwrap().output_regex, "22/open");
        frames(&mut st, &mut cx, 3);
        st.form.as_mut().unwrap().name = "scan2".into();
        st.form.as_mut().unwrap().target_filter = r#"{"tags": ["edited"]}"#.into();
        save(&mut st, &mut cx, gid);
        assert!(st.form.is_none() && st.dirty);
        frames(&mut st, &mut cx, 2);
        let item = &st.items[0].item;
        assert_eq!((item.name.as_str(), item.id), ("scan2", first));
        assert_eq!(item.target_filter, json!({"tags": ["edited"]}));

        // New task: required fields are checked inline and nothing is written.
        st.form = Some(Form::new());
        frames(&mut st, &mut cx, 2);
        save(&mut st, &mut cx, gid);
        assert!(st.form.as_ref().unwrap().error.as_deref().unwrap().contains("name"));
        assert_eq!(cl::list_items(&cx.conn, gid).unwrap().len(), 1);
        let f = st.form.as_mut().unwrap();
        f.name = "second".into();
        f.command_template = "id".into();
        save(&mut st, &mut cx, gid);
        frames(&mut st, &mut cx, 2);
        assert_eq!(st.items.len(), 2);

        // A lib error (bad JSON for a typed field) stays in the form.
        st.form = Some(Form::new());
        let f = st.form.as_mut().unwrap();
        f.name = "x".into();
        f.command_template = "x".into();
        f.variables = json!([1]);
        save(&mut st, &mut cx, gid);
        assert!(st.form.as_ref().unwrap().error.as_deref().unwrap().contains("variables"));

        // Delete removes the task for good.
        let r = cl::delete_item(&cx.conn, first, true);
        assert!(r.is_ok());
        st.dirty = true;
        frames(&mut st, &mut cx, 2);
        assert_eq!(st.items.len(), 1);
        assert!(cx.toasts.iter().all(|t| t.starts_with(crate::ui::INFO_PREFIX)), "{:?}", cx.toasts);
    }

    /// C7: leaving the page and coming back drops an open form.
    #[test]
    fn coming_back_resets_the_open_form() {
        let (mut cx, _rt) = test_cx("remount");
        let gid = cl::create_group(&cx.conn, None, &json!({"name": "Tpl", "is_template": true})).unwrap();
        cx.nav = Nav::Group(gid);
        let mut st = State::default();
        let ctx = egui::Context::default();
        let run = |st: &mut State, cx: &mut AppCtx| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(st, cx, ui));
            out.textures_delta.clear();
        };
        run(&mut st, &mut cx);
        st.form = Some(Form::new());
        run(&mut st, &mut cx);
        assert!(st.form.is_some(), "a form survives the frames it is open in");
        // Two frames elsewhere, then back.
        for _ in 0..2 {
            let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        }
        run(&mut st, &mut cx);
        assert!(st.form.is_none());
    }

    /// C8: a load error shows on the page, with a way back, instead of a blank screen.
    #[test]
    fn load_error_is_shown_with_back() {
        let (mut cx, _rt) = test_cx("loaderr");
        cx.conn.execute_batch("ALTER TABLE checklist_groups RENAME TO checklist_groups_gone").unwrap();
        cx.nav = Nav::Group(1);
        let mut st = State::default();
        frames(&mut st, &mut cx, 2);
        assert!(st.load_error.is_some(), "the error is kept for the page");
        assert!(cx.toasts.is_empty());
        assert_eq!(cx.nav, Nav::Group(1), "stays so the user can read it and press Back");
    }

    #[test]
    fn missing_group_goes_back_to_library() {
        let (mut cx, _rt) = test_cx("missing");
        cx.nav = Nav::Group(999);
        let mut st = State::default();
        frames(&mut st, &mut cx, 1);
        assert_eq!(cx.nav, Nav::Library);
        assert_eq!(cx.toasts, ["Template not found"]);
    }
}
