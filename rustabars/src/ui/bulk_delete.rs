//! Bulk delete modal. Owned by Task 28.
//!
//! Port of `BulkDeleteModal.jsx`: a checklist of rows (groups may carry child items),
//! "Select all" selects parents only, a ticked parent takes its children with it, a
//! confirm question, then every selection is deleted for good. Failures are counted and
//! swallowed; the modal always closes with `Some(true)` afterwards so the caller refetches.

use super::AppCtx;
use super::widgets;
use eframe::egui;
use rustabars::{ad_domains, checklists, flows, variables};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashSet;
use std::sync::mpsc;

/// What the ids refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkKind {
    /// Checklist item ids (no children).
    // Not opened by any screen yet (the project bulk bar deletes items itself); kept for parity.
    #[allow(dead_code)]
    ChecklistItems,
    /// Checklist group ids; a project group shows its items as children.
    ChecklistGroups,
    Flows,
    /// Project variable ids; the domain name is shown as the row's subtitle.
    Variables,
    /// Library variable ids (Library page).
    LibraryVariables,
}

#[derive(Debug, Clone, PartialEq)]
struct Child {
    id: i64,
    label: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    label: String,
    sub: Option<String>,
    children: Vec<Child>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Row(i64),
    Child(i64),
}

/// What a confirmed selection deletes: parent ids, plus child ids whose parent is not selected.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    parents: Vec<i64>,
    children: Vec<i64>,
}

pub struct BulkDelete {
    title: String,
    ids: Vec<i64>,
    kind: BulkKind,
    /// Loaded on the first `show`.
    rows: Option<Vec<Row>>,
    sel: HashSet<Key>,
    confirming: bool,
    /// Failure count of the running delete.
    running: Option<mpsc::Receiver<usize>>,
}

impl BulkDelete {
    pub fn new(title: &str, ids: Vec<i64>, kind: BulkKind) -> Self {
        Self { title: title.into(), ids, kind, rows: None, sel: HashSet::new(), confirming: false, running: None }
    }

    /// Draws the modal. `Some(true)`: delete finished (refetch); `Some(false)`: cancelled.
    pub fn show(&mut self, cx: &mut AppCtx, ctx: &egui::Context) -> Option<bool> {
        if self.rows.is_none() {
            let rows = load_rows(&cx.conn, self.kind, &self.ids);
            self.rows = Some(cx.report(rows).unwrap_or_default());
        }
        if let Some(rx) = &self.running {
            match rx.try_recv() {
                Ok(fail) => {
                    if fail > 0 {
                        cx.toasts.push(format!("{fail} failed"));
                    } else {
                        cx.info("Deleted");
                    }
                    cx.generation += 1;
                    return Some(true);
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint(),
                Err(mpsc::TryRecvError::Disconnected) => {
                    cx.toasts.push("Delete stopped unexpectedly".into());
                    cx.generation += 1; // part of the selection may be gone
                    return Some(true);
                }
            }
        }
        let busy = self.running.is_some();
        let rows = self.rows.take().unwrap_or_default();
        let mut close = false;
        let mut start = false;
        let max_h = ctx.content_rect().height() * 0.6;
        let r = egui::Modal::new(egui::Id::unique(("bulk_delete", self.title.as_str()))).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.horizontal(|ui| {
                ui.heading(&self.title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!busy, egui::Button::new("X")).clicked() {
                        close = true;
                    }
                });
            });
            let all_on = all_selected(&rows, &self.sel);
            let mut all = all_on;
            if ui.add_enabled(!busy, egui::Checkbox::new(&mut all, "Select all")).changed() {
                set_all(&rows, &mut self.sel, !all_on);
            }
            egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| ui.weak("Nothing to delete"));
                    ui.add_space(16.0);
                }
                for row in &rows {
                    row_ui(ui, row, &mut self.sel, !busy);
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                    close = true;
                }
                if busy {
                    ui.spinner();
                } else if ui.add_enabled(!self.sel.is_empty(), egui::Button::new(format!("Delete Selected ({})", self.sel.len()))).clicked() {
                    start = true;
                }
            });
        });
        self.rows = Some(rows);
        // Escape closes only when no confirm question or running delete owns it (F30).
        if r.is_top_modal && !r.any_popup_open && !self.confirming && !busy && widgets::esc_pressed(ctx) {
            close = true;
        }
        if start {
            self.confirming = true;
        }
        if self.confirming {
            match widgets::confirm(ctx, "bulk_delete", &format!("Delete {} selected?", self.sel.len())) {
                Some(true) => {
                    self.confirming = false;
                    self.start_delete(cx, ctx);
                }
                Some(false) => self.confirming = false,
                None => {}
            }
        }
        close.then_some(false)
    }

    /// Hard-deletes the selection in the background, on its own connection.
    fn start_delete(&mut self, cx: &AppCtx, ctx: &egui::Context) {
        let plan = plan(self.rows.as_deref().unwrap_or_default(), &self.sel);
        let (tx, rx) = mpsc::channel();
        let (db_file, kind, ctx) = (cx.paths.db_file(), self.kind, ctx.clone());
        cx.rt.spawn_blocking(move || {
            let fail = match rustabars::db::open(&db_file) {
                Ok(c) => run(&c, kind, &plan),
                Err(_) => plan.parents.len() + plan.children.len(),
            };
            let _ = tx.send(fail);
            ctx.request_repaint();
        });
        self.running = Some(rx);
    }
}

