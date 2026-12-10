//! AD domains panel, embedded in the Project page. Owned by Task 33.
//!
//! Mirrors `ADDomainManager.jsx`: header with count, an inline add form, and one expandable
//! card per domain with edit and delete. Writes go straight through `rustabars::ad_domains`
//! on the UI connection (single-row CRUD). After every write the panel bumps
//! `cx.generation` so sibling panels (variables, checklists) reload as well.

use super::{AppCtx, widgets};
use eframe::egui::{self, Color32, RichText};
use rustabars::ad_domains as lib;
use rustabars::model::AdDomain;
use rustabars::{dns_resolve, project_setup, variables};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

/// A DNS lookup running for one domain: its summary line (Ok found / Err why not), or a DB error.
type ResolveRx = mpsc::Receiver<anyhow::Result<Result<String, String>>>;

const TRUST_TYPES: [(&str, &str); 6] = [
    ("", "None"),
    ("parent", "Parent (Forest Root)"),
    ("child", "Child Domain"),
    ("forest_trust", "Forest Trust"),
    ("external", "External Trust"),
    ("shortcut", "Shortcut Trust"),
];

/// The add/edit form fields, as typed.
#[derive(Default, Clone)]
struct Form {
    name: String,
    netbios_name: String,
    dc_ip: String,
    dc_fqdn: String,
    description: String,
    trust_type: String,
    parent_domain_id: Option<i64>,
}

impl Form {
    fn from_domain(d: &AdDomain) -> Self {
        let s = |v: &Option<String>| v.clone().unwrap_or_default();
        Form {
            name: d.name.clone(),
            netbios_name: s(&d.netbios_name),
            dc_ip: s(&d.dc_ip),
            dc_fqdn: s(&d.dc_fqdn),
            description: s(&d.description),
            trust_type: s(&d.trust_type),
            parent_domain_id: d.parent_domain_id,
        }
    }

    /// Create needs a name (React: `if (!newDomain.name) return`).
    fn can_create(&self) -> bool {
        !self.name.is_empty()
    }

    /// Lib fields. Blank optionals are NULL; a blank name is null, which update ignores.
    fn to_fields(&self) -> Value {
        let opt = |s: &str| if s.trim().is_empty() { Value::Null } else { json!(s) };
        json!({
            "name": if self.name.is_empty() { Value::Null } else { json!(self.name) },
            "netbios_name": opt(&self.netbios_name),
            "dc_ip": opt(&self.dc_ip),
            "dc_fqdn": opt(&self.dc_fqdn),
            "description": opt(&self.description),
            "trust_type": opt(&self.trust_type),
            "parent_domain_id": self.parent_domain_id,
        })
    }
}

#[derive(Default)]
pub struct State {
    loaded: Option<(i64, u64)>,
    domains: Vec<AdDomain>,
    adding: bool,
    focus_name: bool,
    draft: Form,
    editing: Option<(i64, Form)>,
    expanded: HashSet<i64>,
    confirm_delete: Option<(i64, String)>,
    /// DNS servers as typed, and as stored (the field follows the DB until the user edits it).
    dns_text: String,
    dns_saved: String,
    /// Looked-up variables per domain: (key, value) in `dns_resolve::VARIABLE_KEYS` order.
    vars: HashMap<i64, Vec<(String, String)>>,
    resolving: Option<(i64, ResolveRx)>,
}

impl State {
    /// Closes the add form. Escape keeps the typed text (F30); Cancel discards it.
    fn close_add(&mut self, discard: bool) {
        self.adding = false;
        if discard {
            self.draft = Form::default();
        }
    }

