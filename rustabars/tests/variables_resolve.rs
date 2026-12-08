mod common;

use rusqlite::{Connection, params};
use rustabars::checklists::get_item;
use rustabars::parse::output::Extracted;
use rustabars::templating::{Mode, placeholders, render};
use rustabars::variables::*;
use serde_json::{Map, Value, json};

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().expect("object").clone()
}

fn seed_domain(c: &Connection, project_id: i64, name: &str) -> i64 {
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, ?2)", params![project_id, name]).unwrap();
    c.last_insert_rowid()
}

/// A project item with a given name and storage policy.
fn named_item(c: &Connection, project_id: i64, name: &str, policy: &Value) -> i64 {
    let id = common::seed_item(c, Some(project_id), "echo");
    c.execute(
        "UPDATE checklist_items SET name = ?1, storage_policy = ?2 WHERE id = ?3",
        params![name, policy.to_string(), id],
    )
    .unwrap();
    id
}

fn seed_exec(c: &Connection, item_id: i64, host_id: Option<i64>) -> i64 {
    c.execute("INSERT INTO executions (item_id, host_id, command) VALUES (?1, ?2, 'x')", params![item_id, host_id])
        .unwrap();
    c.last_insert_rowid()
}

fn seed_out(c: &Connection, exec_id: i64, key: &str, value: &str, data_type: &str) {
    c.execute(
        "INSERT INTO execution_outputs (execution_id, \"key\", value, data_type) VALUES (?1, ?2, ?3, ?4)",
        params![exec_id, key, value, data_type],
    )
    .unwrap();
}

fn ctx(c: &Connection, p: i64, host: Option<i64>, domain: Option<i64>, caller: Value) -> VarCtx {
    build_ctx(c, p, host, domain, &obj(caller)).unwrap()
}

/// Render in raw mode, return (text, unresolved).
fn r(ctx: &VarCtx, t: &str) -> (String, Vec<String>) {
    let out = render(t, Mode::Raw, &|p| ctx.resolve(p));
    (out.text, out.unresolved)
}

fn ex(k: &str, v: Value, t: &str) -> Extracted {
    Extracted { key: k.into(), value: v, data_type: t.into() }
}

#[test]
fn precedence_matrix() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "corp.local");
    let item = named_item(&c, p, "Scan", &json!({}));
    let e = seed_exec(&c, item, None);
    for k in ["k1", "k2", "k3", "k4", "k5"] {
        upsert(&c, p, k, &json!("global"), "string", None, None).unwrap();
    }
    for k in ["k2", "k3", "k4"] {
        upsert(&c, p, k, &json!("domain"), "string", None, Some(d)).unwrap();
    }
    for k in ["k3", "k4"] {
        upsert(&c, p, k, &json!("host"), "string", Some(h), None).unwrap();
    }
    // caller beats everything; stored outputs only fill keys nothing else set
    for k in ["k1", "k2", "k3", "k4", "k5", "k6"] {
        seed_out(&c, e, k, "output", "string");
    }
    let x = ctx(&c, p, Some(h), Some(d), json!({"k4": "caller"}));
    let get = |k: &str| x.vars.get(k).cloned();
    assert_eq!(get("k1"), Some(json!("global")));
    assert_eq!(get("k2"), Some(json!("domain")));
    assert_eq!(get("k3"), Some(json!("host")));
    assert_eq!(get("k4"), Some(json!("caller")));
    assert_eq!(get("k5"), Some(json!("global")));
    assert_eq!(get("k6"), Some(json!("output")));

    // Without the host the host layer disappears, without the domain too.
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(x.vars.get("k3"), Some(&json!("global")));
    assert_eq!(x.vars.get("k2"), Some(&json!("global")));
    let x = ctx(&c, p, None, Some(d), json!({}));
    assert_eq!(x.vars.get("k3"), Some(&json!("domain")));
}

#[test]
fn host_scoped_vars_only_for_that_host() {
    // verify_host_vars.py: each host sees its own injected value, never the other's.
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let a = common::seed_host(&c, p, "10.0.0.1");
    let b = common::seed_host(&c, p, "10.0.0.2");
    let item = named_item(&c, p, "Ports", &json!({"variable_mapping": {"ports": "open_ports"}}));
    let it = get_item(&c, item).unwrap().item;
    let put = |host, v: &str| inject_outputs(&c, p, Some(host), &it, &[ex("ports", json!(v), "string")]).unwrap();
    assert_eq!(put(a, "80,443"), ["open_ports"]);
    put(b, "22,8080");
    assert_eq!(ctx(&c, p, Some(a), None, json!({})).vars["open_ports"], json!("80,443"));
    assert_eq!(ctx(&c, p, Some(b), None, json!({})).vars["open_ports"], json!("22,8080"));
    assert!(ctx(&c, p, None, None, json!({})).vars.get("open_ports").is_none());
}

