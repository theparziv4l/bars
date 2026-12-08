//! Project variables tab. Owned by Task 30.
//!
//! Embedded in the Project page. Mirrors `ProjectVariables.jsx`: domain filter chips, add
//! row, inline edit with an overwrite check, copy, delete confirm and the import-from-library
//! modal. Bulk delete (`BulkDelete`, Task 28) is not wired yet.

use super::{AppCtx, widgets};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustabars::events::Event;
use rustabars::model::{AdDomain, LibraryVariable, ProjectVariable};
use rustabars::{ad_domains, hosts, variables};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const ROW_HEIGHT: f32 = 56.0;
const EDIT_ROW_HEIGHT: f32 = 150.0;
const ACCENT: Color32 = Color32::from_rgb(129, 140, 248);
const PURPLE: Color32 = Color32::from_rgb(192, 132, 252);
const INFO: Color32 = Color32::from_rgb(56, 189, 248);

// ------------------------------------------------------------------ pure helpers

/// Domain filter chips: All, Global (no domain) or one domain.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Global,
    Domain(i64),
}

impl Filter {
    fn matches(self, ad_domain_id: Option<i64>) -> bool {
        match self {
            Filter::All => true,
            Filter::Global => ad_domain_id.is_none(),
            Filter::Domain(id) => ad_domain_id == Some(id),
        }
    }
}

fn empty_message(f: Filter) -> &'static str {
    if f == Filter::All {
        "No variables defined. Add one or import from library."
    } else {
        "No variables for this filter. Add one or switch filter."
    }
}

/// Text shown, copied and edited for a stored value: strings as is, anything else as
/// pretty JSON (2 spaces).
fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// What an edit writes: the text as a string. Text left untouched keeps the stored JSON
/// shape (saving only a type change must not turn an object into a string).
fn edit_value(original: &Value, baseline: &str, text: &str) -> Value {
    if text == baseline { original.clone() } else { Value::String(text.to_string()) }
}

/// `Some(current text)` when the stored value differs from what the edit started from.
fn overwrite_conflict(baseline: &str, server: Option<&Value>) -> Option<String> {
    let current = value_text(server?);
    (current != baseline).then_some(current)
}

/// Writes `value` to the row's own scope (project, key, host, domain).
fn save_edit(c: &rusqlite::Connection, row: &ProjectVariable, value: &Value, var_type: &str) -> anyhow::Result<i64> {
    variables::upsert(c, row.project_id, &row.key, value, var_type, row.host_id, row.ad_domain_id)
}

/// Imports the chosen library variables at global (or domain) scope, overwriting existing
/// rows; counts every processed variable. Local stand-in for
/// `variables::import_library_into_project` (Python `import_library_variables`).
fn import_library(c: &rusqlite::Connection, project_id: i64, domain: Option<i64>, ids: &[i64]) -> anyhow::Result<usize> {
    let tx = c.unchecked_transaction()?;
    let mut n = 0;
    for v in variables::library_list(&tx)?.iter().filter(|v| ids.contains(&v.id)) {
        variables::upsert(&tx, project_id, &v.key, &v.value, &v.var_type, None, domain)?;
        n += 1;
    }
    tx.commit()?;
    Ok(n)
}

// ------------------------------------------------------------------ state

struct NewVar {
    key: String,
    value: String,
    var_type: String,
    domain: Option<i64>,
}

impl Default for NewVar {
    fn default() -> Self {
        NewVar { key: String::new(), value: String::new(), var_type: "string".into(), domain: None }
    }
}

struct Edit {
    id: i64,
    text: String,
    var_type: String,
    /// Text as it was when editing started, for the overwrite check.
    baseline: String,
}

struct Import {
    id: egui::Id,
    libs: Vec<LibraryVariable>,
    selected: HashSet<i64>,
    domain: Option<i64>,
}

enum Action {
    StartEdit(usize),
    Save,
    CancelEdit,
    Delete(i64),
    Copy(String),
}

