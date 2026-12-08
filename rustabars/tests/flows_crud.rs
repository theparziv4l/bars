mod common;

use rusqlite::{Connection, params};
use rustabars::flows::{self, StepInput};
use rustabars::model::{Flow, OnFailure, TargetMode};
use serde_json::{Value, json};

/// A named checklist item in a new group. `project_id` None makes a library template.
fn item(c: &Connection, project_id: Option<i64>, domain: Option<i64>, name: &str) -> i64 {
    c.execute(
        "INSERT INTO checklist_groups (project_id, ad_domain_id, name, is_template) VALUES (?1, ?2, 'G', ?3)",
        params![project_id, domain, project_id.is_none()],
    )
    .unwrap();
    let group = c.last_insert_rowid();
    c.execute(
        "INSERT INTO checklist_items (group_id, name, command_template, output_regex, variables)
         VALUES (?1, ?2, 'echo {target}', '{\"ip\":\"x\",\"port\":\"y\"}', '{\"target\":\"\"}')",
        params![group, name],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn domain(c: &Connection, project_id: i64, name: &str) -> i64 {
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, ?2)", params![project_id, name]).unwrap();
    c.last_insert_rowid()
}

fn step(item_id: i64) -> StepInput {
    StepInput {
        checklist_item_id: item_id,
        input_mapping: json!({}),
        condition: None,
        on_failure: OnFailure::Stop,
        timeout_override: None,
        target_mode: TargetMode::Inherit,
        target_filter: json!({}),
        ui_position: json!({}),
    }
}

fn new_flow(c: &Connection, project_id: Option<i64>, name: &str) -> i64 {
    flows::create(c, project_id, &json!({"name": name, "is_template": project_id.is_none()})).unwrap()
}

/// (item id, order_index) per step, in stored order.
fn orders(c: &Connection, flow: i64) -> Vec<(i64, i64)> {
    flows::get(c, flow).unwrap().steps.iter().map(|(s, i)| (i.id, s.order_index)).collect()
}

fn item_ids(c: &Connection, flow: i64) -> Vec<i64> {
    flows::get(c, flow).unwrap().steps.iter().map(|(_, i)| i.id).collect()
}

fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

#[test]
fn save_longest_path_order() {
    let mut c = common::db();
    let ids: Vec<i64> = ["a", "b", "c", "d", "e"].iter().map(|n| item(&c, None, None, n)).collect();
    let flow = new_flow(&c, None, "f");
    let steps: Vec<StepInput> = ids.iter().map(|i| step(*i)).collect();
    // 0 -> 1 -> 2 -> 3 plus a shortcut 0 -> 3: node 3 sits at depth 3, not 1. Node 4 is unconnected.
    flows::save(&mut c, flow, &steps, &[(0, 1), (1, 2), (2, 3), (0, 3)]).unwrap();
    assert_eq!(orders(&c, flow), vec![(ids[0], 0), (ids[4], 0), (ids[1], 1), (ids[2], 2), (ids[3], 3)]);

    // Edges are stored as depth pairs; other flow_definition keys survive.
    let def = flows::get(&c, flow).unwrap().flow.flow_definition;
    assert_eq!(
        def["edges"],
        json!([{"source": 0, "target": 1}, {"source": 1, "target": 2}, {"source": 2, "target": 3}, {"source": 0, "target": 3}])
    );
    assert_eq!(def["steps"], json!([]), "legacy key written by create is kept");

    // Saving again replaces the steps.
    flows::save(&mut c, flow, &steps[..2], &[(0, 1)]).unwrap();
    assert_eq!(orders(&c, flow), vec![(ids[0], 0), (ids[1], 1)]);
    assert_eq!(count(&c, "flow_steps"), 2);
}

#[test]
fn save_cycle_nodes_go_last_without_edges() {
    let mut c = common::db();
    let ids: Vec<i64> = ["a", "b", "c"].iter().map(|n| item(&c, None, None, n)).collect();
    let flow = new_flow(&c, None, "f");
    let steps: Vec<StepInput> = ids.iter().map(|i| step(*i)).collect();
    flows::save(&mut c, flow, &steps, &[(0, 1), (1, 2), (2, 1)]).unwrap();
    assert_eq!(orders(&c, flow), vec![(ids[0], 0), (ids[1], 999), (ids[2], 999)]);
    // Only the edge between nodes that got a depth is kept; none here (0 -> 1 touches a cycle node).
    assert_eq!(flows::get(&c, flow).unwrap().flow.flow_definition["edges"], json!([]));
    assert!(flows::save(&mut c, flow, &steps, &[(0, 9)]).is_err());
}

#[test]
fn save_keeps_item_name_mapping() {
    let mut c = common::db();
    let a = item(&c, None, None, "Item A");
    let b = item(&c, None, None, "Item B");
    let flow = new_flow(&c, None, "f");
    let mapping = json!({
        "host": "{Item A.ip}",
        "lit": "literal-value",
        "multi": "{target}:{0.port}",
        "latest": "{latest:Item A.ip}",
        "parsed": {"source": "{0.ip}", "parser": "\\d+"},
    });
    let mut second = step(b);
    second.input_mapping = mapping.clone();
    second.condition = Some("\"{0.ip}\" != \"\"".into());
    second.on_failure = OnFailure::Continue;
    second.timeout_override = Some(30);
    second.target_mode = TargetMode::Filtered;
    second.target_filter = json!({"tags": ["web"]});
    second.ui_position = json!({"x": 1.5, "y": 2.0});
    flows::save(&mut c, flow, &[step(a), second], &[(0, 1)]).unwrap();

    let full = flows::get(&c, flow).unwrap();
    let (s, it) = &full.steps[1];
    assert_eq!(it.name, "Item B");
    assert_eq!(s.input_mapping, mapping);
    assert_eq!(s.condition.as_deref(), Some("\"{0.ip}\" != \"\""));
    assert_eq!(s.on_failure, OnFailure::Continue);
    assert_eq!(s.timeout_override, Some(30));
    assert_eq!(s.target_mode, TargetMode::Filtered);
    assert_eq!(s.target_filter, json!({"tags": ["web"]}));
    assert_eq!(s.ui_position, json!({"x": 1.5, "y": 2.0}));
    // Mapping key order is kept as written.
    let raw: String = c.query_row("SELECT input_mapping FROM flow_steps WHERE id = ?1", [s.id], |r| r.get(0)).unwrap();
    assert!(raw.find("host").unwrap() < raw.find("parsed").unwrap());
}

#[test]
fn step_item_scope_guard() {
    let mut c = common::db();
    let p1 = common::seed_project(&c, "p1");
    let p2 = common::seed_project(&c, "p2");
    let own = item(&c, Some(p1), None, "own");
    let other = item(&c, Some(p2), None, "other");
    let lib = item(&c, None, None, "lib");

    let steps = |ids: &[i64]| Value::Array(ids.iter().map(|i| json!({"checklist_item_id": i})).collect());
    let ok = flows::create(&c, Some(p1), &json!({"name": "ok", "steps": steps(&[own, lib])})).unwrap();
    assert_eq!(flows::get(&c, ok).unwrap().steps.len(), 2);
    let err = flows::create(&c, Some(p1), &json!({"name": "bad", "steps": steps(&[other])})).unwrap_err();
    assert!(err.to_string().contains("belongs to another project"), "{err}");
    let err = flows::create(&c, Some(p1), &json!({"name": "bad", "steps": steps(&[9999])})).unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");
    assert!(flows::list(&c, Some(p1)).unwrap().iter().all(|f| f.name != "bad"), "failed create leaves no row");

    assert!(flows::save(&mut c, ok, &[step(other)], &[]).is_err());
    assert_eq!(flows::get(&c, ok).unwrap().steps.len(), 2, "failed save changes nothing");
    flows::save(&mut c, ok, &[step(lib), step(own)], &[]).unwrap();
}

#[test]
fn create_and_get_joined_fields() {
    let c = common::db();
    let a = item(&c, None, None, "A");
    let b = item(&c, None, None, "B");
    let id = flows::create(
        &c,
        None,
        &json!({
            "name": "tpl", "description": "d", "is_template": true, "is_default_import": true,
            "requires_auth": true, "tags": ["x", "y"],
            "steps": [
                {"checklist_item_id": a},
                {"checklist_item_id": b, "order_index": 7, "on_failure": "continue", "target_mode": "all"},
            ],
        }),
    )
    .unwrap();
    let full = flows::get(&c, id).unwrap();
    assert_eq!(full.flow.name, "tpl");
    assert!(full.flow.is_template && full.flow.is_default_import && full.flow.requires_auth);
    assert_eq!(full.flow.tags, json!(["x", "y"]));
    assert_eq!(full.flow.project_id, None);
    assert_eq!(full.steps[0].0.order_index, 0, "falls back to array position");
    assert_eq!(full.steps[1].0.order_index, 7);
    assert_eq!(full.steps[1].0.on_failure, OnFailure::Continue);
    assert_eq!(full.steps[1].0.target_mode, TargetMode::All);
    assert_eq!(full.steps[0].1.command_template, "echo {target}");
    assert_eq!(full.steps[0].1.output_regex["ip"], "x");

    assert!(flows::create(&c, None, &json!({"name": ""})).is_err());
    assert!(flows::create(&c, None, &json!({})).is_err());
    let bad = json!({"name": "n", "steps": [{"checklist_item_id": a, "on_failure": "boom"}]});
    assert!(flows::create(&c, None, &bad).is_err());
    assert!(flows::get(&c, 9999).is_err());
}

#[test]
fn list_flows_scoping() {
    let c = common::db();
    let p1 = common::seed_project(&c, "p1");
    let p2 = common::seed_project(&c, "p2");
    let b_lib = new_flow(&c, None, "b");
    let a_lib = new_flow(&c, None, "a");
    let b2_lib = new_flow(&c, None, "b");
    let in_p1 = new_flow(&c, Some(p1), "p1 flow");
    let in_p2 = new_flow(&c, Some(p2), "p2 flow");
    let ids = |v: Vec<Flow>| v.iter().map(|f| f.id).collect::<Vec<_>>();
    assert_eq!(ids(flows::list(&c, None).unwrap()), vec![a_lib, b_lib, b2_lib]);
    assert_eq!(ids(flows::list(&c, Some(p1)).unwrap()), vec![in_p1]);
    assert_eq!(ids(flows::list(&c, Some(p2)).unwrap()), vec![in_p2]);
}

#[test]
fn ad_domain_name_lookup() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let d = domain(&c, p, "corp.local");
    let f = new_flow(&c, Some(p), "f");
    assert_eq!(flows::ad_domain_name(&c, &flows::get(&c, f).unwrap().flow).unwrap(), None);
    c.execute("UPDATE flows SET ad_domain_id = ?1 WHERE id = ?2", [d, f]).unwrap();
    let flow = flows::get(&c, f).unwrap().flow;
    assert_eq!(flows::ad_domain_name(&c, &flow).unwrap().as_deref(), Some("corp.local"));
}

