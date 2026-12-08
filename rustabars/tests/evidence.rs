mod common;

use rusqlite::Connection;
use rustabars::db::Paths;
use rustabars::{evidence, findings};
use serde_json::json;
use std::path::{Path, PathBuf};

const CAP: u64 = 25 * 1024 * 1024;

struct Fx {
    c: Connection,
    paths: Paths,
    root: PathBuf,
    project: i64,
}

fn fx() -> Fx {
    let root = common::tmp("evidence");
    let paths = Paths::under(&root);
    paths.ensure().unwrap();
    let c = common::db();
    let project = common::seed_project(&c, "p");
    Fx { c, paths, root, project }
}

fn src(f: &Fx, name: &str, bytes: &[u8]) -> PathBuf {
    let p = f.root.join("src").join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, bytes).unwrap();
    p
}

fn row(f: &Fx, id: i64) -> rustabars::model::Evidence {
    f.c.query_row("SELECT * FROM evidence WHERE id = ?1", [id], rustabars::model::Evidence::from_row).unwrap()
}

fn count(f: &Fx) -> i64 {
    f.c.query_row("SELECT COUNT(*) FROM evidence", [], |r| r.get(0)).unwrap()
}

#[test]
fn upload_cap_name_and_kind() {
    let f = fx();
    let finding = findings::create(&f.c, f.project, &json!({"title": "t"})).unwrap();
    let p = src(&f, "proof.txt", b"hello");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, Some(finding), None, &p, Some("cap")).unwrap();
    let e = row(&f, id);
    assert_eq!(e.kind, "file");
    assert_eq!(e.filename.as_deref(), Some("proof.txt"));
    assert_eq!(e.mime.as_deref(), Some("text/plain"));
    assert_eq!(e.caption.as_deref(), Some("cap"));
    assert_eq!(e.project_id, Some(f.project));
    assert_eq!(e.finding_id, Some(finding));
    let rel = e.local_path.unwrap();
    let re = regex::Regex::new(&format!(r"^evidence/{}/[0-9a-f]{{32}}_proof\.txt$", f.project)).unwrap();
    assert!(re.is_match(&rel), "{rel}");
    let stored = f.paths.evidence_dir().parent().unwrap().join(&rel);
    assert_eq!(std::fs::read(stored).unwrap(), b"hello");

    // Images become screenshots; extension match is case-insensitive.
    let img = src(&f, "shot.PNG", b"\x89PNG");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &img, None).unwrap();
    let e = row(&f, id);
    assert_eq!((e.kind.as_str(), e.mime.as_deref()), ("screenshot", Some("image/png")));

    // Unknown extension.
    let bin = src(&f, "blob.xyz", b"1");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &bin, None).unwrap();
    assert_eq!(row(&f, id).mime.as_deref(), Some("application/octet-stream"));

    // Two uploads of the same name never collide.
    let a = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &p, None).unwrap();
    let b = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &p, None).unwrap();
    assert_ne!(row(&f, a).local_path, row(&f, b).local_path);
}

#[test]
fn evidence_size_cap() {
    let f = fx();
    let at = f.root.join("src/at_cap.bin");
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::File::create(&at).unwrap().set_len(CAP).unwrap();
    assert!(evidence::attach_file(&f.c, &f.paths, f.project, None, None, &at, None).is_ok());

    let over = f.root.join("src/over.bin");
    std::fs::File::create(&over).unwrap().set_len(CAP + 1).unwrap();
    let err = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &over, None).unwrap_err();
    assert!(err.to_string().contains("too large"), "{err}");
    assert_eq!(count(&f), 1);
    let files = std::fs::read_dir(f.paths.evidence_dir().join(f.project.to_string())).unwrap().count();
    assert_eq!(files, 1); // the oversized upload left nothing behind
}

#[test]
fn attach_file_validates_links_and_source() {
    let f = fx();
    let p = src(&f, "a.txt", b"x");
    assert!(evidence::attach_file(&f.c, &f.paths, f.project, Some(999), None, &p, None).is_err());
    assert!(evidence::attach_file(&f.c, &f.paths, f.project, None, Some(999), &p, None).is_err());
    assert!(evidence::attach_file(&f.c, &f.paths, f.project, None, None, &f.root.join("missing"), None).is_err());
    assert_eq!(count(&f), 0);
}

#[test]
fn filename_is_basename_only() {
    let f = fx();
    let p = src(&f, "weird name (1).txt", b"x");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &p, None).unwrap();
    let e = row(&f, id);
    assert_eq!(e.filename.as_deref(), Some("weird name (1).txt"));
    assert!(!e.local_path.unwrap().contains(".."));
}