#[derive(Default)]
pub struct State {
    /// (project id, generation) the cached rows were loaded at.
    loaded: Option<(i64, u64)>,
    vars: Vec<ProjectVariable>,
    domains: Vec<AdDomain>,
    host_names: HashMap<i64, String>,
    filter: Filter,
    adding: Option<NewVar>,
    editing: Option<Edit>,
    /// Current stored text while the "changed since you opened it" question is open.
    conflict: Option<String>,
    delete: Option<i64>,
    import: Option<Import>,
}

fn reload(st: &mut State, cx: &mut AppCtx, project_id: i64) {
    st.loaded = Some((project_id, cx.generation));
    st.vars = cx.report(variables::list(&cx.conn, project_id)).unwrap_or_default();
    st.domains = cx.report(ad_domains::list(&cx.conn, project_id)).unwrap_or_default();
    st.host_names.clear();
    for id in st.vars.iter().filter_map(|v| v.host_id).collect::<HashSet<_>>() {
        if let Ok(row) = hosts::get(&cx.conn, id) {
            let h = row.host;
            let name = [&h.hostname, &h.fqdn, &h.ip_address]
                .into_iter()
                .flatten()
                .find(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Host #{id}"));
            st.host_names.insert(id, name);
        }
    }
    if let Filter::Domain(d) = st.filter
        && !st.domains.iter().any(|x| x.id == d)
    {
        st.filter = Filter::All;
    }
}

/// Tells the rest of the app a variable changed and refreshes this panel.
fn changed(st: &mut State, cx: &mut AppCtx, project_id: i64, key: &str) {
    st.loaded = None;
    // No receivers is fine.
    let _ = cx.bus.send(Event::VariableUpdated { project_id, key: key.to_string() });
}

// ------------------------------------------------------------------ screen

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    if st.loaded != Some((project_id, cx.generation)) {
        if st.loaded.is_some_and(|l| l.0 != project_id) {
            *st = State::default();
        }
        reload(st, cx, project_id);
    }
    let has_domains = !st.domains.is_empty();

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.heading("Project Variables");
            ui.weak(format!(
                "Define variables scoped to this project{}.",
                if has_domains { " or specific AD domains" } else { "" }
            ));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Add Variable").clicked() {
                st.adding = Some(NewVar::default());
            }
            if ui.button("Import from Library").clicked() {
                let libs = cx.report(variables::library_list(&cx.conn)).unwrap_or_default();
                st.import = Some(Import { id: egui::Id::unique("var-import"), libs, selected: HashSet::new(), domain: None });
            }
            // "Delete..." (bulk delete, Task 28) is added when BulkDelete is merged.
        });
    });
    ui.add_space(6.0);

    if has_domains {
        ui.horizontal_wrapped(|ui| {
            ui.label("Filter:");
            ui.selectable_value(&mut st.filter, Filter::All, "All");
            ui.selectable_value(&mut st.filter, Filter::Global, "Global");
            for d in &st.domains {
                ui.selectable_value(&mut st.filter, Filter::Domain(d.id), &d.name);
            }
        });
        ui.add_space(4.0);
    }

    add_form(st, cx, ui, project_id);
    table(st, cx, ui, project_id);
    modals(st, cx, ui.ctx(), project_id);
}

fn scope_picker(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, domains: &[AdDomain], domain: &mut Option<i64>) {
    let text = domain
        .and_then(|d| domains.iter().find(|x| x.id == d))
        .map_or("Global", |d| d.name.as_str())
        .to_string();
    egui::ComboBox::from_id_salt(id).selected_text(text).show_ui(ui, |ui| {
        ui.selectable_value(domain, None, "Global");
        for d in domains {
            ui.selectable_value(domain, Some(d.id), &d.name);
        }
    });
}

