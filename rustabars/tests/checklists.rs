mod common;

use rusqlite::{Connection, params};
use rustabars::checklists as cl;
use rustabars::model::ExecStatus;
use serde_json::{Value, json};

fn lib_group(c: &Connection, name: &str) -> i64 {
    cl::create_group(c, None, &json!({"name": name, "is_template": true})).unwrap()
}

fn item(c: &Connection, group: i64, name: &str) -> i64 {
    cl::create_item(c, group, &json!({"name": name, "command_template": "echo hi"})).unwrap()
}

fn run(c: &Connection, item_id: i64, version: i64, status: &str, exit: Option<i64>, deleted: bool) -> i64 {
    c.execute(
        "INSERT INTO executions (item_id, version, status, command, exit_code, deleted_at)
         VALUES (?1, ?2, ?3, 'true', ?4, CASE WHEN ?5 THEN 'x' END)",
        params![item_id, version, status, exit, deleted],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn names(groups: &[(rustabars::model::ChecklistGroup, Vec<cl::ItemView>)]) -> Vec<String> {
    groups.iter().map(|(g, _)| g.name.clone()).collect()
}

fn item_names(items: &[cl::ItemView]) -> Vec<String> {
    items.iter().map(|v| v.item.name.clone()).collect()
}

// ---------------------------------------------------------------- list / views

#[test]
fn list_groups_scoping_and_trash() {
    let c = common::db();
    let p1 = common::seed_project(&c, "p1");
    let p2 = common::seed_project(&c, "p2");
    let b = cl::create_group(&c, Some(p1), &json!({"name": "B", "order_index": 5})).unwrap();
    let a = cl::create_group(&c, Some(p1), &json!({"name": "A", "order_index": 1})).unwrap();
    let trashed = cl::create_group(&c, Some(p1), &json!({"name": "T"})).unwrap();
    cl::create_group(&c, Some(p2), &json!({"name": "other project"})).unwrap();
    let lib = lib_group(&c, "Lib");
    let kept = item(&c, a, "kept");
    let gone = item(&c, a, "gone");
    cl::delete_item(&c, gone, false).unwrap();
    cl::delete_group(&c, trashed, false).unwrap();
    let _ = (b, kept);

    // Project view: ordered by order_index then id, trashed groups and items hidden.
    let g = cl::list_groups(&c, Some(p1)).unwrap();
    assert_eq!(names(&g), ["A", "B"]);
    assert_eq!(item_names(&g[0].1), ["kept"]);

    // Library view: project NULL only, trashed items still listed (Python template mode).
    let lib_item = item(&c, lib, "t1");
    cl::delete_item(&c, lib_item, false).unwrap();
    let g = cl::list_groups(&c, None).unwrap();
    assert_eq!(names(&g), ["Lib"]);
    assert_eq!(item_names(&g[0].1), ["t1"]);
    assert!(g[0].1[0].item.is_trashed);
}

#[test]
fn list_groups_tiebreak_by_id() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    for n in ["first", "second", "third"] {
        cl::create_group(&c, Some(p), &json!({"name": n, "order_index": 0})).unwrap();
    }
    assert_eq!(names(&cl::list_groups(&c, Some(p)).unwrap()), ["first", "second", "third"]);
}

#[test]
fn completion_stats() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let g = cl::create_group(&c, Some(p), &json!({"name": "G"})).unwrap();
    let empty = cl::completion_stats(&cl::list_items(&c, g).unwrap());
    assert_eq!((empty.total, empty.completed, empty.percentage), (0, 0, 0.0));

    let i1 = item(&c, g, "one");
    let i2 = item(&c, g, "two");
    let i3 = item(&c, g, "three");
    let trashed = item(&c, g, "trashed");
    run(&c, i1, 1, "completed", Some(0), false);
    run(&c, i2, 1, "completed", Some(1), false); // exit != 0: not successful
    run(&c, trashed, 1, "completed", Some(0), false);
    cl::delete_item(&c, trashed, false).unwrap();
    let _ = i3;

    let groups = cl::list_groups(&c, Some(p)).unwrap();
    let s = cl::completion_stats(&groups[0].1);
    assert_eq!((s.total, s.completed), (3, 1));
    assert_eq!(s.percentage, 33.3);

    // Trashed items are shown in library lists but excluded from stats.
    let lib = lib_group(&c, "L");
    let a = item(&c, lib, "a");
    let b = item(&c, lib, "b");
    run(&c, a, 1, "completed", Some(0), false);
    cl::delete_item(&c, b, false).unwrap();
    let g = cl::list_groups(&c, None).unwrap();
    assert_eq!(g[0].1.len(), 2);
    let s = cl::completion_stats(&g[0].1);
    assert_eq!((s.total, s.completed, s.percentage), (1, 1, 100.0));
}

#[test]
fn ad_domain_name_resolved() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
    let d = c.last_insert_rowid();
    assert_eq!(cl::ad_domain_name(&c, Some(d)).unwrap().as_deref(), Some("corp.local"));
    assert_eq!(cl::ad_domain_name(&c, None).unwrap(), None);
    assert_eq!(cl::ad_domain_name(&c, Some(d + 99)).unwrap(), None);
}