fn row_ui(ui: &mut egui::Ui, row: &Row, sel: &mut HashSet<Key>, enabled: bool) {
    let mut on = sel.contains(&Key::Row(row.id));
    ui.horizontal(|ui| {
        if ui.add_enabled(enabled, egui::Checkbox::new(&mut on, &row.label)).changed() {
            toggle(sel, Key::Row(row.id));
        }
        if let Some(sub) = &row.sub {
            ui.weak(sub);
        }
    });
    for child in &row.children {
        // A ticked parent shows its children ticked and locked.
        let mut checked = on || sel.contains(&Key::Child(child.id));
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            if ui.add_enabled(enabled && !on, egui::Checkbox::new(&mut checked, &child.label)).changed() {
                toggle(sel, Key::Child(child.id));
            }
        });
    }
}

fn toggle(sel: &mut HashSet<Key>, k: Key) {
    if !sel.remove(&k) {
        sel.insert(k);
    }
}

fn all_selected(rows: &[Row], sel: &HashSet<Key>) -> bool {
    !rows.is_empty() && rows.iter().all(|r| sel.contains(&Key::Row(r.id)))
}

/// Select all ticks every parent; deselecting clears everything, children included.
fn set_all(rows: &[Row], sel: &mut HashSet<Key>, on: bool) {
    sel.clear();
    if on {
        sel.extend(rows.iter().map(|r| Key::Row(r.id)));
    }
}

fn plan(rows: &[Row], sel: &HashSet<Key>) -> Plan {
    let mut p = Plan::default();
    for r in rows {
        if sel.contains(&Key::Row(r.id)) {
            p.parents.push(r.id); // children die with the parent
            continue;
        }
        p.children.extend(r.children.iter().filter(|c| sel.contains(&Key::Child(c.id))).map(|c| c.id));
    }
    p
}

/// Permanently deletes the plan and returns how many deletions failed.
fn run(c: &Connection, kind: BulkKind, plan: &Plan) -> usize {
    let missed = |asked: usize, done: anyhow::Result<usize>| asked - done.unwrap_or(0).min(asked);
    let each = |ids: &[i64], f: &dyn Fn(i64) -> anyhow::Result<()>| ids.iter().filter(|&&id| f(id).is_err()).count();
    let (n_parents, n_children) = (plan.parents.len(), plan.children.len());
    match kind {
        BulkKind::ChecklistItems => missed(n_parents, checklists::bulk_delete_items(c, &plan.parents, true)),
        BulkKind::ChecklistGroups => {
            missed(n_parents, checklists::bulk_delete(c, &plan.parents, true))
                + missed(n_children, checklists::bulk_delete_items(c, &plan.children, true))
        }
        BulkKind::Flows => each(&plan.parents, &|id| flows::delete(c, id)),
        BulkKind::Variables => each(&plan.parents, &|id| variables::delete(c, id)),
        BulkKind::LibraryVariables => each(&plan.parents, &|id| variables::library_delete(c, id)),
    }
}

