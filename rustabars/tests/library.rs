mod common;

use rusqlite::Connection;
use rustabars::library::{self, ImportReport};
use rustabars::{checklists as cl, variables};
use serde_json::{Map, Value, json};

const BUNDLED: &[&str] = &[
    concat!(env!("CARGO_MANIFEST_DIR"), "/library/suggested-library.json"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/library/pci-dss-library.json"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/library/external-network-library.json"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/library/suggested-library-v2.json"),
];

fn load(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))).unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Fills every absent key with its default, as import does.
fn with_defaults(v: &mut Map<String, Value>, defaults: Vec<(&str, Value)>) {
    for (k, d) in defaults {
        if !v.contains_key(k) {
            v.insert(k.into(), d);
        }
    }
}

/// Reduces a library file to what export writes, with absent optional keys at their defaults.
fn normalize(lib: &Value) -> Value {
    let list = |a: &str, b: &str| lib.get(a).and_then(|x| x.get(b)).and_then(Value::as_array).cloned().unwrap_or_default();
    let obj = |v: &Value| v.as_object().cloned().unwrap();
    let groups: Vec<Value> = list("checklists", "groups")
        .iter()
        .map(|g| {
            let mut g = obj(g);
            let items: Vec<Value> = g
                .remove("items")
                .and_then(|i| i.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .map(|i| {
                    let mut i = obj(i);
                    with_defaults(
                        &mut i,
                        vec![
                            ("description", Value::Null),
                            ("command_template", json!("")),
                            ("output_regex", json!({})),
                            ("variables", json!({})),
                            ("input_definitions", json!({})),
                            ("storage_policy", json!({})),
                            ("parameter_schema", json!({})),
                            ("target_filter", json!({})),
                            ("timeout", json!(3600)),
                            ("alert_patterns", json!({})),
                            ("finding_template", json!({})),
                            ("tags", json!([])),
                            ("enabled", json!(true)),
                        ],
                    );
                    Value::Object(i)
                })
                .collect();
            with_defaults(
                &mut g,
                vec![("description", Value::Null), ("is_default_import", json!(false)), ("requires_auth", json!(false)), ("speed_profile", json!("default"))],
            );
            g.insert("items".into(), items.into());
            Value::Object(g)
        })
        .collect();
    let flows: Vec<Value> = list("flows", "flows")
        .iter()
        .map(|f| {
            let mut f = obj(f);
            let mut steps: Vec<Value> = f
                .remove("steps")
                .and_then(|s| s.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(n, s)| {
                    let mut s = obj(s);
                    with_defaults(
                        &mut s,
                        vec![
                            ("order_index", json!(n)),
                            ("input_mapping", json!({})),
                            ("condition", Value::Null),
                            ("on_failure", json!("stop")),
                            ("timeout_override", Value::Null),
                            ("target_mode", json!("inherit")),
                            ("target_filter", json!({})),
                            ("ui_position", json!({})),
                        ],
                    );
                    Value::Object(s)
                })
                .collect();
            steps.sort_by_key(|s| s["order_index"].as_i64().unwrap()); // stable, like the export order
            with_defaults(
                &mut f,
                vec![
                    ("description", Value::Null),
                    ("is_default_import", json!(false)),
                    ("requires_auth", json!(false)),
                    ("tags", json!([])),
                    ("flow_definition", json!({})),
                ],
            );
            f.insert("steps".into(), steps.into());
            Value::Object(f)
        })
        .collect();
    let mut vars: Vec<Value> = list("variables", "variables")
        .iter()
        .map(|v| {
            let mut v = obj(v);
            with_defaults(
                &mut v,
                vec![("value", json!("")), ("var_type", json!("string")), ("description", json!("")), ("is_default_import", json!(false))],
            );
            Value::Object(v)
        })
        .collect();
    vars.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    json!({"checklists": {"groups": groups}, "flows": {"flows": flows}, "variables": {"variables": vars}})
}

fn lib_group(name: &str, items: Value) -> Value {
    json!({"name": name, "items": items})
}

fn wrap_groups(groups: Value) -> Value {
    json!({"checklists": {"groups": groups}})
}

#[test]
fn roundtrip_all_bundled_files() {
    for path in BUNDLED {
        let original = load(path);
        let c = &mut common::db();
        let report = library::import(c, &original).unwrap_or_else(|e| panic!("{path}: {e}"));
        let expected = normalize(&original);
        assert_eq!(report.groups, expected["checklists"]["groups"].as_array().unwrap().len(), "{path}");
        let items: usize = expected["checklists"]["groups"].as_array().unwrap().iter().map(|g| g["items"].as_array().unwrap().len()).sum();
        assert_eq!(report.items, items, "{path}");
        assert_eq!(report.flows, expected["flows"]["flows"].as_array().unwrap().len(), "{path}");
        assert_eq!(report.variables, expected["variables"]["variables"].as_array().unwrap().len(), "{path}");
        assert!(report.warnings.is_empty(), "{path}: {:?}", report.warnings);

        let exported = library::export(c).unwrap();
        assert_eq!(exported, expected, "{path}: first export differs from the normalized file");

        // The export is a fixed point: importing it into a fresh database exports the same again.
        let c2 = &mut common::db();
        library::import(c2, &exported).unwrap();
        assert_eq!(library::export(c2).unwrap(), exported, "{path}: second round differs");
    }
}

#[test]
fn import_appends_twice() {
    let file = load(BUNDLED[2]);
    let c = &mut common::db();
    let first = library::import(c, &file).unwrap();
    let second = library::import(c, &file).unwrap();
    assert_eq!(first, second);
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups WHERE project_id IS NULL"), 2 * first.groups as i64);
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_items"), 2 * first.items as i64);
    assert_eq!(count(c, "SELECT COUNT(*) FROM flows WHERE project_id IS NULL AND is_template = 1"), 2 * first.flows as i64);
    // Variables upsert by key, so they do not double.
    assert_eq!(count(c, "SELECT COUNT(*) FROM library_variables"), first.variables as i64);
    // Appended groups continue the order and are all templates.
    assert_eq!(count(c, "SELECT MAX(order_index) FROM checklist_groups"), 2 * first.groups as i64 - 1);
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups WHERE is_template = 0"), 0);
}

#[test]
fn missing_name_clean_error() {
    let c = &mut common::db();
    let mut groups: Vec<Value> = (0..3).map(|n| lib_group(&format!("ok {n}"), json!([{"name": "i", "command_template": "true"}]))).collect();
    groups.push(lib_group("bad", json!([{"name": "fine"}, {"command_template": "true"}])));
    let err = library::import(c, &wrap_groups(groups.into())).unwrap_err().to_string();
    assert!(err.contains("checklists.groups[3].items[1].name missing"), "{err}");
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups"), 0, "nothing half-written");
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_items"), 0);

    let err = library::import(c, &wrap_groups(json!([{"items": []}]))).unwrap_err().to_string();
    assert!(err.contains("checklists.groups[0].name missing"), "{err}");
}

#[test]
fn bad_speed_profile_rejected() {
    let c = &mut common::db();
    let bad = wrap_groups(json!([lib_group("a", json!([])), {"name": "b", "speed_profile": "turbo"}]));
    let err = library::import(c, &bad).unwrap_err().to_string();
    assert!(err.contains("checklists.groups[1].speed_profile"), "{err}");
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups"), 0);

    for (timeout, what) in [(json!(0), "zero"), (Value::Null, "null"), (json!(-5), "negative")] {
        let doc = wrap_groups(json!([lib_group("a", json!([{"name": "i", "timeout": timeout}]))]));
        let err = library::import(c, &doc).unwrap_err().to_string();
        assert!(err.contains("checklists.groups[0].items[0].timeout"), "{what}: {err}");
    }
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups"), 0);
}

#[test]
fn unknown_keys_ignored_unicode_kept() {
    let doc = json!({
        "format_version": 7,
        "checklists": {"extra": 1, "groups": [{
            "name": "Überprüfung 日本語 🔥", "description": "Beschreibung: naïve café", "mystery": [1, 2],
            "icon": "shield", "color": "#ff0000", "collapsed": true,
            "items": [{"name": "Prüfe ✓", "command_template": "echo 'héllo wörld' {target}", "future": {"a": 1}, "tags": ["ünï"]}]
        }]},
        "flows": {"flows": [{"name": "Ablauf ☃", "novel": true, "steps": [{"checklist_item_name": "Prüfe ✓", "what": 1}]}]},
        "variables": {"variables": [{"key": "klüssel", "value": "wert 値", "other": 0}]},
        "something_else": {}
    });
    let c = &mut common::db();
    let report = library::import(c, &doc).unwrap();
    assert_eq!(report, ImportReport { groups: 1, items: 1, flows: 1, variables: 1, warnings: vec![] });
    let out = library::export(c).unwrap();
    assert_eq!(out["checklists"]["groups"][0]["name"], "Überprüfung 日本語 🔥");
    assert_eq!(out["checklists"]["groups"][0]["items"][0]["command_template"], "echo 'héllo wörld' {target}");
    assert_eq!(out["checklists"]["groups"][0]["items"][0]["tags"], json!(["ünï"]));
    assert_eq!(out["flows"]["flows"][0]["steps"][0]["checklist_item_name"], "Prüfe ✓");
    assert_eq!(out["variables"]["variables"][0], json!({"key": "klüssel", "value": "wert 値", "var_type": "string", "description": "", "is_default_import": false}));
    // icon, color and collapsed are read when present (Python import).
    let (icon, color, collapsed): (String, String, bool) =
        c.query_row("SELECT icon, color, collapsed FROM checklist_groups", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((icon.as_str(), color.as_str(), collapsed), ("shield", "#ff0000", true));
}

#[test]
fn f04_accepts_per_checklist_format() {
    let c = &mut common::db();
    let doc = json!({"groups": [lib_group("only", json!([{"name": "i", "command_template": "true"}]))]});
    let report = library::import(c, &doc).unwrap();
    assert_eq!((report.groups, report.items), (1, 1));
    assert_eq!(count(c, "SELECT COUNT(*) FROM checklist_groups WHERE project_id IS NULL AND is_template = 1"), 1);
}

#[test]
fn import_honors_flags_and_continues_order() {
    let c = &mut common::db();
    cl::create_group(c, None, &json!({"name": "existing", "is_template": true})).unwrap();
    let doc = wrap_groups(json!([
        {"name": "a", "is_default_import": true, "requires_auth": true, "speed_profile": "stealth", "description": null},
        {"name": "b"}
    ]));
    library::import(c, &doc).unwrap();
    let rows: Vec<(String, i64, bool, bool, String)> = c
        .prepare("SELECT name, order_index, is_default_import, requires_auth, speed_profile FROM checklist_groups ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows[1], ("a".into(), 1, true, true, "stealth".into()));
    assert_eq!(rows[2], ("b".into(), 2, false, false, "default".into()));
}

#[test]
fn roundtrip_keeps_fields() {
    let c = &mut common::db();
    let g = cl::create_group(c, None, &json!({"name": "G", "is_template": true})).unwrap();
    let item = cl::create_item(
        c,
        g,
        &json!({"name": "it", "command_template": "true", "variables": {"a": "1"}, "target_filter": {"tags": ["smb"]}}),
    )
    .unwrap();
    let f = rustabars::flows::create(
        c,
        None,
        &json!({"name": "F", "is_template": true, "steps": [{
            "checklist_item_id": item, "target_mode": "filtered", "target_filter": {"tags": ["web"]}
        }]}),
    )
    .unwrap();
    let exported = library::export(c).unwrap();
    let it = &exported["checklists"]["groups"][0]["items"][0];
    assert_eq!((&it["variables"], &it["target_filter"]), (&json!({"a": "1"}), &json!({"tags": ["smb"]})));
    let step = &exported["flows"]["flows"][0]["steps"][0];
    assert_eq!((&step["target_mode"], &step["target_filter"]), (&json!("filtered"), &json!({"tags": ["web"]})));

    cl::delete_group(c, g, true).unwrap();
    rustabars::flows::delete(c, f).unwrap();
    library::import(c, &exported).unwrap();
    assert_eq!(library::export(c).unwrap(), exported);
}

#[test]
fn flow_steps_resolve_library_items_only() {
    let c = &mut common::db();
    let project = common::seed_project(c, "P");
    let pg = cl::create_group(c, Some(project), &json!({"name": "PG"})).unwrap();
    cl::create_item(c, pg, &json!({"name": "private", "command_template": "true"})).unwrap();
    let doc = json!({"flows": {"flows": [{"name": "F", "steps": [{"checklist_item_name": "private", "order_index": 0}]}]}});
    let report = library::import(c, &doc).unwrap();
    assert_eq!(report.flows, 1);
    assert_eq!(report.warnings.len(), 1);
    let w = &report.warnings[0];
    assert!(w.contains("Flow 'F'") && w.contains("Step 1") && w.contains("'private'"), "{w}");
    assert_eq!(count(c, "SELECT COUNT(*) FROM flow_steps"), 0);
    assert_eq!(count(c, "SELECT COUNT(*) FROM flows WHERE project_id IS NULL AND is_template = 1"), 1);
}

#[test]
fn flow_step_defaults_and_duplicate_names_last_wins() {
    let c = &mut common::db();
    let doc = json!({
        "checklists": {"groups": [lib_group("g", json!([{"name": "dup"}, {"name": "dup"}]))]},
        "flows": {"flows": [{"name": "F", "steps": [
            {"checklist_item_name": "dup"},
            {"checklist_item_name": "dup", "order_index": 5, "on_failure": "continue", "timeout_override": 9}
        ]}]}
    });
    library::import(c, &doc).unwrap();
    let last: i64 = c.query_row("SELECT MAX(id) FROM checklist_items", [], |r| r.get(0)).unwrap();
    let rows: Vec<(i64, i64, String, String, Option<i64>)> = c
        .prepare("SELECT checklist_item_id, order_index, on_failure, target_mode, timeout_override FROM flow_steps ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows[0], (last, 0, "stop".into(), "inherit".into(), None));
    assert_eq!(rows[1], (last, 5, "continue".into(), "inherit".into(), Some(9)));
}

#[test]
fn bad_flow_is_rejected_and_rolls_back_everything() {
    let c = &mut common::db();
    let doc = json!({
        "checklists": {"groups": [lib_group("g", json!([{"name": "i"}]))]},
        "variables": {"variables": [{"key": "k", "value": "v"}]},
        "flows": {"flows": [{"name": "F", "steps": [{"checklist_item_name": "i"}, {"checklist_item_name": "i", "on_failure": "explode"}]}]}
    });
    let err = library::import(c, &doc).unwrap_err().to_string();
    assert!(err.contains("flows.flows[0].steps[1]"), "{err}");
    for table in ["checklist_groups", "checklist_items", "flows", "flow_steps", "library_variables"] {
        assert_eq!(count(c, &format!("SELECT COUNT(*) FROM {table}")), 0, "{table}");
    }
    let err = library::import(c, &json!({"flows": {"flows": [{"steps": []}]}})).unwrap_err().to_string();
    assert!(err.contains("flows.flows[0].name missing"), "{err}");
}

#[test]
fn variables_upsert_by_key() {
    let c = &mut common::db();
    variables::library_upsert(c, "k", &json!("old"), "string", Some("d"), true).unwrap();
    let doc = json!({"variables": {"variables": [
        {"key": "k", "value": "new", "var_type": "int", "description": "nd"},
        {"value": "no key"},
        {"key": "", "value": "empty key"},
        {"key": "n", "value": "v", "is_default_import": true}
    ]}});
    let report = library::import(c, &doc).unwrap();
    assert_eq!(report.variables, 2);
    let vars = variables::library_list(c).unwrap();
    assert_eq!(vars.len(), 2);
    let k = vars.iter().find(|v| v.key == "k").unwrap();
    assert_eq!((k.value.clone(), k.var_type.as_str(), k.description.as_deref(), k.is_default_import), (json!("new"), "int", Some("nd"), true));
    assert!(vars.iter().find(|v| v.key == "n").unwrap().is_default_import);

    // An explicit flag in the file overwrites the existing one.
    library::import(c, &json!({"variables": {"variables": [{"key": "k", "is_default_import": false}]}})).unwrap();
    let k = variables::library_list(c).unwrap().into_iter().find(|v| v.key == "k").unwrap();
    assert!(!k.is_default_import);
    assert_eq!(k.value, json!(""), "missing value resets to the default, as Python does");
}

#[test]
fn rejects_non_object_and_bad_sections() {
    let c = &mut common::db();
    assert!(library::import(c, &json!([1, 2])).is_err());
    let err = library::import(c, &json!({"checklists": {"groups": "nope"}})).unwrap_err().to_string();
    assert!(err.contains("checklists.groups"), "{err}");
    let err = library::import(c, &json!({"checklists": {"groups": [5]}})).unwrap_err().to_string();
    assert!(err.contains("checklists.groups[0]"), "{err}");
    // An empty object imports nothing.
    assert_eq!(library::import(c, &json!({})).unwrap(), ImportReport::default());
}

#[test]
fn export_shape_and_key_order() {
    let c = &mut common::db();
    let g = cl::create_group(c, None, &json!({"name": "G", "is_template": true})).unwrap();
    cl::create_item(c, g, &json!({"name": "i", "command_template": "true"})).unwrap();
    // Trashed groups are exported too.
    let t = cl::create_group(c, None, &json!({"name": "T"})).unwrap();
    cl::delete_group(c, t, false).unwrap();
    // Project groups are not.
    let p = common::seed_project(c, "P");
    cl::create_group(c, Some(p), &json!({"name": "mine"})).unwrap();
    variables::library_upsert(c, "b", &json!("2"), "string", None, false).unwrap();
    variables::library_upsert(c, "a", &json!("1"), "string", None, false).unwrap();

    let out = library::export(c).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&out), ["checklists", "flows", "variables"]);
    let groups = out["checklists"]["groups"].as_array().unwrap();
    assert_eq!(groups.iter().map(|g| g["name"].as_str().unwrap()).collect::<Vec<_>>(), ["G", "T"]);
    assert_eq!(keys(&groups[0]), ["name", "description", "is_default_import", "requires_auth", "speed_profile", "items"]);
    assert_eq!(
        keys(&groups[0]["items"][0]),
        [
            "name", "description", "command_template", "output_regex", "variables", "input_definitions", "storage_policy",
            "parameter_schema", "target_filter", "timeout", "alert_patterns", "finding_template", "tags", "enabled"
        ]
    );
    let vars = out["variables"]["variables"].as_array().unwrap();
    assert_eq!(vars.iter().map(|v| v["key"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(keys(&vars[0]), ["key", "value", "var_type", "description", "is_default_import"]);
}