#[test]
fn item_stats_exclude_deleted_runs() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let i = item(&c, g, "i");
    let none = item(&c, g, "none");
    run(&c, i, 1, "completed", Some(0), false);
    run(&c, i, 2, "failed", Some(1), true);
    run(&c, i, 3, "completed", Some(0), true);

    let v = cl::get_item(&c, i).unwrap();
    assert_eq!(v.execution_count, 1);
    assert!(v.has_successful);
    assert_eq!(v.last_status, Some(ExecStatus::Completed));

    let v = cl::get_item(&c, none).unwrap();
    assert_eq!((v.execution_count, v.has_successful, v.last_status, v.last_execution_id), (0, false, None, None));

    // Only a deleted success: not successful.
    let j = item(&c, g, "j");
    run(&c, j, 1, "completed", Some(0), true);
    assert!(!cl::get_item(&c, j).unwrap().has_successful);
}

#[test]
fn item_latest_is_highest_version_then_id() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let i = item(&c, g, "i");
    run(&c, i, 1, "completed", Some(0), false);
    let newest = run(&c, i, 3, "failed", Some(2), false);
    run(&c, i, 2, "completed", Some(0), false);
    let v = cl::get_item(&c, i).unwrap();
    assert_eq!(v.last_execution_id, Some(newest));
    assert_eq!(v.last_status, Some(ExecStatus::Failed));

    // Tie on version: highest id wins.
    let j = item(&c, g, "j");
    run(&c, j, 1, "failed", Some(1), false);
    let later = run(&c, j, 1, "completed", Some(0), false);
    assert_eq!(cl::get_item(&c, j).unwrap().last_execution_id, Some(later));
}

#[test]
fn list_items() {
    let c = common::db();
    let g = lib_group(&c, "G");
    cl::create_item(&c, g, &json!({"name": "b", "command_template": "x", "order_index": 9})).unwrap();
    cl::create_item(&c, g, &json!({"name": "a", "command_template": "x", "order_index": 1})).unwrap();
    let t = item(&c, g, "t");
    cl::delete_item(&c, t, false).unwrap();
    assert_eq!(item_names(&cl::list_items(&c, g).unwrap()), ["a", "b"]);
    assert!(cl::list_items(&c, 9999).is_err());
    assert!(cl::get_item(&c, 9999).is_err());
}

// ---------------------------------------------------------------- groups

#[test]
fn create_group_defaults_and_validation() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = cl::create_group(&c, Some(p), &json!({"name": "G"})).unwrap();
    let g = cl::get_group(&c, id).unwrap();
    assert_eq!(g.project_id, Some(p));
    assert_eq!(g.speed_profile, "default");
    assert!(!g.is_template && !g.is_default_import && !g.requires_auth && !g.collapsed && !g.is_trashed);
    assert_eq!((g.description, g.icon, g.color), (None, None, None));

    let tpl = cl::create_group(&c, None, &json!({"name": "T", "is_template": true, "speed_profile": "fast", "description": "d"}))
        .unwrap();
    let t = cl::get_group(&c, tpl).unwrap();
    assert_eq!((t.project_id, t.is_template, t.speed_profile.as_str()), (None, true, "fast"));

    for bad in [
        json!({}),
        json!({"name": ""}),
        json!({"name": "x".repeat(256)}),
        json!({"name": "G", "speed_profile": "turbo"}),
        json!({"name": "G", "icon": "x".repeat(51)}),
        json!({"name": "G", "color": "x".repeat(21)}),
        json!({"name": 5}),
    ] {
        assert!(cl::create_group(&c, Some(p), &bad).is_err(), "{bad}");
    }
    cl::create_group(&c, Some(p), &json!({"name": "x".repeat(255), "icon": "x".repeat(50)})).unwrap();
}

#[test]
fn update_group_null_semantics() {
    let c = common::db();
    let g = cl::create_group(
        &c,
        None,
        &json!({"name": "G", "description": "d", "icon": "i", "color": "c", "is_template": true}),
    )
    .unwrap();
    // Null on NOT NULL columns is ignored.
    cl::update_group(&c, g, &json!({"name": null, "collapsed": null, "speed_profile": null, "order_index": null})).unwrap();
    let v = cl::get_group(&c, g).unwrap();
    assert_eq!((v.name.as_str(), v.collapsed, v.speed_profile.as_str()), ("G", false, "default"));
    // description, icon, color are clearable.
    cl::update_group(&c, g, &json!({"description": null, "icon": null, "color": null})).unwrap();
    let v = cl::get_group(&c, g).unwrap();
    assert_eq!((v.description, v.icon, v.color), (None, None, None));
    // Only provided fields change.
    cl::update_group(&c, g, &json!({"name": "H", "speed_profile": "stealth", "is_default_import": true, "requires_auth": true, "collapsed": true, "order_index": 7}))
        .unwrap();
    let v = cl::get_group(&c, g).unwrap();
    assert_eq!(v.name, "H");
    assert_eq!(v.speed_profile, "stealth");
    assert!(v.is_default_import && v.requires_auth && v.collapsed && v.is_template);
    assert_eq!(v.order_index, 7);
    // project_id, ad_domain_id and is_trashed are not updatable.
    cl::update_group(&c, g, &json!({"project_id": 5, "ad_domain_id": 3, "is_trashed": true})).unwrap();
    let v = cl::get_group(&c, g).unwrap();
    assert_eq!((v.project_id, v.ad_domain_id, v.is_trashed), (None, None, false));
    // Validation and not-found.
    assert!(cl::update_group(&c, g, &json!({"speed_profile": "turbo"})).is_err());
    assert!(cl::update_group(&c, g, &json!({"name": ""})).is_err());
    assert!(cl::update_group(&c, 9999, &json!({"name": "x"})).is_err());
    assert_eq!(cl::get_group(&c, g).unwrap().name, "H");
}

