mod common;

use regex::Regex;
use rustabars::pycompat::*;
use serde_json::{Value, json};

fn cases(file: &str) -> Vec<Value> {
    common::fixture(&format!("pycompat/{file}.json")).as_array().expect("array of cases").clone()
}

/// Run every golden case of every function. Failures are collected so one run
/// shows all mismatches.
#[test]
fn pycompat_goldens() {
    let mut failures: Vec<String> = Vec::new();
    let mut total = 0;
    let mut check = |name: &str, case: &Value, got: Value| {
        total += 1;
        if got != case["output"] {
            failures.push(format!("{name}: input {} -> got {got}, want {}", case["input"], case["output"]));
        }
    };

    for c in cases("py_str") {
        check("py_str", &c, json!(py_str(&c["input"])));
    }
    for c in cases("json_dumps") {
        check("json_dumps", &c, json!(json_dumps(&c["input"])));
    }
    for c in cases("splitlines") {
        check("splitlines", &c, json!(splitlines(c["input"].as_str().unwrap())));
    }
    for c in cases("split_ws") {
        check("split_ws", &c, json!(split_ws(c["input"].as_str().unwrap())));
    }
    for c in cases("shlex_quote") {
        check("shlex_quote", &c, json!(shlex_quote(c["input"].as_str().unwrap())));
    }
    for c in cases("shlex_split") {
        // An unbalanced quote or trailing backslash is `{"error": ...}` on the Python side.
        let got = match shlex_split(c["input"].as_str().unwrap()) {
            Ok(v) => json!(v),
            Err(e) => json!({ "error": e.to_string() }),
        };
        check("shlex_split", &c, got);
    }
    for c in cases("findall") {
        let i = &c["input"];
        let flags = i["flags"].as_str().unwrap();
        let prefix = if flags.is_empty() { String::new() } else { format!("(?{flags})") };
        let re = Regex::new(&format!("{prefix}{}", i["pattern"].as_str().unwrap())).unwrap();
        check("findall", &c, json!(findall(&re, i["text"].as_str().unwrap())));
    }
    for c in cases("strip_ansi") {
        check("strip_ansi", &c, json!(strip_ansi(c["input"].as_str().unwrap())));
    }

    assert!(failures.is_empty(), "{} of {total} golden cases failed:\n{}", failures.len(), failures.join("\n"));
    assert!(total >= 8 * 40, "expected at least 40 cases per function, ran {total}");
}

#[test]
fn every_function_has_forty_goldens() {
    for f in ["py_str", "json_dumps", "splitlines", "split_ws", "shlex_quote", "shlex_split", "findall", "strip_ansi"] {
        assert!(cases(f).len() >= 40, "{f} has too few golden cases");
    }
}

/// Deterministic pseudo-random strings (no extra dependency).
fn random_strings(n: usize) -> Vec<String> {
    let alphabet: Vec<char> = "ab Z09_-./:=@%+,'\"\\$`;|&()<>#~*?!\t\n\r\u{85}\u{2028}\u{e9}\u{4e2d}\u{1f600}".chars().collect();
    let mut x: u64 = 0x9e3779b97f4a7c15;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    (0..n)
        .map(|_| {
            let len = (next() % 12) as usize;
            (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect()
        })
        .collect()
}

#[test]
fn property_shlex_quote_roundtrips_through_shlex_split() {
    for s in random_strings(500) {
        assert_eq!(shlex_split(&shlex_quote(&s)).unwrap(), vec![s.clone()], "input {s:?}");
    }
}

#[test]
fn property_splitlines_pieces_have_no_break_and_rejoin() {
    for s in random_strings(500) {
        let lines = splitlines(&s);
        for l in &lines {
            assert!(!l.contains(['\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}']), "{s:?}");
        }
        // Pieces are slices of the input, in order.
        let mut from = 0;
        for l in &lines {
            let at = s[from..].find(l).expect("piece is a slice of the input") + from;
            from = at + l.len();
        }
    }
}

#[test]
fn property_split_ws_tokens_have_no_whitespace() {
    for s in random_strings(500) {
        for t in split_ws(&s) {
            assert!(!t.is_empty());
            assert!(!t.contains([' ', '\t', '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1f}', '\u{85}', '\u{a0}', '\u{2028}']), "{s:?}");
        }
    }
}

#[test]
fn property_json_dumps_is_ascii_and_roundtrips() {
    for s in random_strings(300) {
        let out = json_dumps(&json!(s));
        assert!(out.is_ascii());
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), json!(s));
    }
}

#[test]
fn findall_emulates_python_group_semantics() {
    let re = Regex::new(r"(a)?b").unwrap();
    assert_eq!(findall(&re, "b ab"), vec![json!(""), json!("a")]);
    let re = Regex::new(r"(a)(b)?").unwrap();
    assert_eq!(findall(&re, "a ab"), vec![json!(["a", ""]), json!(["a", "b"])]);
    let re = Regex::new(r"\d+").unwrap();
    assert_eq!(findall(&re, "x1y22"), vec![json!("1"), json!("22")]);
}