#[test]
fn update_scalars_keeps_steps() {
    let mut c = common::db();
    let a = item(&c, None, None, "A");
    let f = new_flow(&c, None, "old");
    flows::save(&mut c, f, &[step(a)], &[]).unwrap();
    flows::update(&c, f, &json!({"name": "new", "description": null, "is_default_import": true, "tags": ["t"]})).unwrap();
    let full = flows::get(&c, f).unwrap();
    assert_eq!(full.flow.name, "new");
    assert_eq!(full.flow.description, None);
    assert!(full.flow.is_default_import);
    assert_eq!(full.flow.tags, json!(["t"]));
    assert_eq!(full.steps.len(), 1);
    assert!(flows::update(&c, f, &json!({"name": ""})).is_err());
    assert!(flows::update(&c, 9999, &json!({"name": "x"})).is_err());
}

#[test]
fn delete_cascades() {
    let mut c = common::db();
    let a = item(&c, None, None, "A");
    let f = new_flow(&c, None, "f");
    flows::save(&mut c, f, &[step(a)], &[]).unwrap();
    c.execute("INSERT INTO flow_executions (id, flow_id) VALUES ('fe1', ?1)", [f]).unwrap();
    flows::delete(&c, f).unwrap();
    for t in ["flows", "flow_steps", "flow_executions"] {
        assert_eq!(count(&c, t), 0, "{t}");
    }
    assert_eq!(count(&c, "checklist_items"), 1, "items stay");
    assert!(flows::delete(&c, f).is_err());
}