#[test]
fn delete_group_soft_and_hard() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let g = cl::create_group(&c, Some(p), &json!({"name": "G"})).unwrap();
    let i = item(&c, g, "i");
    run(&c, i, 1, "completed", Some(0), false);

    cl::delete_group(&c, g, false).unwrap();
    assert!(cl::get_group(&c, g).unwrap().is_trashed);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_items"), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM executions"), 1);

    // Hard delete takes items, runs and flow steps with it.
    c.execute("INSERT INTO flows (name) VALUES ('f')", []).unwrap();
    let f = c.last_insert_rowid();
    c.execute("INSERT INTO flow_steps (flow_id, checklist_item_id) VALUES (?1, ?2)", [f, i]).unwrap();
    cl::delete_group(&c, g, true).unwrap();
    for t in ["checklist_groups", "checklist_items", "executions", "flow_steps"] {
        assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM {t}")), 0, "{t}");
    }
    assert_eq!(count(&c, "SELECT COUNT(*) FROM flows"), 1);

    // Works on library templates; missing group is an error.
    let t = lib_group(&c, "T");
    cl::delete_group(&c, t, true).unwrap();
    assert!(cl::delete_group(&c, t, true).is_err());
    assert!(cl::delete_group(&c, 9999, false).is_err());
}

#[test]
fn bulk_delete() {
    let c = common::db();
    let a = lib_group(&c, "a");
    let b = lib_group(&c, "b");
    let keep = lib_group(&c, "keep");
    item(&c, a, "i");
    // Missing ids are swallowed and not counted.
    assert_eq!(cl::bulk_delete(&c, &[a, 9999, b], true).unwrap(), 2);
    assert_eq!(names(&cl::list_groups(&c, None).unwrap()), ["keep"]);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_items"), 0);
    // Soft bulk delete trashes.
    assert_eq!(cl::bulk_delete(&c, &[keep], false).unwrap(), 1);
    assert!(cl::get_group(&c, keep).unwrap().is_trashed);
    assert_eq!(cl::bulk_delete(&c, &[], true).unwrap(), 0);

    let g = lib_group(&c, "g");
    let i1 = item(&c, g, "1");
    let i2 = item(&c, g, "2");
    assert_eq!(cl::bulk_delete_items(&c, &[i1, i2, 9999], true).unwrap(), 2);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_items"), 0);
}

// ---------------------------------------------------------------- items

#[test]
fn create_item_defaults_and_validation() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let id = cl::create_item(&c, g, &json!({"name": "n", "command_template": ""})).unwrap();
    let v = cl::get_item(&c, id).unwrap().item;
    assert_eq!((v.group_id, v.name.as_str(), v.command_template.as_str()), (g, "n", ""));
    assert_eq!((v.timeout, v.enabled, v.is_trashed, v.order_index), (0, true, false, 0));
    assert_eq!(v.description, None);
    assert_eq!(v.output_regex, json!({}));
    assert_eq!(v.variables, json!({}));
    assert_eq!(v.finding_template, json!({}));
    assert_eq!(v.tags, json!([]));

    for bad in [
        json!({"command_template": "x"}),
        json!({"name": "n"}),
        json!({"name": "", "command_template": "x"}),
        json!({"name": "x".repeat(256), "command_template": "x"}),
        json!({"name": "n", "command_template": "x", "timeout": -1}),
        json!({"name": "n", "command_template": "x", "timeout": null}),
        json!({"name": "n", "command_template": "x", "tags": "web"}),
        json!({"name": "n", "command_template": "x", "output_regex": {"a": 1}}),
        json!({"name": "n", "command_template": "x", "alert_patterns": {"high": "x"}}),
        json!({"name": "n", "command_template": "x", "variables": []}),
    ] {
        assert!(cl::create_item(&c, g, &bad).is_err(), "{bad}");
    }
    assert!(cl::create_item(&c, 9999, &json!({"name": "n", "command_template": "x"})).is_err());
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_items"), 1);
}

