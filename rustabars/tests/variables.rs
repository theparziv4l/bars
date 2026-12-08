mod common;

use rusqlite::{Connection, params};
use rustabars::variables::*;
use serde_json::json;

fn seed_domain(c: &Connection, project_id: i64, name: &str) -> i64 {
    c.execute("INSERT INTO ad_domains (project_id, name) VALUES (?1, ?2)", params![project_id, name]).unwrap();
    c.last_insert_rowid()
}

fn count(c: &Connection, project_id: i64) -> usize {
    list(c, project_id).unwrap().len()
}

#[test]
fn upsert_idempotent_per_scope() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let a = upsert(&c, p, "ports", &json!("80"), "string", None, None).unwrap();
    let b = upsert(&c, p, "ports", &json!("443"), "file", None, None).unwrap();
    assert_eq!(a, b);
    let rows = list(&c, p).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, json!("443"));
    assert_eq!(rows[0].var_type, "file");

    // Host and domain scopes are idempotent too.
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "corp.local");
    let h1 = upsert(&c, p, "ports", &json!(1), "string", Some(h), None).unwrap();
    let h2 = upsert(&c, p, "ports", &json!(2), "string", Some(h), None).unwrap();
    let d1 = upsert(&c, p, "ports", &json!(3), "string", None, Some(d)).unwrap();
    let d2 = upsert(&c, p, "ports", &json!(4), "string", None, Some(d)).unwrap();
    assert_eq!(h1, h2);
    assert_eq!(d1, d2);
    assert_eq!(count(&c, p), 3);
}

#[test]
fn global_host_domain_scopes_coexist() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    let d = seed_domain(&c, p, "corp.local");
    let g = upsert(&c, p, "k", &json!("global"), "string", None, None).unwrap();
    let hv = upsert(&c, p, "k", &json!("host"), "string", Some(h), None).unwrap();
    let dv = upsert(&c, p, "k", &json!("domain"), "string", None, Some(d)).unwrap();
    assert_ne!(g, hv);
    assert_ne!(g, dv);
    assert_ne!(hv, dv);

    let rows = list(&c, p).unwrap();
    assert_eq!(rows.len(), 3);
    let by_id = |id| rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(by_id(g).value, json!("global"));
    assert_eq!((by_id(hv).host_id, by_id(hv).ad_domain_id), (Some(h), None));
    assert_eq!((by_id(dv).host_id, by_id(dv).ad_domain_id), (None, Some(d)));

    // Updating the global row leaves the others untouched.
    upsert(&c, p, "k", &json!("global2"), "string", None, None).unwrap();
    let rows = list(&c, p).unwrap();
    assert_eq!(rows.iter().find(|r| r.id == g).unwrap().value, json!("global2"));
    assert_eq!(rows.iter().find(|r| r.id == hv).unwrap().value, json!("host"));
    assert_eq!(rows.iter().find(|r| r.id == dv).unwrap().value, json!("domain"));

    // Same key in another project is separate.
    let p2 = common::seed_project(&c, "P2");
    upsert(&c, p2, "k", &json!("x"), "string", None, None).unwrap();
    assert_eq!(count(&c, p), 3);
}

#[test]
fn upsert_rejects_empty_key_and_null_value() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    assert!(upsert(&c, p, "", &json!("x"), "string", None, None).is_err());
    assert!(upsert(&c, p, "k", &serde_json::Value::Null, "string", None, None).is_err());
    assert_eq!(count(&c, p), 0);
}

#[test]
fn list_orders_by_key_then_id_and_values_keep_json_shape() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let h = common::seed_host(&c, p, "10.0.0.1");
    upsert(&c, p, "b", &json!({"z": 1, "a": [1, 2]}), "json", None, None).unwrap();
    upsert(&c, p, "a", &json!("s"), "string", Some(h), None).unwrap();
    upsert(&c, p, "a", &json!("t"), "string", None, None).unwrap();
    let rows = list(&c, p).unwrap();
    let keys: Vec<_> = rows.iter().map(|r| (r.key.as_str(), r.host_id.is_some())).collect();
    assert_eq!(keys, [("a", true), ("a", false), ("b", false)]);
    assert_eq!(serde_json::to_string(&rows[2].value).unwrap(), r#"{"z":1,"a":[1,2]}"#);
}

#[test]
fn list_in_domain_filters() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let d = seed_domain(&c, p, "corp.local");
    upsert(&c, p, "g", &json!("1"), "string", None, None).unwrap();
    upsert(&c, p, "d", &json!("2"), "string", None, Some(d)).unwrap();
    let rows = list_in_domain(&c, p, d).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "d");
}

#[test]
fn delete_is_hard_and_missing_errors() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let id = upsert(&c, p, "k", &json!("v"), "string", None, None).unwrap();
    delete(&c, id).unwrap();
    assert_eq!(count(&c, p), 0);
    let raw: i64 = c.query_row("SELECT COUNT(*) FROM project_variables", [], |r| r.get(0)).unwrap();
    assert_eq!(raw, 0);
    assert!(delete(&c, id).is_err());
    // Re-creating after delete works.
    upsert(&c, p, "k", &json!("v2"), "string", None, None).unwrap();
    assert_eq!(count(&c, p), 1);
}

#[test]
fn library_upsert_by_key() {
    let c = common::db();
    let a = library_upsert(&c, "community", &json!("public"), "string", Some("snmp"), true).unwrap();
    let b = library_upsert(&c, "community", &json!("private"), "file", Some("new"), false).unwrap();
    assert_eq!(a, b);
    let rows = library_list(&c).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, json!("private"));
    assert_eq!(rows[0].var_type, "file");
    assert_eq!(rows[0].description.as_deref(), Some("new"));
    // The default-import flag set on create survives an upsert.
    assert!(rows[0].is_default_import);
    assert!(!rows[0].created_at.is_empty());

    assert!(library_upsert(&c, "", &json!(""), "string", None, false).is_err());
}

#[test]
fn library_defaults_and_order() {
    let c = common::db();
    library_upsert(&c, "zeta", &json!(""), "string", None, false).unwrap();
    library_upsert(&c, "alpha", &json!(""), "string", None, false).unwrap();
    let rows = library_list(&c).unwrap();
    assert_eq!(rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["alpha", "zeta"]);
    assert_eq!(rows[0].description.as_deref(), Some(""));
    assert!(!rows[0].is_default_import);
}

#[test]
fn library_update_partial_and_rename_conflict() {
    let c = common::db();
    let a = library_upsert(&c, "a", &json!("1"), "string", Some("d"), false).unwrap();
    library_upsert(&c, "b", &json!("2"), "string", None, false).unwrap();

    library_update(&c, a, &json!({"is_default_import": true, "value": "9"})).unwrap();
    let row = library_list(&c).unwrap().into_iter().find(|r| r.id == a).unwrap();
    assert_eq!(row.value, json!("9"));
    assert!(row.is_default_import);
    assert_eq!(row.description.as_deref(), Some("d"));

    let err = library_update(&c, a, &json!({"key": "b"})).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    library_update(&c, a, &json!({"key": "c"})).unwrap();
    assert!(library_list(&c).unwrap().iter().any(|r| r.key == "c"));
    assert!(library_update(&c, 9999, &json!({"value": "x"})).is_err());
}

#[test]
fn library_delete_and_missing() {
    let c = common::db();
    let id = library_upsert(&c, "a", &json!("1"), "string", None, false).unwrap();
    library_delete(&c, id).unwrap();
    assert!(library_list(&c).unwrap().is_empty());
    assert!(library_delete(&c, id).is_err());
}
