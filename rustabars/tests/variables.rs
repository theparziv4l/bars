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

#[test]
fn library_export_shape_and_order() {
    let c = common::db();
    library_upsert(&c, "b", &json!({"x": [1]}), "json", Some("d"), true).unwrap();
    library_upsert(&c, "a", &json!("v"), "string", None, false).unwrap();
    assert_eq!(
        library_export(&c).unwrap(),
        json!({"variables": [
            {"key": "a", "value": "v", "var_type": "string", "description": ""},
            {"key": "b", "value": {"x": [1]}, "var_type": "json", "description": "d"},
        ]})
    );
}

#[test]
fn library_import_upserts_by_key_with_python_defaults() {
    let c = common::db();
    let keep = library_upsert(&c, "old", &json!("1"), "string", Some("d"), true).unwrap();
    let n = library_import(
        &c,
        &json!({"variables": [
            {"key": "old", "value": "2", "var_type": "file", "description": "new"},
            {"key": "bare"},
            {"key": "", "value": "skipped"},
            {"value": "no key"},
            {"key": "nulled", "value": "x", "description": null},
            "not an object",
        ]}),
    )
    .unwrap();
    assert_eq!(n, 3);
    let rows = library_list(&c).unwrap();
    assert_eq!(rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["bare", "nulled", "old"]);
    assert_eq!((rows[0].value.clone(), rows[0].var_type.as_str(), rows[0].description.as_deref()), (json!(""), "string", Some("")));
    assert_eq!(rows[1].description, None);
    assert_eq!(rows[2].id, keep);
    assert_eq!((rows[2].value.clone(), rows[2].var_type.as_str(), rows[2].description.as_deref()), (json!("2"), "file", Some("new")));
    assert!(rows[2].is_default_import);
}

#[test]
fn library_import_rejects_files_without_variables_key() {
    let c = common::db();
    let err = library_import(&c, &json!({"other": []})).unwrap_err();
    assert!(err.to_string().contains("Expected a \"variables\" key"), "{err}");
    assert!(library_import(&c, &json!([])).is_err());
    assert!(library_list(&c).unwrap().is_empty());
}

#[test]
fn library_export_import_roundtrip() {
    let c = common::db();
    library_upsert(&c, "a", &json!(5), "int", Some("n"), false).unwrap();
    library_upsert(&c, "b", &json!(["x"]), "list", None, false).unwrap();
    let dump = library_export(&c).unwrap();
    let other = common::db();
    assert_eq!(library_import(&other, &dump).unwrap(), 2);
    assert_eq!(library_export(&other).unwrap(), dump);
}

#[test]
fn import_library_into_project_creates_and_overwrites_global_scope() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let host = common::seed_host(&c, p, "10.0.0.1");
    let la = library_upsert(&c, "a", &json!("lib-a"), "file", None, false).unwrap();
    let lb = library_upsert(&c, "b", &json!("lib-b"), "string", None, false).unwrap();
    library_upsert(&c, "c", &json!("lib-c"), "string", None, false).unwrap();
    let existing = upsert(&c, p, "a", &json!("mine"), "string", None, None).unwrap();
    let host_scoped = upsert(&c, p, "b", &json!("host-b"), "string", Some(host), None).unwrap();

    assert_eq!(import_library_into_project(&c, p, &[la, lb, 9999, la], None).unwrap(), 2);

    let rows = list(&c, p).unwrap();
    let a = rows.iter().find(|v| v.key == "a").unwrap();
    assert_eq!((a.id, a.value.clone(), a.var_type.as_str()), (existing, json!("lib-a"), "file"));
    // The host-scoped row is untouched; a new global row appears next to it.
    let b: Vec<_> = rows.iter().filter(|v| v.key == "b").collect();
    assert_eq!(b.len(), 2);
    assert_eq!(b.iter().find(|v| v.id == host_scoped).unwrap().value, json!("host-b"));
    assert_eq!(b.iter().find(|v| v.host_id.is_none()).unwrap().value, json!("lib-b"));
    assert!(!rows.iter().any(|v| v.key == "c"));
    assert_eq!(import_library_into_project(&c, p, &[], None).unwrap(), 0);
}

#[test]
fn import_library_into_project_domain_scope() {
    let c = common::db();
    let p = common::seed_project(&c, "P");
    let d = seed_domain(&c, p, "corp.local");
    let la = library_upsert(&c, "a", &json!("lib-a"), "file", None, false).unwrap();
    let lb = library_upsert(&c, "b", &json!("lib-b"), "string", None, false).unwrap();
    let global_a = upsert(&c, p, "a", &json!("global"), "string", None, None).unwrap();
    let domain_a = upsert(&c, p, "a", &json!("old-domain"), "string", None, Some(d)).unwrap();

    assert_eq!(import_library_into_project(&c, p, &[la, lb], Some(d)).unwrap(), 2);

    let rows = list(&c, p).unwrap();
    assert_eq!(rows.len(), 3);
    // The domain row is overwritten in place, the global row is untouched, b is new in the domain.
    let da = rows.iter().find(|v| v.id == domain_a).unwrap();
    assert_eq!((da.value.clone(), da.var_type.as_str(), da.ad_domain_id), (json!("lib-a"), "file", Some(d)));
    assert_eq!(rows.iter().find(|v| v.id == global_a).unwrap().value, json!("global"));
    let b = rows.iter().find(|v| v.key == "b").unwrap();
    assert_eq!((b.ad_domain_id, b.host_id), (Some(d), None));
}

/// A3: concurrent injections of one key must all succeed and leave exactly one row.
#[test]
fn upsert_survives_concurrent_writers_of_the_same_key() {
    use rustabars::db::{self, Paths};
    use std::sync::{Arc, Barrier};

    let paths = Paths::under(&common::tmp("upsert-race"));
    paths.ensure().unwrap();
    let setup = db::open(&paths.db_file()).unwrap();
    let p = common::seed_project(&setup, "P");
    const THREADS: usize = 4;
    const KEYS: usize = 60;
    let barrier = Arc::new(Barrier::new(THREADS));
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            let (file, barrier) = (paths.db_file(), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let c = db::open(&file).unwrap();
                let mut errors = Vec::new();
                for k in 0..KEYS {
                    // Every thread must reach the barrier each round, also after an error.
                    barrier.wait();
                    if let Err(e) = upsert(&c, p, &format!("k{k}"), &json!(t), "string", None, None) {
                        errors.push(format!("key {k}: {e:#}"));
                    }
                }
                errors
            })
        })
        .collect();
    let errors: Vec<String> = workers.into_iter().flat_map(|w| w.join().unwrap()).collect();
    assert!(errors.is_empty(), "{} failed, first: {:?}", errors.len(), errors.first());
    assert_eq!(count(&setup, p), KEYS);
}