    fn reload(&mut self, cx: &mut AppCtx, project_id: i64) {
        let key = (project_id, cx.generation);
        if self.loaded.is_some_and(|(p, _)| p != project_id) {
            *self = State::default();
        }
        if self.loaded != Some(key) {
            self.loaded = Some(key);
            if let Some(list) = cx.report(lib::list(&cx.conn, project_id)) {
                self.domains = list;
            }
            if let Some(servers) = cx.report(dns_resolve::project_servers(&cx.conn, project_id)) {
                let saved = servers.join(", ");
                if self.dns_text == self.dns_saved {
                    self.dns_text = saved.clone();
                }
                self.dns_saved = saved;
            }
            self.vars.clear();
            for d in &self.domains {
                let Some(vars) = cx.report(variables::list_in_domain(&cx.conn, project_id, d.id)) else { continue };
                let vals = dns_resolve::VARIABLE_KEYS
                    .iter()
                    .filter_map(|k| vars.iter().find(|v| v.key == *k && v.host_id.is_none()).map(|v| (k.to_string(), rustabars::templating::value_text(&v.value))))
                    .filter(|(_, v)| !v.is_empty())
                    .collect();
                self.vars.insert(d.id, vals);
            }
        }
    }

    /// Looks the domain up on the project's DNS servers off the UI thread; see [`Self::poll_resolve`].
    fn start_resolve(&mut self, cx: &AppCtx, ctx: &egui::Context, project_id: i64, domain_id: i64, name: String) {
        if self.resolving.is_some() {
            return; // one lookup at a time
        }
        let (tx, rx) = mpsc::channel();
        let (db_file, ctx) = (cx.paths.db_file(), ctx.clone());
        cx.rt.spawn_blocking(move || {
            let r = rustabars::db::open(&db_file).and_then(|c| {
                let servers = dns_resolve::project_servers(&c, project_id)?;
                let r = dns_resolve::lookup(&name, &servers, &dns_resolve::SYSTEM);
                if let Ok(info) = &r {
                    dns_resolve::apply(&c, domain_id, info)?;
                }
                Ok(dns_resolve::summary(&name, &r))
            });
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.resolving = Some((domain_id, rx));
    }

    fn poll_resolve(&mut self, cx: &mut AppCtx) {
        let Some((id, rx)) = &self.resolving else { return };
        let r = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("lookup stopped unexpectedly")),
        };
        let id = *id;
        self.resolving = None;
        match r {
            Ok(Ok(line)) => {
                cx.info(format!("DNS: {line}"));
                self.expanded.insert(id);
                self.loaded = None;
                cx.generation += 1;
            }
            Ok(Err(e)) => cx.toasts.push(format!("DNS lookup failed for {e}")),
            Err(e) => cx.toasts.push(format!("DNS lookup failed: {e:#}")),
        }
    }
}

fn shows_parent(trust: &str) -> bool {
    matches!(trust, "child" | "forest_trust" | "external")
}

fn trust_label(trust: &str) -> String {
    trust.replacen('_', " ", 1)
}

fn children_text(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "(1 child)".into(),
        n => format!("({n} children)"),
    }
}

fn delete_text(name: &str) -> String {
    format!("Delete domain \"{name}\"? Variables and checklists linked to this domain will be unlinked.")
}

fn child_count(domains: &[AdDomain], id: i64) -> usize {
    domains.iter().filter(|c| c.parent_domain_id == Some(id)).count()
}

fn parent_name<'a>(domains: &'a [AdDomain], d: &AdDomain) -> Option<&'a str> {
    let pid = d.parent_domain_id?;
    domains.iter().find(|p| p.id == pid).map(|p| p.name.as_str())
}

/// Parent choices: every domain, except the one being edited.
fn parent_options(domains: &[AdDomain], editing: Option<i64>) -> Vec<(i64, String)> {
    domains.iter().filter(|d| Some(d.id) != editing).map(|d| (d.id, d.name.clone())).collect()
}

fn chip(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    ui.label(RichText::new(text).small().color(fg).background_color(bg));
}