fn type_picker(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, var_type: &mut String) {
    egui::ComboBox::from_id_salt(id).selected_text(var_type.as_str()).width(70.0).show_ui(ui, |ui| {
        ui.selectable_value(var_type, "string".to_string(), "string");
        ui.selectable_value(var_type, "file".to_string(), "file");
    });
}

fn add_form(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    let State { adding, domains, .. } = st;
    let Some(nv) = adding.as_mut() else { return };
    let (mut save, mut cancel) = (false, false);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.add(egui::TextEdit::singleline(&mut nv.key).hint_text("Variable Name").desired_width(160.0));
            if !domains.is_empty() {
                scope_picker(ui, "new-var-domain", domains, &mut nv.domain);
            }
            type_picker(ui, "new-var-type", &mut nv.var_type);
            ui.add(
                egui::TextEdit::multiline(&mut nv.value)
                    .hint_text("Value")
                    .desired_rows(2)
                    .desired_width((ui.available_width() - 130.0).max(100.0)),
            );
            save = ui.button("Save").clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    ui.add_space(4.0);
    if save && !nv.key.is_empty() {
        let value = Value::String(nv.value.clone());
        let r = variables::upsert(&cx.conn, project_id, &nv.key, &value, &nv.var_type, None, nv.domain);
        let key = nv.key.clone();
        if cx.report(r).is_some() {
            cx.toasts.push("Variable saved".into());
            st.adding = None;
            changed(st, cx, project_id, &key);
        }
    } else if cancel {
        st.adding = None;
    }
}

fn table(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    let State { vars, domains, host_names, filter, editing, adding, .. } = st;
    let visible: Vec<usize> = (0..vars.len()).filter(|&i| filter.matches(vars[i].ad_domain_id)).collect();
    if visible.is_empty() {
        if adding.is_none() {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| ui.weak(empty_message(*filter)));
        }
        return;
    }
    let show_scope = !domains.is_empty() || vars.iter().any(|v| v.host_id.is_some());
    let mut action = None;
    let heights: Vec<f32> = visible
        .iter()
        .map(|&i| if editing.as_ref().is_some_and(|e| e.id == vars[i].id) { EDIT_ROW_HEIGHT } else { ROW_HEIGHT })
        .collect();

    ui.push_id(("project-vars", project_id), |ui| {
        let mut t = TableBuilder::new(ui)
            .striped(true)
            .vscroll(true)
            .min_scrolled_height(80.0)
            .max_scroll_height(520.0)
            .column(Column::initial(170.0).at_least(60.0).clip(true));
        if show_scope {
            t = t.column(Column::initial(130.0).at_least(60.0).clip(true));
        }
        t.column(Column::exact(70.0))
            .column(Column::remainder().at_least(150.0).clip(true))
            .column(Column::exact(170.0))
            .header(22.0, |mut h| {
                h.col(|ui| {
                    ui.strong("Key");
                });
                if show_scope {
                    h.col(|ui| {
                        ui.strong("Domain");
                    });
                }
                h.col(|ui| {
                    ui.strong("Type");
                });
                h.col(|ui| {
                    ui.strong("Value");
                });
                h.col(|ui| {
                    ui.strong("Actions");
                });
            })
            .body(|body| {
                body.heterogeneous_rows(heights.into_iter(), |mut row| {
                    let i = visible[row.index()];
                    let v = &vars[i];
                    let is_editing = editing.as_ref().is_some_and(|e| e.id == v.id);
                    row.col(|ui| {
                        ui.label(RichText::new(&v.key).monospace().color(ACCENT));
                    });
                    if show_scope {
                        row.col(|ui| scope_cell(ui, v, domains, host_names));
                    }
                    row.col(|ui| match editing.as_mut().filter(|e| e.id == v.id) {
                        Some(e) => type_picker(ui, ("edit-type", v.id), &mut e.var_type),
                        None => {
                            let (text, color) = if v.var_type == "file" { ("file", INFO) } else { ("string", Color32::GRAY) };
                            ui.label(RichText::new(text).small().color(color));
                        }
                    });
                    row.col(|ui| match editing.as_mut().filter(|e| e.id == v.id) {
                        Some(e) => {
                            egui::ScrollArea::vertical().id_salt(("edit-scroll", v.id)).show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut e.text)
                                        .font(egui::TextStyle::Monospace)
                                        .desired_rows(5)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                        }
                        None => {
                            let text = value_text(&v.value);
                            egui::ScrollArea::vertical().id_salt(("val-scroll", v.id)).max_height(ROW_HEIGHT - 8.0).show(ui, |ui| {
                                let t = if v.var_type == "file" { RichText::new(&text).monospace().small() } else { RichText::new(&text) };
                                ui.add(egui::Label::new(t).wrap());
                            });
                        }
                    });
                    row.col(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            if is_editing {
                                if ui.button("Save").clicked() {
                                    action = Some(Action::Save);
                                }
                                if ui.button("Cancel").clicked() {
                                    action = Some(Action::CancelEdit);
                                }
                            } else {
                                if ui.button("Copy").on_hover_text("Copy full value").clicked() {
                                    action = Some(Action::Copy(value_text(&v.value)));
                                }
                                if ui.button("Edit").clicked() {
                                    action = Some(Action::StartEdit(i));
                                }
                                if ui.button("Delete").clicked() {
                                    action = Some(Action::Delete(v.id));
                                }
                            }
                        });
                    });
                });
            });
    });

    match action {
        Some(Action::StartEdit(i)) => {
            let v = &st.vars[i];
            let text = value_text(&v.value);
            st.editing = Some(Edit { id: v.id, baseline: text.clone(), text, var_type: v.var_type.clone() });
        }
        Some(Action::CancelEdit) => st.editing = None,
        Some(Action::Copy(text)) => {
            ui.ctx().copy_text(text);
            cx.toasts.push("Copied to clipboard".into());
        }
        Some(Action::Delete(id)) => st.delete = Some(id),
        Some(Action::Save) => try_save(st, cx, project_id),
        None => {}
    }
}

