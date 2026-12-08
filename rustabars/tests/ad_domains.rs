mod common;

use rustabars::ad_domains;
use serde_json::json;

fn count(c: &rusqlite::Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn list_order() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let other = common::seed_project(&c, "other");
    let b = ad_domains::create(&c, p, &json!({"name": "b.local"})).unwrap();
    let a = ad_domains::create(&c, p, &json!({"name": "a.local"})).unwrap();
    ad_domains::create(&c, other, &json!({"name": "x.local"})).unwrap();
    // Same created_at: the id breaks the tie (F25).
    c.execute("UPDATE ad_domains SET created_at = '2026-01-01 00:00:00.000'", []).unwrap();
    let gone = ad_domains::create(&c, p, &json!({"name": "gone.local"})).unwrap();
    ad_domains::delete(&c, gone).unwrap();
    let ids: Vec<i64> = ad_domains::list(&c, p).unwrap().iter().map(|d| d.id).collect();
    assert_eq!(ids, vec![b, a]);
}

#[test]
fn get_hides_deleted() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    assert_eq!(ad_domains::get(&c, id).unwrap().name, "corp.local");
    ad_domains::delete(&c, id).unwrap();
    assert!(ad_domains::get(&c, id).is_err());
    assert!(ad_domains::get(&c, id + 100).is_err());
}

#[test]
fn create_validates() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let q = common::seed_project(&c, "q");
    // Missing name is a clean error, not a crash.
    assert!(ad_domains::create(&c, p, &json!({})).is_err());
    assert!(ad_domains::create(&c, p, &json!({"name": null})).is_err());
    assert!(ad_domains::create(&c, p, &json!({"name": "   "})).is_err());
    assert!(ad_domains::create(&c, p, &json!({"name": 5})).is_err());
    assert!(ad_domains::create(&c, 9999, &json!({"name": "x"})).is_err());
    // Parent must exist, be live, and belong to the same project.
    assert!(ad_domains::create(&c, p, &json!({"name": "c", "parent_domain_id": 9999})).is_err());
    let foreign = ad_domains::create(&c, q, &json!({"name": "f.local"})).unwrap();
    assert!(ad_domains::create(&c, p, &json!({"name": "c", "parent_domain_id": foreign})).is_err());
    let dead = ad_domains::create(&c, p, &json!({"name": "d.local"})).unwrap();
    ad_domains::delete(&c, dead).unwrap();
    assert!(ad_domains::create(&c, p, &json!({"name": "c", "parent_domain_id": dead})).is_err());
    assert_eq!(count(&c, "SELECT COUNT(*) FROM ad_domains WHERE name = 'c'"), 0);
}

#[test]
fn create_stores_fields() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let id = ad_domains::create(
        &c,
        p,
        &json!({"name": "corp.local", "netbios_name": "CORP", "dc_ip": "10.0.0.5", "dc_fqdn": "dc1.corp.local",
                "description": "main", "trust_type": "parent", "extra_data": {"k": 1}}),
    )
    .unwrap();
    let d = ad_domains::get(&c, id).unwrap();
    assert_eq!(d.project_id, p);
    assert_eq!(d.netbios_name.as_deref(), Some("CORP"));
    assert_eq!(d.dc_ip.as_deref(), Some("10.0.0.5"));
    assert_eq!(d.dc_fqdn.as_deref(), Some("dc1.corp.local"));
    assert_eq!(d.description.as_deref(), Some("main"));
    assert_eq!(d.trust_type.as_deref(), Some("parent"));
    assert_eq!(d.extra_data, json!({"k": 1}));
    assert!(d.deleted_at.is_none());
    // Defaults: optional fields NULL, extra_data {}.
    let bare = ad_domains::get(&c, ad_domains::create(&c, p, &json!({"name": "b"})).unwrap()).unwrap();
    assert!(bare.netbios_name.is_none() && bare.trust_type.is_none() && bare.parent_domain_id.is_none());
    assert_eq!(bare.extra_data, json!({}));
}