fn trust_chip(ui: &mut egui::Ui, trust: &str) {
    let (fg, bg) = match trust {
        "parent" => (Color32::from_rgb(251, 191, 36), Color32::from_rgba_unmultiplied(245, 158, 11, 38)),
        "child" => (Color32::from_rgb(96, 165, 250), Color32::from_rgba_unmultiplied(59, 130, 246, 38)),
        "forest_trust" => (Color32::from_rgb(74, 222, 128), Color32::from_rgba_unmultiplied(34, 197, 94, 38)),
        _ => (Color32::GRAY, Color32::from_gray(50)),
    };
    chip(ui, &trust_label(trust), fg, bg);
}

/// The two-column field grid shared by the add and edit forms.
fn form_ui(
    ui: &mut egui::Ui,
    salt: &str,
    form: &mut Form,
    parents: &[(i64, String)],
    parent_hint: &str,
    focus_name: &mut bool,
) {
    let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
        ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(240.0))
    };
    egui::Grid::new((salt, "grid")).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
        let r = field(ui, &mut form.name, "Domain Name (e.g. corp.local)");
        if std::mem::take(focus_name) {
            r.request_focus();
        }
        field(ui, &mut form.netbios_name, "NetBIOS Name (e.g. CORP)");
        ui.end_row();
        field(ui, &mut form.dc_ip, "DC IP Address");
        field(ui, &mut form.dc_fqdn, "DC FQDN (e.g. dc01.corp.local)");
        ui.end_row();
        let shown = TRUST_TYPES.iter().find(|(v, _)| *v == form.trust_type).map_or("None", |(_, l)| l);
        egui::ComboBox::from_id_salt((salt, "trust")).selected_text(shown).width(240.0).show_ui(ui, |ui| {
            for (value, label) in TRUST_TYPES {
                ui.selectable_value(&mut form.trust_type, value.to_string(), label);
            }
        });
        if shows_parent(&form.trust_type) {
            let current = parents.iter().find(|(id, _)| Some(*id) == form.parent_domain_id);
            let text = current.map_or(parent_hint, |(_, n)| n.as_str());
            egui::ComboBox::from_id_salt((salt, "parent")).selected_text(text).width(240.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut form.parent_domain_id, None, parent_hint);
                for (id, name) in parents {
                    ui.selectable_value(&mut form.parent_domain_id, Some(*id), name);
                }
            });
        }
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.add(egui::TextEdit::singleline(&mut form.description).hint_text("Description (optional)").desired_width(f32::INFINITY));
}

enum Action {
    Toggle(i64),
    Edit(i64),
    Delete(i64, String),
    SaveEdit(i64),
    CancelEdit,
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    st.reload(cx, project_id);
    st.poll_resolve(cx);
    let ctx = ui.ctx().clone();
    // Snapshot before drawing: egui closes a popup on Escape during the frame, so checking
    // afterwards would let that same Escape also close the form.
    let popup_open = egui::Popup::is_any_open(&ctx);
    let modal_open = ctx.memory(|m| m.top_modal_layer()).is_some();

    ui.horizontal(|ui| {
        ui.heading("AD Domains");
        ui.weak(format!("({})", st.domains.len()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("+ Add Domain").clicked() {
                st.adding = true;
                st.focus_name = true;
            }
        });
    });
    ui.add_space(4.0);
    dns_row(st, cx, ui, project_id);
    ui.add_space(4.0);

    let domains = std::mem::take(&mut st.domains);
    let mut changed = false;
    let mut resolve: Option<(i64, String)> = None;
    let has_dns = !st.dns_saved.is_empty();