fn flow_json(names: &[&str]) -> Value {
    json!({
        "name": "imp", "description": "desc", "is_default_import": true, "requires_auth": true,
        "tags": ["t"], "flow_definition": {"edges": [{"source": 0, "target": 1}]},
        "steps": names.iter().enumerate().map(|(i, n)| json!({
            "checklist_item_name": n, "order_index": i, "input_mapping": {"k": "{Y.v}"},
            "condition": null, "on_failure": "continue", "timeout_override": 5,
            "target_mode": "single", "target_filter": {}, "ui_position": {"x": 1, "y": 2},
        })).collect::<Vec<_>>(),
    })
}

#[test]
fn import_resolves_by_name() {
    let c = common::db();
    let p1 = common::seed_project(&c, "p1");
    let p2 = common::seed_project(&c, "p2");
    let lib_x = item(&c, None, None, "X");
    let lib_y = item(&c, None, None, "Y");
    let p1_x = item(&c, Some(p1), None, "X");
    let _p2_z = item(&c, Some(p2), None, "Z");

    // Library import binds library items and keeps the template flags.
    let id = flows::import_json(&c, None, &flow_json(&["X", "Y"])).unwrap();
    let full = flows::get(&c, id).unwrap();
    assert!(full.flow.is_template && full.flow.is_default_import && full.flow.requires_auth);
    assert_eq!(full.flow.flow_definition, json!({"edges": [{"source": 0, "target": 1}]}));
    assert_eq!(item_ids(&c, id), vec![lib_x, lib_y]);
    assert_eq!(full.steps[0].0.on_failure, OnFailure::Continue);
    assert_eq!(full.steps[0].0.target_mode, TargetMode::Single);
    assert_eq!(full.steps[0].0.timeout_override, Some(5));
    assert_eq!(full.steps[0].0.input_mapping, json!({"k": "{Y.v}"}));

    // Z exists only in project 2: a library import skips it; order_index comes from the file.
    let id = flows::import_json(&c, None, &flow_json(&["Z", "X"])).unwrap();
    assert_eq!(orders(&c, id), vec![(lib_x, 1)]);

    // Project import: the project's item first, then library items, never another project's item.
    let id = flows::import_json(&c, Some(p1), &flow_json(&["X", "Y", "Z"])).unwrap();
    let full = flows::get(&c, id).unwrap();
    assert_eq!(item_ids(&c, id), vec![p1_x, lib_y]);
    assert!(!full.flow.is_template && !full.flow.is_default_import && !full.flow.requires_auth);
    assert_eq!(full.flow.project_id, Some(p1));
}