/// Labels for `ids`; ids that no longer exist are skipped.
fn load_rows(c: &Connection, kind: BulkKind, ids: &[i64]) -> anyhow::Result<Vec<Row>> {
    let row = |id, label: String, sub, children| Row { id, label, sub, children };
    let mut rows = Vec::new();
    let library_vars = if kind == BulkKind::LibraryVariables { variables::library_list(c)? } else { vec![] };
    for &id in ids {
        match kind {
            BulkKind::ChecklistItems => {
                if let Ok(v) = checklists::get_item(c, id) {
                    rows.push(row(id, v.item.name, None, vec![]));
                }
            }
            BulkKind::ChecklistGroups => {
                if let Ok(g) = checklists::get_group(c, id) {
                    // Library templates are listed flat, project groups show their items.
                    let children = match g.project_id {
                        Some(_) => checklists::list_items(c, id)?
                            .into_iter()
                            .map(|v| Child { id: v.item.id, label: v.item.name })
                            .collect(),
                        None => vec![],
                    };
                    rows.push(row(id, g.name, None, children));
                }
            }
            BulkKind::Flows => {
                if let Ok(f) = flows::get(c, id) {
                    rows.push(row(id, f.flow.name, None, vec![]));
                }
            }
            BulkKind::Variables => {
                let found: Option<(String, Option<i64>)> = c
                    .query_row("SELECT \"key\", ad_domain_id FROM project_variables WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                if let Some((key, domain)) = found {
                    let sub = domain.and_then(|d| ad_domains::get(c, d).ok()).map(|d| d.name);
                    rows.push(row(id, key, sub, vec![]));
                }
            }
            BulkKind::LibraryVariables => {
                if let Some(v) = library_vars.iter().find(|v| v.id == id) {
                    rows.push(row(id, v.key.clone(), None, vec![]));
                }
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    fn row(id: i64, kids: &[i64]) -> Row {
        Row { id, label: format!("r{id}"), sub: None, children: kids.iter().map(|&k| Child { id: k, label: format!("c{k}") }).collect() }
    }

    fn test_db() -> Connection {
        rustabars::db::open_memory().expect("memory db")
    }

    fn project(c: &Connection) -> i64 {
        c.execute("INSERT INTO projects (name) VALUES ('P')", []).unwrap();
        c.last_insert_rowid()
    }

    fn group_with_items(c: &Connection, project_id: Option<i64>, name: &str, items: &[&str]) -> (i64, Vec<i64>) {
        let g = checklists::create_group(c, project_id, &json!({"name": name})).unwrap();
        let ids = items
            .iter()
            .map(|n| checklists::create_item(c, g, &json!({"name": n, "command_template": "echo"})).unwrap())
            .collect();
        (g, ids)
    }

    #[test]
    fn select_all_picks_parents_only_and_toggles_off() {
        let rows = vec![row(1, &[10, 11]), row(2, &[])];
        let mut sel = HashSet::new();
        assert!(!all_selected(&rows, &sel));
        set_all(&rows, &mut sel, true);
        assert_eq!(sel, HashSet::from([Key::Row(1), Key::Row(2)]));
        assert!(all_selected(&rows, &sel));
        set_all(&rows, &mut sel, false);
        assert!(sel.is_empty());
        assert!(!all_selected(&[], &sel), "no rows is never all selected");
    }

    #[test]
    fn plan_skips_children_of_selected_parent() {
        let rows = vec![row(1, &[10, 11]), row(2, &[20, 21])];
        let sel = HashSet::from([Key::Row(1), Key::Child(10), Key::Child(21)]);
        assert_eq!(plan(&rows, &sel), Plan { parents: vec![1], children: vec![21] });
    }

    #[test]
    fn selection_and_sequential_delete_counts_failures() {
        let c = test_db();
        let p = project(&c);
        let (g1, items1) = group_with_items(&c, Some(p), "G1", &["a", "b"]);
        let (g2, items2) = group_with_items(&c, Some(p), "G2", &["c"]);
        let rows = load_rows(&c, BulkKind::ChecklistGroups, &[g1, g2, 9999]).unwrap();
        assert_eq!(rows.len(), 2, "missing id skipped");
        assert_eq!(rows[0].children.len(), 2);
        assert_eq!(rows[0].label, "G1");

        // G1 selected whole, one item of G2 alone, plus an item that vanished meanwhile.
        let sel = HashSet::from([Key::Row(g1), Key::Child(items2[0]), Key::Child(items1[0])]);
        let mut plan = plan(&rows, &sel);
        assert_eq!(plan.parents, vec![g1]);
        plan.children.push(8888); // already gone: counted as a failure, others still run
        assert_eq!(run(&c, BulkKind::ChecklistGroups, &plan), 1);
        assert!(checklists::get_group(&c, g1).is_err());
        assert!(checklists::get_item(&c, items2[0]).is_err());
        assert!(checklists::get_group(&c, g2).is_ok());

        // Flows and variables delete one by one; a failure does not stop the rest.
        c.execute("INSERT INTO flows (project_id, name) VALUES (?1, 'F')", [p]).unwrap();
        let f = c.last_insert_rowid();
        let plan = Plan { parents: vec![7777, f], children: vec![] };
        assert_eq!(run(&c, BulkKind::Flows, &plan), 1);
        assert!(flows::get(&c, f).is_err());
    }

    #[test]
    fn bulk_delete_is_hard_delete() {
        let c = test_db();
        let p = project(&c);
        let (g, items) = group_with_items(&c, Some(p), "G", &["a", "b"]);
        // Items: hard delete removes the row (a soft delete would only set is_trashed).
        let plan = Plan { parents: vec![items[0]], children: vec![] };
        assert_eq!(run(&c, BulkKind::ChecklistItems, &plan), 0);
        let n: i64 = c.query_row("SELECT COUNT(*) FROM checklist_items WHERE id = ?1", [items[0]], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        // Groups too, with the remaining item.
        let plan = Plan { parents: vec![g], children: vec![] };
        assert_eq!(run(&c, BulkKind::ChecklistGroups, &plan), 0);
        let n: i64 = c.query_row("SELECT COUNT(*) FROM checklist_groups WHERE id = ?1", [g], |r| r.get(0)).unwrap();
        let m: i64 = c.query_row("SELECT COUNT(*) FROM checklist_items WHERE id = ?1", [items[1]], |r| r.get(0)).unwrap();
        assert_eq!((n, m), (0, 0));
    }

    #[test]
    fn variable_rows_show_domain_and_delete() {
        let c = test_db();
        let p = project(&c);
        let d = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
        let v1 = variables::upsert(&c, p, "k1", &json!("x"), "string", None, Some(d)).unwrap();
        let v2 = variables::upsert(&c, p, "k2", &json!("y"), "string", None, None).unwrap();
        let rows = load_rows(&c, BulkKind::Variables, &[v1, v2]).unwrap();
        assert_eq!((rows[0].label.as_str(), rows[0].sub.as_deref()), ("k1", Some("corp.local")));
        assert_eq!(rows[1].sub, None);
        let plan = Plan { parents: vec![v1, v2], children: vec![] };
        assert_eq!(run(&c, BulkKind::Variables, &plan), 0);
        c.execute("INSERT INTO library_variables (\"key\", value, var_type) VALUES ('lk', '\"v\"', 'string')", params![]).unwrap();
        let lv = c.last_insert_rowid();
        let rows = load_rows(&c, BulkKind::LibraryVariables, &[lv]).unwrap();
        assert_eq!(rows[0].label, "lk");
    }

    #[test]
    fn library_groups_are_flat() {
        let c = test_db();
        let (g, _) = group_with_items(&c, None, "Template", &["a"]);
        let rows = load_rows(&c, BulkKind::ChecklistGroups, &[g]).unwrap();
        assert!(rows[0].children.is_empty());
    }

    fn test_cx(rt: &tokio::runtime::Runtime) -> AppCtx {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("rustabars-bulk-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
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
            nav: super::super::Nav::Dashboard,
            generation: 0,
            open_tab: None,
            live: Default::default(),
            toasts: vec![],
        }
    }

    fn frame(ctx: &egui::Context, esc: bool, cx: &mut AppCtx, m: &mut BulkDelete) -> Option<bool> {
        let mut input = egui::RawInput::default();
        if esc {
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut result = None;
        let mut out = ctx.run_ui(input, |ui| result = m.show(cx, ui.ctx()));
        out.textures_delta.clear();
        result
    }

    #[test]
    fn modal_escape_cancels_and_delete_finishes() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut cx = test_cx(&rt);
        let p = project(&cx.conn);
        let a = variables::upsert(&cx.conn, p, "a", &json!(1), "string", None, None).unwrap();
        let b = variables::upsert(&cx.conn, p, "b", &json!(2), "string", None, None).unwrap();
        let ctx = egui::Context::default();

        let mut m = BulkDelete::new("Delete Variables", vec![a, b], BulkKind::Variables);
        assert_eq!(frame(&ctx, false, &mut cx, &mut m), None);
        assert_eq!(m.rows.as_ref().map(Vec::len), Some(2));
        assert_eq!(frame(&ctx, true, &mut cx, &mut m), Some(false), "Escape cancels (F30)");

        // Select all, confirm, delete in the background; the modal closes with Some(true).
        let mut m = BulkDelete::new("Delete Variables", vec![a, b], BulkKind::Variables);
        frame(&ctx, false, &mut cx, &mut m);
        let rows = m.rows.clone().unwrap();
        set_all(&rows, &mut m.sel, true);
        m.start_delete(&cx, &ctx);
        let t0 = std::time::Instant::now();
        let done = loop {
            if let Some(r) = frame(&ctx, false, &mut cx, &mut m) {
                break r;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(10), "delete timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(done);
        assert_eq!(cx.toasts, [format!("{}Deleted", super::super::INFO_PREFIX)]);
        assert_eq!(cx.generation, 1);
        assert!(variables::list(&cx.conn, p).unwrap().is_empty());
    }
}