#[test]
fn update_fields() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let parent = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    let id = ad_domains::create(
        &c,
        p,
        &json!({"name": "child.corp.local", "netbios_name": "CHILD", "description": "d", "extra_data": {"old": true}}),
    )
    .unwrap();
    ad_domains::update(
        &c,
        id,
        &json!({"name": "kid.corp.local", "dc_ip": "10.0.0.9", "dc_fqdn": "dc.kid", "trust_type": "child",
                "parent_domain_id": parent, "extra_data": {"new": 1}, "description": null}),
    )
    .unwrap();
    let d = ad_domains::get(&c, id).unwrap();
    assert_eq!(d.name, "kid.corp.local");
    assert_eq!(d.netbios_name.as_deref(), Some("CHILD")); // not provided: untouched
    assert_eq!(d.dc_ip.as_deref(), Some("10.0.0.9"));
    assert_eq!(d.dc_fqdn.as_deref(), Some("dc.kid"));
    assert_eq!(d.trust_type.as_deref(), Some("child"));
    assert_eq!(d.parent_domain_id, Some(parent));
    assert_eq!(d.description, None); // explicit null clears
    assert_eq!(d.extra_data, json!({"new": 1})); // replaced, not merged

    // Null name is ignored; null parent clears; null extra_data is ignored.
    ad_domains::update(&c, id, &json!({"name": null, "parent_domain_id": null, "extra_data": null})).unwrap();
    let d = ad_domains::get(&c, id).unwrap();
    assert_eq!(d.name, "kid.corp.local");
    assert_eq!(d.parent_domain_id, None);
    assert_eq!(d.extra_data, json!({"new": 1}));

    // Empty patch is a no-op; unknown or deleted id is an error.
    ad_domains::update(&c, id, &json!({})).unwrap();
    assert!(ad_domains::update(&c, 9999, &json!({"name": "x"})).is_err());
    ad_domains::delete(&c, parent).unwrap();
    assert!(ad_domains::update(&c, parent, &json!({"name": "x"})).is_err());
}

#[test]
fn update_validates() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let q = common::seed_project(&c, "q");
    let id = ad_domains::create(&c, p, &json!({"name": "a"})).unwrap();
    let foreign = ad_domains::create(&c, q, &json!({"name": "f"})).unwrap();
    assert!(ad_domains::update(&c, id, &json!({"parent_domain_id": id})).is_err());
    assert!(ad_domains::update(&c, id, &json!({"parent_domain_id": foreign})).is_err());
    assert!(ad_domains::update(&c, id, &json!({"parent_domain_id": 9999})).is_err());
    assert!(ad_domains::update(&c, id, &json!({"name": ""})).is_err());
    // A rejected patch changes nothing, even the fields that were valid.
    assert!(ad_domains::update(&c, id, &json!({"dc_ip": "1.1.1.1", "parent_domain_id": id})).is_err());
    let d = ad_domains::get(&c, id).unwrap();
    assert_eq!((d.parent_domain_id, d.dc_ip), (None, None));
}

#[test]
fn update_keeps_deleted_parent() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let parent = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    let child = ad_domains::create(&c, p, &json!({"name": "eu", "parent_domain_id": parent})).unwrap();
    ad_domains::delete(&c, parent).unwrap();
    // The edit form resends the unchanged (now deleted) parent: accepted.
    ad_domains::update(&c, child, &json!({"name": "x", "parent_domain_id": parent})).unwrap();
    let d = ad_domains::get(&c, child).unwrap();
    assert_eq!((d.name.as_str(), d.parent_domain_id), ("x", Some(parent)));
    // Changing to a different deleted parent is still rejected.
    let other = ad_domains::create(&c, p, &json!({"name": "o"})).unwrap();
    ad_domains::delete(&c, other).unwrap();
    assert!(ad_domains::update(&c, child, &json!({"parent_domain_id": other})).is_err());
}