fn scope_cell(ui: &mut egui::Ui, v: &ProjectVariable, domains: &[AdDomain], host_names: &HashMap<i64, String>) {
    if let Some(h) = v.host_id {
        let name = host_names.get(&h).cloned().unwrap_or_else(|| format!("Host #{h}"));
        ui.label(RichText::new(format!("Host: {name}")).small().color(INFO));
    } else if let Some(d) = v.ad_domain_id {
        let name = domains.iter().find(|x| x.id == d).map_or("Unknown", |x| x.name.as_str());
        ui.label(RichText::new(name).small().color(PURPLE));
    } else {
        ui.label(RichText::new("Global").small().color(Color32::GRAY));
    }
}

/// Save click: re-read the row first; if it changed since the edit started, ask before
/// overwriting (another operator or a variable injection may have written meanwhile).
fn try_save(st: &mut State, cx: &mut AppCtx, project_id: i64) {
    let Some(e) = &st.editing else { return };
    let fresh = cx.report(variables::list(&cx.conn, project_id)).unwrap_or_default();
    let server = fresh.iter().find(|v| v.id == e.id).map(|v| &v.value);
    match overwrite_conflict(&e.baseline, server) {
        Some(current) => st.conflict = Some(current),
        None => do_save(st, cx, project_id),
    }
}

fn do_save(st: &mut State, cx: &mut AppCtx, project_id: i64) {
    let Some(e) = st.editing.take() else { return };
    let Some(row) = st.vars.iter().find(|v| v.id == e.id) else { return };
    let value = edit_value(&row.value, &e.baseline, &e.text);
    let r = save_edit(&cx.conn, row, &value, &e.var_type);
    let key = row.key.clone();
    if cx.report(r).is_some() {
        cx.toasts.push("Variable updated".into());
        changed(st, cx, project_id, &key);
    } else {
        st.editing = Some(e);
    }
}