#[test]
fn f10_order_index_is_max_plus_one() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let g0 = cl::create_group(&c, Some(p), &json!({"name": "g0"})).unwrap();
    let g1 = cl::create_group(&c, Some(p), &json!({"name": "g1"})).unwrap();
    let g2 = cl::create_group(&c, Some(p), &json!({"name": "g2"})).unwrap();
    let order = |id| cl::get_group(&c, id).unwrap().order_index;
    assert_eq!((order(g0), order(g1), order(g2)), (0, 1, 2));
    // Trashed groups still count towards max; a hard delete in the middle does not collide.
    cl::delete_group(&c, g1, true).unwrap();
    let g3 = cl::create_group(&c, Some(p), &json!({"name": "g3"})).unwrap();
    assert_eq!(order(g3), 3);
    // Scoped per project; library groups are their own scope.
    let q = common::seed_project(&c, "q");
    assert_eq!(order(cl::create_group(&c, Some(q), &json!({"name": "x"})).unwrap()), 0);
    assert_eq!(order(lib_group(&c, "L")), 0);
    // Explicit order_index wins.
    assert_eq!(order(cl::create_group(&c, Some(p), &json!({"name": "e", "order_index": 40})).unwrap()), 40);
    assert_eq!(order(cl::create_group(&c, Some(p), &json!({"name": "after"})).unwrap()), 41);

    // Items.
    let a = item(&c, g0, "a");
    let b = item(&c, g0, "b");
    let cc = item(&c, g0, "c");
    let idx = |id| cl::get_item(&c, id).unwrap().item.order_index;
    assert_eq!((idx(a), idx(b), idx(cc)), (0, 1, 2));
}

#[test]
fn order_index_after_delete() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let _a = item(&c, g, "a");
    let b = item(&c, g, "b");
    let _c = item(&c, g, "c");
    cl::delete_item(&c, b, true).unwrap();
    let d = item(&c, g, "d");
    assert_eq!(cl::get_item(&c, d).unwrap().item.order_index, 3);
    // Trashed items count towards max too.
    let e = item(&c, g, "e");
    cl::delete_item(&c, e, false).unwrap();
    let f = item(&c, g, "f");
    assert_eq!(cl::get_item(&c, f).unwrap().item.order_index, 5);
    assert_eq!(item_names(&cl::list_items(&c, g).unwrap()), ["a", "c", "d", "f"]);
}

#[test]
fn update_item_null_semantics() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let i = cl::create_item(
        &c,
        g,
        &json!({"name": "i", "command_template": "true", "description": "old", "timeout": 10, "tags": ["a"]}),
    )
    .unwrap();
    cl::update_item(
        &c,
        i,
        &json!({"name": null, "command_template": null, "timeout": null, "enabled": null, "tags": null, "output_regex": null, "description": "d"}),
    )
    .unwrap();
    let v = cl::get_item(&c, i).unwrap().item;
    assert_eq!((v.name.as_str(), v.command_template.as_str(), v.timeout, v.enabled), ("i", "true", 10, true));
    assert_eq!(v.tags, json!(["a"]));
    assert_eq!(v.description.as_deref(), Some("d"));
    // description is clearable.
    cl::update_item(&c, i, &json!({"description": null})).unwrap();
    assert_eq!(cl::get_item(&c, i).unwrap().item.description, None);
    // Whole JSON fields are replaced, not merged.
    cl::update_item(&c, i, &json!({"output_regex": {"k": "v"}})).unwrap();
    cl::update_item(&c, i, &json!({"output_regex": {"z": "w"}, "enabled": false, "timeout": 5, "tags": [], "name": "n2"})).unwrap();
    let v = cl::get_item(&c, i).unwrap().item;
    assert_eq!(v.output_regex, json!({"z": "w"}));
    assert_eq!((v.enabled, v.timeout, v.name.as_str()), (false, 5, "n2"));
    // group_id and is_trashed are not updatable.
    let other = lib_group(&c, "other");
    cl::update_item(&c, i, &json!({"group_id": other, "is_trashed": true})).unwrap();
    let v = cl::get_item(&c, i).unwrap().item;
    assert_eq!((v.group_id, v.is_trashed), (g, false));
    // Validation and not-found.
    assert!(cl::update_item(&c, i, &json!({"timeout": -1})).is_err());
    assert!(cl::update_item(&c, i, &json!({"name": ""})).is_err());
    assert!(cl::update_item(&c, 9999, &json!({"name": "x"})).is_err());
}

#[test]
fn f03_finding_template_returned_and_updatable() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let ft = json!({"title": "SMB signing", "severity": "medium", "references": ["https://example.com"]});
    let i = cl::create_item(&c, g, &json!({"name": "i", "command_template": "x", "finding_template": ft})).unwrap();
    assert_eq!(cl::get_item(&c, i).unwrap().item.finding_template, ft);
    assert_eq!(cl::list_groups(&c, None).unwrap()[0].1[0].item.finding_template, ft);

    let ft2 = json!({"title": "Other", "severity": "high"});
    cl::update_item(&c, i, &json!({"finding_template": ft2})).unwrap();
    assert_eq!(cl::get_item(&c, i).unwrap().item.finding_template, ft2);
    // Null is ignored.
    cl::update_item(&c, i, &json!({"finding_template": null})).unwrap();
    assert_eq!(cl::get_item(&c, i).unwrap().item.finding_template, ft2);
}