#[test]
fn domain_from_host_extra_data() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "corp.local");
    seed_domain(&c, p, "other.local");
    upsert(&c, p, "dc", &json!("dc1"), "string", None, Some(d)).unwrap();
    let set_domain = |name: &str| {
        c.execute("UPDATE hosts SET extra_data = ?1 WHERE id = ?2", params![json!({"domain": name}).to_string(), h])
            .unwrap();
    };
    set_domain("corp.local");
    assert_eq!(ctx(&c, p, Some(h), None, json!({})).vars["dc"], json!("dc1"));
    // exact, case-sensitive match
    set_domain("CORP.local");
    assert!(ctx(&c, p, Some(h), None, json!({})).vars.get("dc").is_none());
}

#[test]
fn empty_is_unset_everywhere() {
    // F8: an empty value in any layer does not hide a lower non-empty one, and an empty
    // caller value never beats a project value.
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "corp.local");
    upsert(&c, p, "a", &json!("g"), "string", None, None).unwrap();
    upsert(&c, p, "a", &json!(""), "string", None, Some(d)).unwrap();
    upsert(&c, p, "a", &json!([]), "string", Some(h), None).unwrap();
    upsert(&c, p, "b", &json!("g"), "string", None, None).unwrap();
    upsert(&c, p, "b", &json!({}), "string", Some(h), None).unwrap();
    upsert(&c, p, "zero", &json!(0), "string", None, None).unwrap();
    upsert(&c, p, "off", &json!(false), "string", None, None).unwrap();
    upsert(&c, p, "only_empty", &json!(""), "string", None, None).unwrap();
    let x = ctx(&c, p, Some(h), Some(d), json!({"a": "", "b": [], "c": null, "d": {}}));
    assert_eq!(x.vars["a"], json!("g"));
    assert_eq!(x.vars["b"], json!("g"));
    assert_eq!(x.vars["zero"], json!(0));
    assert_eq!(x.vars["off"], json!(false));
    for k in ["only_empty", "c", "d"] {
        assert!(!x.vars.contains_key(k), "{k} must be unset");
    }
    let (text, unresolved) = r(&x, "{a} {zero} {off} {only_empty} {c}");
    assert_eq!(text, "g 0 false {only_empty} {c}");
    assert_eq!(unresolved, ["{only_empty}", "{c}"]);

    // An empty stored output is unset too.
    let item = named_item(&c, p, "S", &json!({}));
    let e = seed_exec(&c, item, None);
    seed_out(&c, e, "out", "", "string");
    assert!(!ctx(&c, p, None, None, json!({})).vars.contains_key("out"));

    // A hand-built context treats empties as unset when resolving, too.
    let mut y = VarCtx::default();
    y.vars.insert("e".into(), json!(""));
    assert_eq!(r(&y, "{e}").1, ["{e}"]);
}

#[test]
fn stored_outputs_typed_and_filtered() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let other = common::seed_host(&c, p, "10.0.0.2");
    let item = named_item(&c, p, "Scan", &json!({}));
    let global = seed_exec(&c, item, None);
    let host_run = seed_exec(&c, item, Some(h));
    let other_run = seed_exec(&c, item, Some(other));
    seed_out(&c, global, "n", "5", "int");
    seed_out(&c, global, "f", "1.5", "float");
    seed_out(&c, global, "yes", "Yes", "bool");
    seed_out(&c, global, "no", "0", "bool");
    seed_out(&c, global, "ports", "[80, 443]", "list");
    seed_out(&c, global, "py", "['a', 'b']", "list");
    seed_out(&c, global, "s", "text", "string");
    seed_out(&c, host_run, "s", "host-text", "string");
    seed_out(&c, other_run, "s", "other-text", "string");
    seed_out(&c, other_run, "only_other", "x", "string");

    let x = ctx(&c, p, Some(h), None, json!({}));
    assert_eq!(x.vars["n"], json!(5));
    assert_eq!(x.vars["f"], json!(1.5));
    assert_eq!(x.vars["yes"], json!(true));
    assert_eq!(x.vars["no"], json!(false));
    assert_eq!(x.vars["ports"], json!([80, 443]));
    assert_eq!(x.vars["py"], json!(["a", "b"]));
    assert_eq!(x.vars["s"], json!("host-text")); // newest wins
    assert!(!x.vars.contains_key("only_other"));
    assert!(x.outputs_by_execution.contains_key(&host_run));
    assert!(!x.outputs_by_execution.contains_key(&other_run));

    // Without a host only the host-less runs count.
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(x.vars["s"], json!("text"));
    assert!(!x.outputs_by_execution.contains_key(&host_run));

    // Soft-deleted runs are ignored.
    c.execute("UPDATE executions SET deleted_at = '2026-01-01' WHERE id = ?1", params![global]).unwrap();
    assert!(ctx(&c, p, None, None, json!({})).vars.is_empty());
}