    if st.adding {
        let parents = parent_options(&domains, None);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("New AD Domain").strong());
            form_ui(ui, "ad-new", &mut st.draft, &parents, "Parent Domain (optional)", &mut st.focus_name);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(st.draft.can_create(), egui::Button::new("Create")).clicked() {
                    let name = st.draft.name.clone();
                    match lib::create(&cx.conn, project_id, &st.draft.to_fields()) {
                        Ok(id) => {
                            // Python's create endpoint auto-imports domain defaults; a failure
                            // is reported but the domain stays.
                            if let Err(e) = project_setup::auto_import_for_domain(&cx.conn, project_id, id) {
                                cx.toasts.push(format!("Domain defaults import failed: {e:#}"));
                            }
                            cx.info(format!("Domain \"{name}\" added"));
                            if has_dns {
                                resolve = Some((id, name.clone()));
                            }
                            st.close_add(true);
                            changed = true;
                        }
                        Err(e) => cx.toasts.push(format!("Failed to create domain: {e:#}")),
                    }
                }
                if ui.button("Cancel").clicked() {
                    st.close_add(true);
                }
            });
        });
        ui.add_space(6.0);
    }

    if domains.is_empty() && !st.adding {
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            ui.weak("No AD domains configured. Add domains to scope variables and checklists per domain.");
        });
    }

    let mut action = None;
    for d in &domains {
        let expanded = st.expanded.contains(&d.id);
        let is_editing = st.editing.as_ref().is_some_and(|(id, _)| *id == d.id);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let arrow = if expanded { "v" } else { ">" };
                if ui.add(egui::Button::new(arrow).frame(false)).clicked() {
                    action = Some(Action::Toggle(d.id));
                }
                let title = ui.add(egui::Label::new(RichText::new(&d.name).strong()).sense(egui::Sense::click()));
                if title.clicked() {
                    action = Some(Action::Toggle(d.id));
                }
                if let Some(nb) = d.netbios_name.as_deref().filter(|s| !s.is_empty()) {
                    chip(ui, nb, Color32::GRAY, Color32::from_gray(50));
                }
                if let Some(t) = d.trust_type.as_deref().filter(|s| !s.is_empty()) {
                    trust_chip(ui, t);
                }
                if let Some(p) = parent_name(&domains, d) {
                    ui.weak(format!("-> {p}"));
                }
                let n = child_count(&domains, d.id);
                if n > 0 {
                    ui.weak(children_text(n));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Delete").clicked() {
                        action = Some(Action::Delete(d.id, d.name.clone()));
                    }
                    if ui.button("Edit").clicked() {
                        action = Some(Action::Edit(d.id));
                    }
                    if st.resolving.as_ref().is_some_and(|(id, _)| *id == d.id) {
                        ui.spinner();
                    } else {
                        let b = ui.add_enabled(has_dns && st.resolving.is_none(), egui::Button::new("Resolve"));
                        let b = b.on_hover_text("Look up the PDC and DCs on the project's DNS servers").on_disabled_hover_text("Set the DNS servers above first");
                        if b.clicked() {
                            resolve = Some((d.id, d.name.clone()));
                        }
                    }
                });
            });
            if expanded && !is_editing {
                ui.separator();
                let dash = |v: &Option<String>| v.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "\u{2014}".into());
                egui::Grid::new(("ad-detail", d.id)).num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.weak("DC IP:");
                        ui.monospace(dash(&d.dc_ip));
                    });
                    ui.horizontal(|ui| {
                        ui.weak("DC FQDN:");
                        ui.monospace(dash(&d.dc_fqdn));
                    });
                    ui.end_row();
                });
                if let Some(desc) = d.description.as_deref().filter(|s| !s.is_empty()) {
                    ui.horizontal(|ui| {
                        ui.weak("Description:");
                        ui.label(desc);
                    });
                }
                domain_vars(ui, d.id, st.vars.get(&d.id).map_or(&[][..], Vec::as_slice), domains.len() == 1);
            }
            if let Some((_, form)) = st.editing.as_mut().filter(|(id, _)| *id == d.id) {
                ui.separator();
                let parents = parent_options(&domains, Some(d.id));
                form_ui(ui, &format!("ad-edit-{}", d.id), form, &parents, "Parent Domain", &mut false);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        action = Some(Action::SaveEdit(d.id));
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(Action::CancelEdit);
                    }
                });
            }
        });
        ui.add_space(4.0);
    }

    match action {
        Some(Action::Toggle(id)) => {
            if !st.expanded.remove(&id) {
                st.expanded.insert(id);
            }
        }
        Some(Action::Edit(id)) => {
            if let Some(d) = domains.iter().find(|d| d.id == id) {
                st.editing = Some((id, Form::from_domain(d)));
            }
        }
        Some(Action::CancelEdit) => st.editing = None,
        Some(Action::Delete(id, name)) => st.confirm_delete = Some((id, name)),
        Some(Action::SaveEdit(id)) => {
            if let Some((_, form)) = &st.editing {
                match lib::update(&cx.conn, id, &form.to_fields()) {
                    Ok(()) => {
                        cx.info("Domain updated");
                        st.editing = None;
                        changed = true;
                    }
                    Err(e) => cx.toasts.push(format!("Failed to update domain: {e:#}")),
                }
            }
        }
        None => {}
    }

    if let Some((id, name)) = st.confirm_delete.clone()
        && let Some(yes) = widgets::confirm(&ctx, &format!("ad-domain-delete-{id}"), &delete_text(&name))
    {
        st.confirm_delete = None;
        if yes {
            match lib::delete(&cx.conn, id) {
                Ok(()) => {
                    cx.info("Domain deleted");
                    st.expanded.remove(&id);
                    if st.editing.as_ref().is_some_and(|(e, _)| *e == id) {
                        st.editing = None;
                    }
                    changed = true;
                }
                Err(e) => cx.toasts.push(format!("Failed to delete domain: {e:#}")),
            }
        }
    }

    // F30: Escape closes the open form (the add draft is kept). Only when the form is the
    // topmost thing: no popup and no modal (e.g. the delete confirmation) was open this frame.
    let form_open = st.adding || st.editing.is_some();
    if form_open && !popup_open && !modal_open && st.confirm_delete.is_none() && widgets::esc_pressed(&ctx) {
        st.close_add(false);
        st.editing = None;
    }

    st.domains = domains;
    if let Some((id, name)) = resolve {
        st.start_resolve(cx, &ctx, project_id, id, name);
    }
    if changed {
        st.loaded = None;
        cx.generation += 1;
        ctx.request_repaint();
    }
}