#[test]
fn parent_child_tree() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let root = ad_domains::create(&c, p, &json!({"name": "corp.local", "trust_type": "parent"})).unwrap();
    let kid = ad_domains::create(
        &c,
        p,
        &json!({"name": "eu.corp.local", "trust_type": "child", "parent_domain_id": root}),
    )
    .unwrap();
    let other = ad_domains::create(&c, p, &json!({"name": "partner.local", "trust_type": "forest_trust"})).unwrap();
    let all = ad_domains::list(&c, p).unwrap();
    let parents: Vec<(i64, Option<i64>)> = all.iter().map(|d| (d.id, d.parent_domain_id)).collect();
    assert_eq!(parents, vec![(root, None), (kid, Some(root)), (other, None)]);

    // Deleting the parent soft-deletes it; the child keeps its parent id.
    ad_domains::delete(&c, root).unwrap();
    let left = ad_domains::list(&c, p).unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(left[0].id, kid);
    assert_eq!(left[0].parent_domain_id, Some(root));
}

#[test]
fn f12_delete_removes_domain_variables() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let d = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    let keep = ad_domains::create(&c, p, &json!({"name": "other.local"})).unwrap();
    let host = common::seed_host(&c, p, "10.0.0.1");
    let var = |key: &str, dom: Option<i64>, host: Option<i64>| {
        c.execute(
            "INSERT INTO project_variables (project_id, \"key\", value, ad_domain_id, host_id) VALUES (?1, ?2, '\"v\"', ?3, ?4)",
            rusqlite::params![p, key, dom, host],
        )
        .unwrap();
    };
    var("user", Some(d), None);
    var("pass", Some(d), None);
    var("user", Some(keep), None); // other domain
    var("user", None, None); // same-key global row must survive untouched
    var("h", None, Some(host)); // host-scoped

    ad_domains::delete(&c, d).unwrap();

    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM project_variables WHERE ad_domain_id = {d}")), 0);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables"), 3);
    // No domain variable was turned into a global row.
    assert_eq!(count(&c, "SELECT COUNT(*) FROM project_variables WHERE ad_domain_id IS NULL AND host_id IS NULL"), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM project_variables WHERE ad_domain_id = {keep}")), 1);
    assert!(ad_domains::delete(&c, d).is_err()); // already deleted
}

#[test]
fn delete_detaches_groups() {
    let c = common::db();
    let p = common::seed_project(&c, "p");
    let d = ad_domains::create(&c, p, &json!({"name": "corp.local"})).unwrap();
    let keep = ad_domains::create(&c, p, &json!({"name": "other.local"})).unwrap();
    for (name, dom) in [("g1", Some(d)), ("g2", Some(keep)), ("g3", None)] {
        c.execute(
            "INSERT INTO checklist_groups (project_id, ad_domain_id, name) VALUES (?1, ?2, ?3)",
            rusqlite::params![p, dom, name],
        )
        .unwrap();
        c.execute(
            "INSERT INTO flows (project_id, ad_domain_id, name) VALUES (?1, ?2, ?3)",
            rusqlite::params![p, dom, name],
        )
        .unwrap();
    }
    ad_domains::delete(&c, d).unwrap();
    let dom_of = |table: &str, name: &str| -> Option<i64> {
        c.query_row(&format!("SELECT ad_domain_id FROM {table} WHERE name = ?1"), [name], |r| r.get(0)).unwrap()
    };
    for t in ["checklist_groups", "flows"] {
        assert_eq!(dom_of(t, "g1"), None, "{t} detached");
        assert_eq!(dom_of(t, "g2"), Some(keep), "{t} of other domain untouched");
        assert_eq!(dom_of(t, "g3"), None);
        assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM {t}")), 3, "{t} rows kept");
    }
    let deleted: Option<String> =
        c.query_row("SELECT deleted_at FROM ad_domains WHERE id = ?1", [d], |r| r.get(0)).unwrap();
    assert!(deleted.is_some());
}