#[test]
fn execution_refs() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let item = named_item(&c, p, "Nmap Scan", &json!({}));
    let e1 = seed_exec(&c, item, None);
    let e2 = seed_exec(&c, item, None);
    seed_out(&c, e1, "ports", "[22]", "list");
    seed_out(&c, e2, "ports", "[80, 443]", "list");
    seed_out(&c, e2, "info", r#"{"os": {"name": "linux"}}"#, "json");
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(r(&x, &format!("{{{e1}.ports[0]}} {{{e2}.ports[1]}}")).0, "22 443");
    assert_eq!(r(&x, &format!("{{{e2}.info.os.name}}")).0, "linux");
    assert_eq!(r(&x, &format!("{{{e2}.ports[*]}}")).0, "80 443");
    // an execution without outputs resolves to nothing
    assert_eq!(r(&x, "{999.ports}").1, ["{999.ports}"]);
    // overflowing id is unresolved, not a panic
    assert_eq!(r(&x, "{99999999999999999999999.k}").1.len(), 1);
}

#[test]
fn no_item_id_alias() {
    // F7: the Python context also stored outputs under the checklist item id, colliding with
    // execution ids. Here an id that is only an item id resolves to nothing.
    let c = common::db();
    let p = common::seed_project(&c, "P");
    for _ in 0..3 {
        named_item(&c, p, "Pad", &json!({}));
    }
    let item = named_item(&c, p, "Scan", &json!({}));
    let e = seed_exec(&c, item, None);
    assert_ne!(item, e);
    seed_out(&c, e, "ports", "[1]", "list");
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(r(&x, &format!("{{{e}.ports[0]}}")).0, "1");
    let alias = format!("{{{item}.ports[0]}}");
    assert_eq!(r(&x, &alias).1, [alias]);
}

#[test]
fn newer_empty_output_unsets_older_value() {
    // Python: the newest output for a key wins even when empty, so {key} ends up unset.
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let item = named_item(&c, p, "Scan", &json!({}));
    let old = seed_exec(&c, item, None);
    let new = seed_exec(&c, item, None);
    seed_out(&c, old, "k", "old", "string");
    seed_out(&c, old, "other", "kept", "string");
    seed_out(&c, new, "k", "", "string");
    seed_out(&c, old, "prj", "old", "string");
    seed_out(&c, new, "prj", "", "string");
    upsert(&c, p, "prj", &json!("project"), "string", None, None).unwrap();
    let x = ctx(&c, p, None, None, json!({}));
    assert!(!x.vars.contains_key("k"));
    assert_eq!(r(&x, "{k}").1, ["{k}"]);
    assert_eq!(x.vars["other"], json!("kept"));
    // a project value (or caller value) is never touched by outputs
    assert_eq!(x.vars["prj"], json!("project"));
    let x = ctx(&c, p, None, None, json!({"k": "caller"}));
    assert_eq!(x.vars["k"], json!("caller"));
}

#[test]
fn non_string_host_domain_is_ignored() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "123");
    upsert(&c, p, "dc", &json!("dc1"), "string", None, Some(d)).unwrap();
    upsert(&c, p, "g", &json!("global"), "string", None, None).unwrap();
    for extra in [json!({"domain": 123}), json!({"domain": ["x"]}), json!({"domain": null}), json!({"domain": {"a": 1}})] {
        c.execute("UPDATE hosts SET extra_data = ?1 WHERE id = ?2", params![extra.to_string(), h]).unwrap();
        let x = ctx(&c, p, Some(h), None, json!({}));
        assert!(!x.vars.contains_key("dc"), "{extra}");
        assert_eq!(x.vars["g"], json!("global"));
    }
}