#[test]
fn delete_item_soft_and_hard() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let i = item(&c, g, "i");
    let j = item(&c, g, "j");
    run(&c, i, 1, "completed", Some(0), false);
    run(&c, j, 1, "completed", Some(0), false);
    c.execute("INSERT INTO flows (name) VALUES ('f')", []).unwrap();
    let f = c.last_insert_rowid();
    c.execute("INSERT INTO flow_steps (flow_id, checklist_item_id) VALUES (?1, ?2)", [f, j]).unwrap();

    cl::delete_item(&c, i, false).unwrap();
    assert!(cl::get_item(&c, i).unwrap().item.is_trashed);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM executions"), 2); // results kept

    cl::delete_item(&c, j, true).unwrap();
    assert!(cl::get_item(&c, j).is_err());
    assert_eq!(count(&c, "SELECT COUNT(*) FROM executions"), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM flow_steps"), 0);
    assert!(cl::delete_item(&c, j, true).is_err());
}

// ---------------------------------------------------------------- import from library / clone

/// Library template with two items, one trashed, with every copied field populated.
fn rich_template(c: &Connection, name: &str) -> i64 {
    let g = cl::create_group(
        c,
        None,
        &json!({"name": name, "description": "desc", "icon": "ic", "color": "col", "is_template": true,
                "is_default_import": true, "requires_auth": true, "speed_profile": "fast", "collapsed": true}),
    )
    .unwrap();
    cl::create_item(
        c,
        g,
        &json!({"name": "keep", "description": "idesc", "command_template": "nmap {target}",
                "output_regex": {"ports": "(\\d+)/tcp"}, "variables": {"a": "1"},
                "input_definitions": {"target": {"type": "string"}},
                "storage_policy": {"variable_mapping": {"ports": "open-ports"}},
                "parameter_schema": {"target": {"type": "file"}}, "target_filter": {"tags": ["web"]},
                "timeout": 99, "alert_patterns": {"high": ["boom"]},
                "finding_template": {"title": "T", "severity": "low"}, "tags": ["t1"], "enabled": false}),
    )
    .unwrap();
    let t = item(c, g, "trashed");
    cl::delete_item(c, t, false).unwrap();
    g
}

fn assert_cloned_rich(c: &Connection, new_group: i64, project: i64, domain: Option<i64>) {
    let g = cl::get_group(c, new_group).unwrap();
    assert_eq!((g.project_id, g.ad_domain_id), (Some(project), domain));
    assert_eq!((g.description.as_deref(), g.icon.as_deref(), g.color.as_deref()), (Some("desc"), Some("ic"), Some("col")));
    assert_eq!(g.speed_profile, "fast");
    assert!(!g.is_template && !g.is_default_import && !g.requires_auth && !g.is_trashed && !g.collapsed);
    let items = cl::list_items(c, new_group).unwrap();
    assert_eq!(items.len(), 1);
    let i = &items[0].item;
    assert_eq!((i.name.as_str(), i.description.as_deref(), i.command_template.as_str()), ("keep", Some("idesc"), "nmap {target}"));
    assert_eq!(i.output_regex, json!({"ports": "(\\d+)/tcp"}));
    assert_eq!(i.variables, json!({"a": "1"}));
    assert_eq!(i.input_definitions, json!({"target": {"type": "string"}}));
    assert_eq!(i.storage_policy, json!({"variable_mapping": {"ports": "open-ports"}}));
    assert_eq!(i.parameter_schema, json!({"target": {"type": "file"}}));
    assert_eq!(i.target_filter, json!({"tags": ["web"]}));
    assert_eq!((i.timeout, i.enabled, i.is_trashed), (99, false, false));
    assert_eq!(i.alert_patterns, json!({"high": ["boom"]}));
    assert_eq!(i.finding_template, json!({"title": "T", "severity": "low"}));
    assert_eq!(i.tags, json!(["t1"]));
}

#[test]
fn clone_group_copies_fields() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let t = rich_template(&c, "Tpl");
    let n = cl::clone_group(&c, t, p, None).unwrap();
    assert_ne!(n, t);
    assert_cloned_rich(&c, n, p, None);
    assert_eq!(cl::get_group(&c, n).unwrap().name, "Tpl");
    // The template is untouched.
    assert_eq!(cl::get_group(&c, t).unwrap().project_id, None);
    assert!(cl::clone_group(&c, 9999, p, None).is_err());
}

#[test]
fn clone_skips_trashed() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let t = rich_template(&c, "Tpl");
    let n = cl::clone_group(&c, t, p, None).unwrap();
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM checklist_items WHERE group_id = {n}")), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM checklist_items WHERE group_id = {t}")), 2);
}