/// The project's DNS servers, editable; saved to the `dns_servers` variable.
fn dns_row(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui, project_id: i64) {
    let parsed = dns_resolve::parse_servers(&st.dns_text);
    ui.horizontal(|ui| {
        ui.label("DNS Servers");
        let edit = ui.add(egui::TextEdit::singleline(&mut st.dns_text).hint_text("e.g., 10.0.0.53, 10.0.0.54").desired_width(240.0));
        let dirty = st.dns_text != st.dns_saved;
        let save = ui.add_enabled(dirty && parsed.is_ok(), egui::Button::new("Save")).clicked()
            || (dirty && parsed.is_ok() && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        ui.weak("{dns_servers}").on_hover_text("Available in commands as {dns_servers}");
        if save
            && let Ok(servers) = &parsed
            && cx.report(dns_resolve::set_project_servers(&cx.conn, project_id, servers)).is_some()
        {
            cx.info("DNS servers saved");
            st.dns_text = servers.join(", ");
            st.dns_saved = st.dns_text.clone();
            st.loaded = None;
            cx.generation += 1;
        }
    });
    if let Err(e) = parsed {
        ui.colored_label(ui.visuals().error_fg_color, e.to_string());
    }
}

/// The looked-up values of a domain with the placeholder each is used by (click copies it).
fn domain_vars(ui: &mut egui::Ui, id: i64, vars: &[(String, String)], only_domain: bool) {
    ui.add_space(4.0);
    if vars.is_empty() {
        ui.weak("Not looked up yet: set the DNS servers and press Resolve.");
        return;
    }
    let scope = if only_domain { "Use in commands (also project-wide while this is the only domain):" } else { "Use in commands of this domain's checklists and flows:" };
    ui.weak(scope);
    egui::Grid::new(("ad-vars", id)).num_columns(2).spacing([16.0, 2.0]).show(ui, |ui| {
        for (k, v) in vars {
            let ph = format!("{{{k}}}");
            let r = ui.add(egui::Label::new(RichText::new(&ph).monospace().color(Color32::from_rgb(0x38, 0xBD, 0xF8))).sense(egui::Sense::click()));
            if r.on_hover_text("Click to copy").clicked() {
                ui.ctx().copy_text(ph);
            }
            ui.add(egui::Label::new(RichText::new(v).monospace()).truncate());
            ui.end_row();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustabars::ad_domains as lib;
    use serde_json::json;

    fn mem() -> rusqlite::Connection {
        let c = rustabars::db::open_memory().unwrap();
        c.execute("INSERT INTO projects (name) VALUES ('p')", []).unwrap();
        c
    }

    fn domain(id: i64, name: &str, trust: Option<&str>, parent: Option<i64>) -> AdDomain {
        let c = mem();
        let first = lib::create(&c, 1, &json!({"name": name})).unwrap();
        let mut d = lib::get(&c, first).unwrap();
        d.id = id;
        d.trust_type = trust.map(String::from);
        d.parent_domain_id = parent;
        d
    }

    #[test]
    fn manager_form_and_actions() {
        // Parent select only for child / forest_trust / external.
        for (t, shown) in [
            ("", false),
            ("parent", false),
            ("shortcut", false),
            ("child", true),
            ("forest_trust", true),
            ("external", true),
        ] {
            assert_eq!(shows_parent(t), shown, "{t}");
        }
        assert_eq!(trust_label("forest_trust"), "forest trust");
        assert_eq!(trust_label("parent"), "parent");
        assert_eq!(children_text(0), "");
        assert_eq!(children_text(1), "(1 child)");
        assert_eq!(children_text(3), "(3 children)");
        assert!(delete_text("corp.local").contains("\"corp.local\""));
        assert!(delete_text("x").ends_with("will be unlinked."));

        // Create: name required, blank optionals become NULL.
        let mut form = Form::default();
        assert!(!form.can_create());
        form.name = "corp.local".into();
        form.dc_ip = "10.0.0.5".into();
        assert!(form.can_create());
        let c = mem();
        let id = lib::create(&c, 1, &form.to_fields()).unwrap();
        let d = lib::get(&c, id).unwrap();
        assert_eq!(d.name, "corp.local");
        assert_eq!(d.dc_ip.as_deref(), Some("10.0.0.5"));
        assert_eq!(
            (d.netbios_name, d.dc_fqdn, d.description, d.trust_type, d.parent_domain_id),
            (None, None, None, None, None)
        );

        // Edit form round-trips and clearing a field stores NULL.
        let mut edit = Form::from_domain(&lib::get(&c, id).unwrap());
        assert_eq!(edit.dc_ip, "10.0.0.5");
        edit.dc_ip.clear();
        edit.trust_type = "child".into();
        lib::update(&c, id, &edit.to_fields()).unwrap();
        let d = lib::get(&c, id).unwrap();
        assert_eq!((d.dc_ip, d.trust_type.as_deref()), (None, Some("child")));

        // Parent options: all domains when adding, all but itself when editing.
        let doms = vec![domain(1, "a", None, None), domain(2, "b", Some("child"), Some(1))];
        assert_eq!(parent_options(&doms, None).len(), 2);
        assert_eq!(parent_options(&doms, Some(1)), vec![(2, "b".to_string())]);
        assert_eq!(child_count(&doms, 1), 1);
        assert_eq!(parent_name(&doms, &doms[1]), Some("a"));
        assert_eq!(parent_name(&doms, &doms[0]), None);
    }

    #[test]
    fn draft_survives_escape_but_not_cancel() {
        let mut st = State { adding: true, ..State::default() };
        st.draft.name = "typed.local".into();
        st.close_add(false);
        assert!(!st.adding);
        assert_eq!(st.draft.name, "typed.local");
        st.adding = true;
        st.close_add(true);
        assert!(st.draft.name.is_empty());
    }
}