// ------------------------------------------------------------------ modals

fn modals(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, project_id: i64) {
    if let Some(current) = st.conflict.clone() {
        let text = format!("This variable changed since you opened it.\n\nCurrent value:\n{current}\n\nOverwrite with yours?");
        match widgets::confirm(ctx, "var-conflict", &text) {
            Some(true) => {
                st.conflict = None;
                do_save(st, cx, project_id);
            }
            Some(false) => {
                st.conflict = None;
                st.editing = None;
                st.loaded = None;
            }
            None => {}
        }
    }
    if let Some(id) = st.delete {
        let key = st.vars.iter().find(|v| v.id == id).map(|v| v.key.clone()).unwrap_or_default();
        if let Some(yes) = widgets::confirm(ctx, "var-delete", &format!("Are you sure you want to delete the variable {key}?")) {
            st.delete = None;
            if yes && cx.report(variables::delete(&cx.conn, id)).is_some() {
                cx.toasts.push("Variable deleted".into());
                changed(st, cx, project_id, &key);
            }
        }
    }
    import_modal(st, cx, ctx, project_id);
}

fn import_modal(st: &mut State, cx: &mut AppCtx, ctx: &egui::Context, project_id: i64) {
    let State { import, domains, .. } = st;
    let Some(imp) = import.as_mut() else { return };
    let (mut close, mut run) = (false, false);
    let r = egui::Modal::new(imp.id).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.heading("Import Variables from Library");
        ui.add_space(6.0);
        if !domains.is_empty() {
            ui.label("Import into domain (optional)");
            scope_picker(ui, "import-domain", domains, &mut imp.domain);
            ui.add_space(6.0);
        }
        if imp.libs.is_empty() {
            ui.weak("No variables found in Library. Create some in Library -> Variables first.");
        } else {
            ui.horizontal(|ui| {
                let all = imp.selected.len() == imp.libs.len();
                if ui.link(if all { "Deselect All" } else { "Select All" }).clicked() {
                    imp.selected = if all { HashSet::new() } else { imp.libs.iter().map(|v| v.id).collect() };
                }
                ui.weak(format!("{} selected", imp.selected.len()));
            });
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for v in &imp.libs {
                    let mut on = imp.selected.contains(&v.id);
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut on, "").changed() {
                            if on {
                                imp.selected.insert(v.id);
                            } else {
                                imp.selected.remove(&v.id);
                            }
                        }
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&v.key).monospace().strong().color(ACCENT));
                                let color = if v.var_type == "file" { INFO } else { Color32::GRAY };
                                ui.label(RichText::new(&v.var_type).small().color(color));
                            });
                            let desc = v.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| value_text(&v.value));
                            ui.add(egui::Label::new(RichText::new(desc).small().weak()).truncate());
                        });
                    });
                }
            });
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            close = ui.button("Cancel").clicked();
            let label = format!("Import Selected ({})", imp.selected.len());
            run = ui.add_enabled(!imp.selected.is_empty(), egui::Button::new(label)).clicked();
        });
    });
    if r.is_top_modal && !r.any_popup_open && widgets::esc_pressed(ctx) {
        close = true;
    }
    if run {
        let ids: Vec<i64> = imp.selected.iter().copied().collect();
        let domain = imp.domain;
        if let Some(n) = cx.report(import_library(&cx.conn, project_id, domain, &ids)) {
            cx.toasts.push(format!("Imported {n} variables"));
            st.import = None;
            changed(st, cx, project_id, "");
        }
    } else if close {
        st.import = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::{db, variables};
    use serde_json::json;

    fn project(c: &rusqlite::Connection) -> i64 {
        c.execute("INSERT INTO projects (name) VALUES ('p')", []).unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn value_display_and_edit() {
        assert_eq!(value_text(&json!("abc")), "abc");
        assert_eq!(value_text(&json!(5)), "5");
        assert_eq!(value_text(&json!({"a": [1, 2]})), "{\n  \"a\": [\n    1,\n    2\n  ]\n}");
        // Editing writes strings; an untouched text keeps the stored JSON shape.
        let obj = json!({"a": 1});
        assert_eq!(edit_value(&obj, &value_text(&obj), &value_text(&obj)), obj);
        assert_eq!(edit_value(&obj, &value_text(&obj), "x"), json!("x"));
        assert_eq!(edit_value(&json!("a"), "a", "b"), json!("b"));
    }

    #[test]
    fn overwrite_check_only_when_value_changed_since_edit_started() {
        assert_eq!(overwrite_conflict("a", Some(&json!("a"))), None);
        assert_eq!(overwrite_conflict("a", None), None);
        assert_eq!(overwrite_conflict("a", Some(&json!("b"))), Some("b".to_string()));
    }

    #[test]
    fn filter_matches_scope() {
        assert!(Filter::All.matches(Some(3)));
        assert!(Filter::Global.matches(None));
        assert!(!Filter::Global.matches(Some(3)));
        assert!(Filter::Domain(3).matches(Some(3)));
        assert!(!Filter::Domain(3).matches(None));
        assert!(!Filter::Domain(3).matches(Some(4)));
    }

    #[test]
    fn empty_message_depends_on_filter() {
        assert!(empty_message(Filter::All).contains("import from library"));
        assert!(empty_message(Filter::Global).contains("this filter"));
    }

    #[test]
    fn import_library_vars_into_project() {
        let c = db::open_memory().unwrap();
        let p = project(&c);
        let a = variables::library_upsert(&c, "a", &json!("1"), "string", None, false).unwrap();
        let b = variables::library_upsert(&c, "b", &json!("2"), "file", Some("d"), false).unwrap();
        variables::library_upsert(&c, "c", &json!("3"), "string", None, false).unwrap();
        variables::upsert(&c, p, "a", &json!("old"), "string", None, None).unwrap();

        assert_eq!(import_library(&c, p, None, &[a, b]).unwrap(), 2);
        let vars = variables::list(&c, p).unwrap();
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[0].value, json!("1")); // overwritten
        assert_eq!((vars[1].key.as_str(), vars[1].var_type.as_str()), ("b", "file"));
        assert_eq!(vars[1].ad_domain_id, None);
    }

    #[test]
    fn import_into_domain_keeps_global_row() {
        let c = db::open_memory().unwrap();
        let p = project(&c);
        c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
        let d = c.last_insert_rowid();
        let a = variables::library_upsert(&c, "a", &json!("1"), "string", None, false).unwrap();
        variables::upsert(&c, p, "a", &json!("g"), "string", None, None).unwrap();
        assert_eq!(import_library(&c, p, Some(d), &[a]).unwrap(), 1);
        assert_eq!(variables::list(&c, p).unwrap().len(), 2);
        assert_eq!(variables::list_in_domain(&c, p, d).unwrap()[0].value, json!("1"));
    }

    #[test]
    fn save_edit_updates_the_same_scope_row() {
        let c = db::open_memory().unwrap();
        let p = project(&c);
        c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
        let d = c.last_insert_rowid();
        variables::upsert(&c, p, "k", &json!("g"), "string", None, None).unwrap();
        variables::upsert(&c, p, "k", &json!("dom"), "string", None, Some(d)).unwrap();
        let row = variables::list_in_domain(&c, p, d).unwrap().remove(0);
        save_edit(&c, &row, &json!("new"), "file").unwrap();
        let all = variables::list(&c, p).unwrap();
        assert_eq!(all.len(), 2);
        let got = all.iter().find(|v| v.id == row.id).unwrap();
        assert_eq!((got.value.clone(), got.var_type.as_str()), (json!("new"), "file"));
        assert_eq!(all.iter().find(|v| v.ad_domain_id.is_none()).unwrap().value, json!("g"));
    }
}