#[test]
fn import_file_warnings_and_validation() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let _x = item(&c, None, None, "X");

    let file = json!({"flows": [flow_json(&["X"]), flow_json(&["Nope"]), flow_json(&[])]});
    let report = flows::import_file(&c, Some(p), None, &file).unwrap();
    assert_eq!(report.count, 1);
    assert_eq!(
        report.warnings,
        vec![
            "Flow 'imp': Step 1 skipped. Item 'Nope' not found.".to_string(),
            "Flow 'imp': No steps could be imported.".to_string(),
            "Flow 'imp': No steps could be imported.".to_string(),
        ]
    );
    assert_eq!(count(&c, "flows"), 3, "flows without steps are still created");

    assert!(flows::import_file(&c, None, None, &json!({"nope": []})).is_err());
    assert!(flows::import_json(&c, None, &json!({"steps": []})).is_err());

    // A bad step value fails the whole import and leaves nothing behind.
    let bad = json!({"flows": [flow_json(&["X"]), {"name": "b", "steps": [{"checklist_item_name": "X", "on_failure": "boom"}]}]});
    let before = count(&c, "flows");
    assert!(flows::import_file(&c, None, None, &bad).is_err());
    assert_eq!(count(&c, "flows"), before);
}

#[test]
fn import_with_domain_prefers_domain_items() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let d = domain(&c, p, "corp.local");
    let plain = item(&c, Some(p), None, "X");
    let in_domain = item(&c, Some(p), Some(d), "X");
    let flow = json!({"name": "f", "steps": [{"checklist_item_name": "X"}]});
    let report = flows::import_file(&c, Some(p), Some(d), &json!({"flows": [flow.clone()]})).unwrap();
    assert_eq!(report.count, 1);
    let id: i64 = c.query_row("SELECT MAX(id) FROM flows", [], |r| r.get(0)).unwrap();
    assert_eq!(flows::get(&c, id).unwrap().flow.ad_domain_id, Some(d));
    assert_eq!(item_ids(&c, id), vec![in_domain]);
    // Without a domain the whole project is searched; on duplicate names the highest item id wins.
    let id = flows::import_json(&c, Some(p), &flow).unwrap();
    assert_eq!(item_ids(&c, id), vec![in_domain]);
    assert_ne!(plain, in_domain);
}