#[test]
fn inject_rejects_project_mismatch() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let q = common::seed_project(&c, "Q");
    let item = named_item(&c, p, "I", &json!({"variable_mapping": {"a": "k"}}));
    let it = get_item(&c, item).unwrap().item;
    let e = [ex("a", json!("1"), "string")];
    assert!(inject_outputs(&c, q, None, &it, &e).is_err());
    assert!(list(&c, q).unwrap().is_empty() && list(&c, p).unwrap().is_empty());
    assert_eq!(inject_outputs(&c, p, None, &it, &e).unwrap(), ["k"]);
}

#[test]
fn latest_item_ref() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let item = named_item(&c, p, "Nmap Scan", &json!({}));
    let other = named_item(&c, p, "Other", &json!({}));
    let e1 = seed_exec(&c, item, None);
    let e2 = seed_exec(&c, item, None);
    let e3 = seed_exec(&c, other, None);
    seed_out(&c, e1, "ports", "[22]", "list");
    seed_out(&c, e1, "old_only", "x", "string");
    seed_out(&c, e2, "ports", "[80]", "list");
    seed_out(&c, e3, "ports", "[3389]", "list");
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(x.outputs_by_item["Nmap Scan"]["ports"], json!([80]));
    assert_eq!(r(&x, "{Nmap Scan.ports[0]}").0, "80");
    assert_eq!(r(&x, "{latest:Nmap Scan.ports[0]}").0, "80");
    assert_eq!(r(&x, "{Other.ports[0]}").0, "3389");
    // only the newest execution of the item counts
    assert_eq!(r(&x, "{Nmap Scan.old_only}").1, ["{Nmap Scan.old_only}"]);
    assert_eq!(r(&x, "{Missing.ports}").1, ["{Missing.ports}"]);
    // a ref placeholder is not a simple variable
    assert!(placeholders("{Nmap Scan.ports}")[0].scope.is_some());
}

#[test]
fn index_on_flow_output() {
    // F7: a flow output is a {value, data_type, match_count} wrapper; indexing sees the value.
    let mut x = VarCtx::default();
    x.stage_outputs.insert(
        2,
        obj(json!({
            "ports": {"value": [80, 443], "data_type": "list", "match_count": 2},
            "host": {"value": "10.0.0.1", "data_type": "string", "match_count": 1},
            "info": {"value": {"os": "linux"}, "data_type": "dict", "match_count": 1},
            "plain": [1, 2],
        })),
    );
    assert_eq!(r(&x, "{2.ports[0]}"), ("80".into(), vec![]));
    assert_eq!(r(&x, "{2.ports[1]}").0, "443");
    assert_eq!(r(&x, "{2.ports[*]}").0, "80 443");
    assert_eq!(r(&x, "{2.ports}").0, "80 443"); // unwrapped by render
    assert_eq!(r(&x, "{2.host}").0, "10.0.0.1");
    assert_eq!(r(&x, "{2.info.os}").0, "linux");
    assert_eq!(r(&x, "{2.plain[1]}").0, "2");
    // out of range / wrong type stay unresolved
    assert_eq!(r(&x, "{2.ports[5]}").1, ["{2.ports[5]}"]);
    assert_eq!(r(&x, "{2.host[0]}").1, ["{2.host[0]}"]);
    assert_eq!(r(&x, "{3.ports[0]}").1, ["{3.ports[0]}"]);

    // Stage outputs and execution ids are separate key spaces: stage 2 wins over execution 2,
    // execution ids that are not stage indexes still resolve.
    x.outputs_by_execution.insert(2, obj(json!({"ports": [1]})));
    x.outputs_by_execution.insert(7, obj(json!({"ports": [7, 8]})));
    assert_eq!(r(&x, "{2.ports[0]}").0, "80");
    assert_eq!(r(&x, "{7.ports[1]}").0, "8");
    // a stage that lacks the key does not fall through to the execution with the same number
    assert_eq!(r(&x, "{2.nope}").1, ["{2.nope}"]);

    // Wrapped values in stored outputs are unwrapped before indexing too.
    x.outputs_by_item.insert("Scan".into(), obj(json!({"p": {"value": [5, 6], "data_type": "list"}})));
    assert_eq!(r(&x, "{Scan.p[1]}").0, "6");
}