#[test]
fn clone_keeps_item_order_and_appends_group_order() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let existing = cl::create_group(&c, Some(p), &json!({"name": "e", "order_index": 4})).unwrap();
    let _ = existing;
    let t = lib_group(&c, "T");
    cl::create_item(&c, t, &json!({"name": "second", "command_template": "x", "order_index": 7})).unwrap();
    cl::create_item(&c, t, &json!({"name": "first", "command_template": "x", "order_index": 2})).unwrap();
    let n = cl::clone_group(&c, t, p, None).unwrap();
    assert_eq!(cl::get_group(&c, n).unwrap().order_index, 5);
    let items = cl::list_items(&c, n).unwrap();
    assert_eq!(item_names(&items), ["first", "second"]);
    assert_eq!(items.iter().map(|v| v.item.order_index).collect::<Vec<_>>(), [2, 7]);
}

#[test]
fn import_templates_domain_suffix() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
    let d = c.last_insert_rowid();
    let a = lib_group(&c, "A");
    let b = lib_group(&c, "B");
    let ids = cl::import_templates(&c, p, &[a, b], Some(d)).unwrap();
    assert_eq!(ids.len(), 2);
    let gs = cl::list_groups(&c, Some(p)).unwrap();
    assert_eq!(names(&gs), ["A \u{2014} corp.local", "B \u{2014} corp.local"]);
    assert!(gs.iter().all(|(g, _)| g.ad_domain_id == Some(d)));
    assert_eq!(cl::ad_domain_name(&c, gs[0].0.ad_domain_id).unwrap().as_deref(), Some("corp.local"));
}

#[test]
fn f05_manual_import_keeps_speed_profile_input_definitions_storage_policy() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let t = rich_template(&c, "Tpl");
    let ids = cl::import_templates(&c, p, &[t], None).unwrap();
    assert_eq!(ids.len(), 1);
    assert_cloned_rich(&c, ids[0], p, None);
}

#[test]
fn f11_trashed_template_items_not_copied_on_import() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let t = rich_template(&c, "Tpl");
    let ids = cl::import_templates(&c, p, &[t], None).unwrap();
    assert_eq!(item_names(&cl::list_items(&c, ids[0]).unwrap()), ["keep"]);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM checklist_items WHERE group_id = {}", ids[0])), 1);
}

#[test]
fn import_templates_rules() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let q = common::seed_project(&c, "q");
    let a = lib_group(&c, "A");
    let in_project = cl::create_group(&c, Some(q), &json!({"name": "not a template"})).unwrap();
    // Only project-NULL groups; missing ids ignored.
    let ids = cl::import_templates(&c, p, &[a, in_project, 9999], None).unwrap();
    assert_eq!(ids.len(), 1);
    // No dedupe: importing twice duplicates; order_index is max + 1.
    let again = cl::import_templates(&c, p, &[a], None).unwrap();
    assert_eq!(again.len(), 1);
    let gs = cl::list_groups(&c, Some(p)).unwrap();
    assert_eq!(names(&gs), ["A", "A"]);
    assert_eq!((gs[0].0.order_index, gs[1].0.order_index), (0, 1));
    // Imported groups are never templates.
    assert!(gs.iter().all(|(g, _)| !g.is_template));
    assert_eq!(cl::import_templates(&c, p, &[], None).unwrap(), Vec::<i64>::new());
}

#[test]
fn import_all_templates() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    // None: nothing imported.
    assert!(cl::import_all_templates(&c, p, None).unwrap().is_empty());
    let a = lib_group(&c, "A");
    let b = lib_group(&c, "B");
    // A project-NULL group that is not a template is not imported.
    cl::create_group(&c, None, &json!({"name": "not-template"})).unwrap();
    item(&c, a, "i");
    let ids = cl::import_all_templates(&c, p, None).unwrap();
    assert_eq!(ids.len(), 2);
    let _ = b;
    assert_eq!(names(&cl::list_groups(&c, Some(p)).unwrap()), ["A", "B"]);
}

// ---------------------------------------------------------------- export / import files

#[test]
fn export_shape_and_scope() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let g = cl::create_group(
        &c,
        None,
        &json!({"name": "G", "description": "d", "is_template": true, "is_default_import": true, "requires_auth": true, "speed_profile": "stealth"}),
    )
    .unwrap();
    let i1 = cl::create_item(
        &c,
        g,
        &json!({"name": "i1", "command_template": "x", "variables": {"v": "1"}, "target_filter": {"tags": ["smb"]}, "timeout": 7}),
    )
    .unwrap();
    let i2 = item(&c, g, "i2");
    cl::delete_item(&c, i2, false).unwrap(); // trashed items are exported
    let _ = i1;
    let pg = cl::create_group(&c, Some(p), &json!({"name": "PG"})).unwrap();

    let v = cl::export_checklists(&c, &[g]).unwrap();
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    let keys = |x: &Value| x.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&groups[0]), ["name", "description", "is_default_import", "requires_auth", "speed_profile", "items"]);
    assert_eq!(groups[0]["speed_profile"], "stealth");
    assert_eq!(groups[0]["is_default_import"], true);
    let items = groups[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // F4: variables and target_filter are kept.
    assert_eq!(
        keys(&items[0]),
        ["name", "description", "command_template", "output_regex", "variables", "input_definitions", "storage_policy",
         "parameter_schema", "target_filter", "timeout", "alert_patterns", "finding_template", "tags", "enabled"]
    );
    assert_eq!(items[0]["variables"], json!({"v": "1"}));
    assert_eq!(items[0]["target_filter"], json!({"tags": ["smb"]}));
    assert_eq!(items[0]["timeout"], 7);

    // Scope helper: library groups, or a project's groups.
    assert_eq!(cl::export_group_ids(&c, None).unwrap(), [g]);
    assert_eq!(cl::export_group_ids(&c, Some(p)).unwrap(), [pg]);
    assert!(cl::export_checklists(&c, &[]).unwrap()["groups"].as_array().unwrap().is_empty());

    let name = cl::export_filename(&c).unwrap();
    assert!(name.starts_with("checklists_export_") && name.ends_with(".json"), "{name}");
    assert_eq!(name.len(), "checklists_export_20260101_000000.json".len());
}