#[test]
fn clone_remaps_items() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let d = domain(&c, p, "corp.local");
    let lib_a = item(&c, None, None, "A");
    let lib_b = item(&c, None, None, "B");
    let lib_c = item(&c, None, None, "C");
    let plain_a = item(&c, Some(p), None, "A");
    let plain_b = item(&c, Some(p), None, "B");
    let dom_a = item(&c, Some(p), Some(d), "A");
    // Another project's clone of B must never be picked.
    let p2 = common::seed_project(&c, "p2");
    let _other_b = item(&c, Some(p2), None, "B");

    let tpl = flows::create(
        &c,
        None,
        &json!({"name": "tpl", "description": "dd", "tags": ["k"], "is_template": true, "is_default_import": true,
                "steps": [
                    {"checklist_item_id": lib_a, "order_index": 0, "input_mapping": {"v": "{Y.z}"}, "condition": "1 == 1",
                     "on_failure": "continue", "timeout_override": 9, "target_mode": "filtered",
                     "target_filter": {"tags": ["web"]}, "ui_position": {"x": 3, "y": 4}},
                    {"checklist_item_id": lib_b, "order_index": 1},
                    {"checklist_item_id": lib_c, "order_index": 2},
                ]}),
    )
    .unwrap();
    flows::update(&c, tpl, &json!({"flow_definition": {"edges": [{"source": 0, "target": 1}]}})).unwrap();

    // Without a domain: the project's items outside any domain.
    let new_id = flows::clone_into_project(&c, tpl, p, None).unwrap();
    let full = flows::get(&c, new_id).unwrap();
    assert_eq!(full.flow.project_id, Some(p));
    assert_eq!(full.flow.ad_domain_id, None);
    assert!(!full.flow.is_template && !full.flow.is_default_import && !full.flow.requires_auth);
    assert_eq!(full.flow.name, "tpl");
    assert_eq!(full.flow.description.as_deref(), Some("dd"));
    assert_eq!(full.flow.tags, json!(["k"]));
    assert_eq!(full.flow.flow_definition, json!({"edges": [{"source": 0, "target": 1}]}));
    assert_eq!(item_ids(&c, new_id), vec![plain_a, plain_b, lib_c], "unmatched C falls back to the template item");
    let s = &full.steps[0].0;
    assert_eq!(s.input_mapping, json!({"v": "{Y.z}"}));
    assert_eq!(s.condition.as_deref(), Some("1 == 1"));
    assert_eq!(s.on_failure, OnFailure::Continue);
    assert_eq!(s.timeout_override, Some(9));
    assert_eq!(s.target_mode, TargetMode::Filtered);
    assert_eq!(s.target_filter, json!({"tags": ["web"]}));
    assert_eq!(s.ui_position, json!({"x": 3, "y": 4}));

    // With a domain: only that domain's items; B has none there and falls back to the template.
    let new_id = flows::clone_into_project(&c, tpl, p, Some(d)).unwrap();
    assert_eq!(flows::get(&c, new_id).unwrap().flow.ad_domain_id, Some(d));
    assert_eq!(item_ids(&c, new_id), vec![dom_a, lib_b, lib_c]);

    // Only library flows can be cloned into a project.
    assert!(flows::clone_into_project(&c, new_id, p, None).is_err());
    assert!(flows::clone_into_project(&c, 9999, p, None).is_err());
}