#[test]
fn inject_skips_error_type() {
    // test_parse_extraction_errors: error and empty results are skipped and never overwrite
    // an existing value (F15).
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let item = named_item(
        &c,
        p,
        "I",
        &json!({"variable_mapping": {"a": "good", "b": "bad", "c": "empty", "e": "empty_list"}}),
    );
    upsert(&c, p, "bad", &json!("keep-me"), "string", None, None).unwrap();
    let it = get_item(&c, item).unwrap().item;
    let written = inject_outputs(
        &c,
        p,
        None,
        &it,
        &[
            ex("a", json!("80"), "string"),
            ex("b", json!("Extraction Failed: boom"), "error"),
            ex("c", json!(""), "string"),
            ex("e", json!([]), "list"),
            ex("unmapped", json!("x"), "string"),
        ],
    )
    .unwrap();
    assert_eq!(written, ["good"]);
    let rows: Vec<(String, Value)> = list(&c, p).unwrap().into_iter().map(|v| (v.key, v.value)).collect();
    assert_eq!(rows, [("bad".to_string(), json!("keep-me")), ("good".to_string(), json!("80"))]);
}

#[test]
fn build_ctx_skips_stored_error_outputs() {
    // F15: an error-typed extraction stored by an older run never reaches vars or the output maps.
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let item = named_item(&c, p, "Scan", &json!({}));
    let run = seed_exec(&c, item, None);
    seed_out(&c, run, "good", "80", "string");
    seed_out(&c, run, "bad", "Extraction Failed: boom", "error");
    let x = ctx(&c, p, None, None, json!({}));
    assert_eq!(x.vars["good"], json!("80"));
    assert!(!x.vars.contains_key("bad"));
    assert!(!x.outputs_by_execution[&run].contains_key("bad"));
    assert!(!x.outputs_by_item["Scan"].contains_key("bad"));
    assert_eq!(r(&x, "{Scan.bad}").1, ["{Scan.bad}"]);
    assert_eq!(r(&x, "{bad}").1, ["{bad}"]);
}

#[test]
fn inject_rules() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let s = |k: &str, v: Value| ex(k, v, "string");

    // no mapping: nothing is injected
    let plain = named_item(&c, p, "Plain", &json!({}));
    let it = get_item(&c, plain).unwrap().item;
    assert!(inject_outputs(&c, p, None, &it, &[s("a", json!("1"))]).unwrap().is_empty());
    assert!(list(&c, p).unwrap().is_empty());

    // {host_id} in the target key, host scope, native type, 0/false are real values, var_type kept
    let item = named_item(&c, p, "Mapped", &json!({"variable_mapping": {"n": "n_{host_id}", "z": "zero", "f": "flag"}}));
    let it = get_item(&c, item).unwrap().item;
    upsert(&c, p, "zero", &json!(9), "file", Some(h), None).unwrap();
    let keys = inject_outputs(&c, p, Some(h), &it, &[s("n", json!([1, 2])), s("z", json!(0)), s("f", json!(false))])
        .unwrap();
    assert_eq!(keys, [format!("n_{h}"), "zero".to_string(), "flag".to_string()]);
    let vars = list(&c, p).unwrap();
    let get = |k: &str| vars.iter().find(|v| v.key == k).unwrap();
    assert_eq!(get(&format!("n_{h}")).value, json!([1, 2]));
    assert_eq!(get(&format!("n_{h}")).host_id, Some(h));
    assert_eq!(get(&format!("n_{h}")).ad_domain_id, None);
    assert_eq!(get("zero").value, json!(0));
    assert_eq!(get("zero").var_type, "file"); // updating keeps the type, like Python
    assert_eq!(get("flag").value, json!(false));

    // without a host the placeholder is left as written and the variable is global
    let keys = inject_outputs(&c, p, None, &it, &[s("n", json!("x"))]).unwrap();
    assert_eq!(keys, ["n_{host_id}"]);
    let v = list(&c, p).unwrap().into_iter().find(|v| v.key == "n_{host_id}").unwrap();
    assert_eq!((v.value, v.host_id), (json!("x"), None));

    // idempotent: a second injection updates, no duplicate row
    let before = list(&c, p).unwrap().len();
    inject_outputs(&c, p, Some(h), &it, &[s("z", json!(5))]).unwrap();
    assert_eq!(list(&c, p).unwrap().len(), before);

    // library items (no project) never inject
    let lib = common::seed_item(&c, None, "echo");
    let policy = json!({"variable_mapping": {"n": "k"}}).to_string();
    c.execute("UPDATE checklist_items SET storage_policy = ?1 WHERE id = ?2", params![policy, lib]).unwrap();
    let it = get_item(&c, lib).unwrap().item;
    assert!(inject_outputs(&c, p, None, &it, &[s("n", json!("1"))]).unwrap().is_empty());
}