#[test]
fn finding_template_roundtrip() {
    let c = common::db();
    let g = lib_group(&c, "G");
    let ft = json!({"title": "Zed", "severity": "high", "cwe": "CWE-1", "references": ["a", "b"]});
    cl::create_item(&c, g, &json!({"name": "i", "command_template": "x", "finding_template": ft})).unwrap();
    let out = cl::export_checklists(&c, &[g]).unwrap();
    assert_eq!(out["groups"][0]["items"][0]["finding_template"], ft);
    let ids = cl::import_checklists(&c, None, &out).unwrap();
    let back = cl::list_items(&c, ids[0]).unwrap();
    assert_eq!(back[0].item.finding_template, ft);
    // Key order inside JSON columns survives.
    let keys: Vec<_> = back[0].item.finding_template.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["title", "severity", "cwe", "references"]);
}

#[test]
fn import_checklist_format_into_project() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let ids = cl::import_checklists(&c, Some(p), &common::fixture("checklists/checklist_format.json")).unwrap();
    assert_eq!(ids.len(), 2);
    let gs = cl::list_groups(&c, Some(p)).unwrap();
    assert_eq!(names(&gs), ["Web Recon", "Empty group"]);
    let (g, items) = &gs[0];
    // Project target forces is_template false and clears default/auth flags.
    assert!(!g.is_template && !g.is_default_import && !g.requires_auth);
    assert_eq!(g.speed_profile, "stealth");
    assert_eq!((g.icon.as_deref(), g.color.as_deref(), g.collapsed), (Some("globe"), Some("blue"), true));
    assert_eq!(g.description.as_deref(), Some("Hand-written sample group"));
    assert_eq!(item_names(items), ["HTTP headers", "Robots"]);
    let h = &items[0].item;
    assert_eq!((h.timeout, h.enabled), (120, false));
    assert_eq!(h.input_definitions, json!({"target": {"type": "string"}}));
    assert_eq!(h.storage_policy, json!({"variable_mapping": {"server": "web-server"}}));
    assert_eq!(h.finding_template, json!({"title": "Banner leak", "severity": "low"}));
    // Missing keys take defaults; item order = position in file.
    let r = &items[1].item;
    assert_eq!((r.timeout, r.enabled, r.order_index, h.order_index), (0, true, 1, 0));
    assert_eq!(r.output_regex, json!({}));
    assert_eq!(r.tags, json!([]));
    assert_eq!(gs[1].0.order_index, 1);
}

#[test]
fn import_into_library_honors_flags() {
    let c = common::db();
    lib_group(&c, "existing");
    let ids = cl::import_checklists(&c, None, &common::fixture("checklists/checklist_format.json")).unwrap();
    let g = cl::get_group(&c, ids[0]).unwrap();
    assert_eq!(g.project_id, None);
    assert!(g.is_template && g.is_default_import && g.requires_auth);
    assert_eq!(g.order_index, 1);
    assert_eq!(cl::get_group(&c, ids[1]).unwrap().order_index, 2);
    assert!(!cl::get_group(&c, ids[1]).unwrap().is_default_import);
}

#[test]
fn import_library_format_into_project() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let ids = cl::import_checklists(&c, Some(p), &common::fixture("checklists/library_format.json")).unwrap();
    assert_eq!(ids.len(), 1);
    let (g, items) = &cl::list_groups(&c, Some(p)).unwrap()[0];
    assert_eq!(g.name, "SMB Checks");
    assert_eq!(g.speed_profile, "fast");
    assert!(!g.is_default_import && !g.is_template);
    let i = &items[0].item;
    assert_eq!(i.variables, json!({"user": "guest"}));
    assert_eq!(i.target_filter, json!({"tags": ["smb"]}));
    assert_eq!(i.parameter_schema, json!({"target": {"type": "string"}}));
    assert_eq!(i.tags, json!(["smb", "enum"]));
    // Same file into the library keeps the library flags.
    let ids = cl::import_checklists(&c, None, &common::fixture("checklists/library_format.json")).unwrap();
    let g = cl::get_group(&c, ids[0]).unwrap();
    assert!(g.is_template && g.is_default_import);
}