/// A trashed project item (or an item of a trashed group) is not a clone target.
#[test]
fn clone_skips_trashed_items_and_groups() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let lib_a = item(&c, None, None, "A");
    let lib_b = item(&c, None, None, "B");
    let trashed_item = item(&c, Some(p), None, "A");
    c.execute("UPDATE checklist_items SET is_trashed = 1 WHERE id = ?1", [trashed_item]).unwrap();
    let in_trashed_group = item(&c, Some(p), None, "B");
    c.execute("UPDATE checklist_groups SET is_trashed = 1 WHERE id = (SELECT group_id FROM checklist_items WHERE id = ?1)", [in_trashed_group])
        .unwrap();
    let tpl = flows::create(
        &c,
        None,
        &json!({"name": "tpl", "is_template": true, "steps": [{"checklist_item_id": lib_a, "order_index": 0}, {"checklist_item_id": lib_b, "order_index": 1}]}),
    )
    .unwrap();
    let new_id = flows::clone_into_project(&c, tpl, p, None).unwrap();
    assert_eq!(item_ids(&c, new_id), vec![lib_a, lib_b], "both fall back to the template items");
}

#[test]
fn export_shape_roundtrips() {
    let mut c = common::db();
    let a = item(&c, None, None, "A");
    let b = item(&c, None, None, "B");
    let f = flows::create(&c, None, &json!({"name": "ex", "description": "d", "tags": ["t"], "is_default_import": true})).unwrap();
    let mut s2 = step(b);
    s2.input_mapping = json!({"k": "{A.ip}"});
    s2.timeout_override = Some(12);
    s2.ui_position = json!({"x": 1.0, "y": 2.0});
    flows::save(&mut c, f, &[step(a), s2], &[(0, 1)]).unwrap();

    let v = flows::export_json(&c, f).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&v), ["name", "description", "is_default_import", "requires_auth", "tags", "flow_definition", "steps"]);
    assert_eq!(v["is_default_import"], true);
    assert_eq!(v["requires_auth"], false);
    let s = &v["steps"][1];
    assert_eq!(
        keys(s),
        ["checklist_item_name", "order_index", "input_mapping", "condition", "on_failure", "timeout_override", "target_mode", "target_filter", "ui_position"]
    );
    assert_eq!(s["checklist_item_name"], "B");
    assert_eq!(s["order_index"], 1);
    assert_eq!(s["condition"], Value::Null);
    assert_eq!(s["on_failure"], "stop");
    assert_eq!(s["timeout_override"], 12);

    // The file wrapper selects the library, a project, or one flow.
    assert_eq!(flows::export_flows(&c, None, None).unwrap()["flows"].as_array().unwrap().len(), 1);
    assert_eq!(flows::export_flows(&c, None, Some(f)).unwrap()["flows"][0]["name"], "ex");
    let p = common::seed_project(&c, "p");
    assert_eq!(flows::export_flows(&c, Some(p), None).unwrap(), json!({"flows": []}));

    // Export, import, export again: same document.
    let id2 = flows::import_json(&c, None, &v).unwrap();
    assert_eq!(flows::export_json(&c, id2).unwrap(), v);
}