#[test]
fn local_path_relative() {
    let f = fx();
    let p = src(&f, "a.txt", b"x");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &p, None).unwrap();
    let rel = row(&f, id).local_path.unwrap();
    assert!(!Path::new(&rel).is_absolute());
    // Moving the whole data dir keeps the file reachable.
    let moved = Paths::under(&common::tmp("moved"));
    std::fs::rename(&f.paths.data, &moved.data).unwrap();
    let path = evidence::resolve_file(&f.c, &moved, id).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"x");
}

#[test]
fn attach_text() {
    let f = fx();
    let finding = findings::create(&f.c, f.project, &json!({"title": "t"})).unwrap();
    let id = evidence::attach_text(&f.c, f.project, Some(finding), "output_excerpt", "line1\nline2", Some("Output excerpt")).unwrap();
    let e = row(&f, id);
    assert_eq!(e.kind, "output_excerpt");
    assert_eq!(e.content.as_deref(), Some("line1\nline2"));
    assert_eq!((e.local_path, e.filename, e.mime), (None, None, None));
    assert_eq!(e.finding_id, Some(finding));
    assert!(evidence::attach_text(&f.c, f.project, None, "bogus", "x", None).is_err());
    assert!(evidence::attach_text(&f.c, f.project, Some(999), "text", "x", None).is_err());
}

#[test]
fn list_by_finding() {
    let f = fx();
    let a = findings::create(&f.c, f.project, &json!({"title": "a"})).unwrap();
    let b = findings::create(&f.c, f.project, &json!({"title": "b"})).unwrap();
    let e1 = evidence::attach_text(&f.c, f.project, Some(a), "text", "1", None).unwrap();
    let e2 = evidence::attach_text(&f.c, f.project, Some(a), "text", "2", None).unwrap();
    let e3 = evidence::attach_text(&f.c, f.project, Some(a), "text", "3", None).unwrap();
    let eb = evidence::attach_text(&f.c, f.project, Some(b), "text", "b", None).unwrap();
    f.c.execute("UPDATE evidence SET created_at = '2020-01-01 00:00:00.000' WHERE id IN (?1, ?2)", [e1, e2]).unwrap();
    evidence::delete_evidence(&f.c, e3).unwrap();
    let ids = |fid| evidence::list_evidence(&f.c, fid).unwrap().iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(a), vec![e2, e1]); // newest first, id breaks ties, deleted hidden
    assert_eq!(ids(b), vec![eb]);
    let by_project: Vec<i64> = evidence::list_project_evidence(&f.c, f.project).unwrap().iter().map(|e| e.id).collect();
    assert_eq!(by_project, vec![eb, e2, e1]);
}

#[test]
fn delete_soft_keeps_file() {
    let f = fx();
    let p = src(&f, "a.txt", b"x");
    let id = evidence::attach_file(&f.c, &f.paths, f.project, None, None, &p, None).unwrap();
    let stored = evidence::resolve_file(&f.c, &f.paths, id).unwrap();
    evidence::delete_evidence(&f.c, id).unwrap();
    evidence::delete_evidence(&f.c, id).unwrap(); // idempotent
    evidence::delete_evidence(&f.c, 9999).unwrap();
    assert!(row(&f, id).deleted_at.is_some());
    assert!(stored.exists());
    assert!(evidence::resolve_file(&f.c, &f.paths, id).is_err());
}

#[test]
fn evidence_path_contained() {
    let f = fx();
    let outside = src(&f, "secret.txt", b"nope");
    let ins = |path: &str| {
        f.c.execute("INSERT INTO evidence (project_id, kind, local_path) VALUES (?1, 'file', ?2)", rusqlite::params![f.project, path]).unwrap();
        f.c.last_insert_rowid()
    };
    // Absolute path outside the store, relative traversal, and a symlink out.
    let abs = ins(outside.to_str().unwrap());
    let traversal = ins("../../src/secret.txt");
    let link_dir = f.paths.evidence_dir().join("link");
    std::fs::create_dir_all(&link_dir).unwrap();
    std::os::unix::fs::symlink(&outside, link_dir.join("x")).unwrap();
    let sym = ins("evidence/link/x");
    for id in [abs, traversal, sym] {
        assert!(evidence::resolve_file(&f.c, &f.paths, id).is_err(), "id {id}");
    }
    // Text-only evidence, missing file, and unknown id are not found either.
    let text = evidence::attach_text(&f.c, f.project, None, "text", "t", None).unwrap();
    let missing = ins("evidence/1/gone.txt");
    for id in [text, missing, 9999] {
        assert!(evidence::resolve_file(&f.c, &f.paths, id).is_err(), "id {id}");
    }
    // A real file inside the store resolves.
    let good = f.paths.evidence_dir().join("1/ok.txt");
    std::fs::create_dir_all(good.parent().unwrap()).unwrap();
    std::fs::write(&good, b"ok").unwrap();
    let ok = ins("evidence/1/ok.txt");
    assert_eq!(evidence::resolve_file(&f.c, &f.paths, ok).unwrap(), good.canonicalize().unwrap());
}