#[test]
fn import_keeps_speed_profile() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    for (sp, file) in [("stealth", "checklist_format.json"), ("fast", "library_format.json")] {
        let ids = cl::import_checklists(&c, Some(p), &common::fixture(&format!("checklists/{file}"))).unwrap();
        assert_eq!(cl::get_group(&c, ids[0]).unwrap().speed_profile, sp);
    }
    let ids = cl::import_checklists(&c, Some(p), &json!({"groups": [{"name": "plain", "items": []}]})).unwrap();
    assert_eq!(cl::get_group(&c, ids[0]).unwrap().speed_profile, "default");
}

#[test]
fn import_domain_suffix_only_for_project() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, 'corp.local')", [p]).unwrap();
    let d = c.last_insert_rowid();
    let file = json!({"groups": [{"name": "G"}]});
    let ids = cl::import_checklists_into_domain(&c, Some(p), Some(d), &file).unwrap();
    let g = cl::get_group(&c, ids[0]).unwrap();
    assert_eq!((g.name.as_str(), g.ad_domain_id), ("G \u{2014} corp.local", Some(d)));
    let ids = cl::import_checklists_into_domain(&c, None, Some(d), &file).unwrap();
    let g = cl::get_group(&c, ids[0]).unwrap();
    assert_eq!((g.name.as_str(), g.ad_domain_id), ("G", None));
}

#[test]
fn import_validation_clean_errors_nothing_written() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let good = json!({"name": "ok", "items": [{"name": "i", "command_template": "x"}]});
    let bad_inputs = [
        json!([]),
        json!("x"),
        json!({}),
        json!({"groups": "nope"}),
        json!({"groups": [5]}),
        json!({"checklists": {"flows": []}}),
        json!({"groups": [{"description": "no name"}]}),
        json!({"groups": [{"name": ""}]}),
        json!({"groups": [{"name": "g", "speed_profile": "turbo"}]}),
        json!({"groups": [{"name": "g", "speed_profile": null}]}),
        json!({"groups": [{"name": "g", "items": "x"}]}),
        json!({"groups": [{"name": "g", "items": [{"command_template": "x"}]}]}),
        json!({"groups": [{"name": "g", "items": [{"name": "i", "timeout": null}]}]}),
        json!({"groups": [{"name": "g", "items": [{"name": "i", "timeout": -5}]}]}),
        json!({"groups": [{"name": "g", "items": [{"name": "i", "timeout": "5"}]}]}),
        json!({"groups": [{"name": "g", "items": [{"name": "i", "tags": "web"}]}]}),
    ];
    for bad in bad_inputs {
        let mut file = bad.clone();
        // Make sure a valid group comes first so a half-written import would be visible.
        if let Some(arr) = file.get_mut("groups").and_then(|g| g.as_array_mut()) {
            arr.insert(0, good.clone());
        }
        for target in [Some(p), None] {
            let err = cl::import_checklists(&c, target, &file).unwrap_err();
            assert!(!err.to_string().is_empty());
            assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_groups"), 0, "{bad}");
            assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_items"), 0, "{bad}");
        }
    }
}

#[test]
fn import_works_inside_caller_transaction() {
    // Atomicity must also hold when the caller already has a transaction open.
    let c = common::db();
    let file = json!({"groups": [{"name": "ok", "items": [{"name": "i", "command_template": "x"}]}]});
    c.execute_batch("BEGIN").unwrap();
    cl::import_checklists(&c, None, &file).unwrap();
    c.execute_batch("COMMIT").unwrap();
    assert_eq!(count(&c, "SELECT COUNT(*) FROM checklist_groups"), 1);
}

#[test]
fn export_then_import_roundtrip() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let ids = cl::import_checklists(&c, None, &common::fixture("checklists/library_format.json")).unwrap();
    let out = cl::export_checklists(&c, &ids).unwrap();
    let again = cl::import_checklists(&c, Some(p), &out).unwrap();
    let a = cl::list_items(&c, ids[0]).unwrap();
    let b = cl::list_items(&c, again[0]).unwrap();
    assert_eq!(a[0].item.variables, b[0].item.variables);
    assert_eq!(a[0].item.target_filter, b[0].item.target_filter);
    assert_eq!(a[0].item.alert_patterns, b[0].item.alert_patterns);
    assert_eq!(cl::export_checklists(&c, &again).unwrap()["groups"][0]["items"], out["groups"][0]["items"]);
}

#[test]
fn item_timeout_zero_means_default() {
    let c = common::db();
    let g = cl::create_group(&c, None, &json!({"name": "G"})).unwrap();
    let id = cl::create_item(&c, g, &json!({"name": "a", "command_template": "echo 1"})).unwrap();
    assert_eq!(cl::get_item(&c, id).unwrap().item.timeout, 0);

    cl::update_item(&c, id, &json!({"timeout": 120})).unwrap();
    assert_eq!(cl::get_item(&c, id).unwrap().item.timeout, 120);

    cl::update_item(&c, id, &json!({"timeout": 0})).unwrap();
    assert_eq!(cl::get_item(&c, id).unwrap().item.timeout, 0);

    assert!(cl::update_item(&c, id, &json!({"timeout": -1})).is_err());
}
