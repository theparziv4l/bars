mod common;

use rustabars::model::Severity;
use rustabars::parse::output::{alerts, extract, parsed_output};
use serde_json::{Value, json};

/// The fake `cmd:` runner the golden generator used: a per-case table of
/// command -> {exit_code, stdout, stderr}; `{stdin}` in stdout is replaced by
/// the run's stdin; an unknown command is exit 127. Non-zero exit is `Err(stderr)`.
fn fake_runner<'a>(commands: &'a Value) -> impl Fn(&str, &str) -> anyhow::Result<String> + 'a {
    move |cmd, stdin| {
        let Some(spec) = commands.get(cmd) else {
            anyhow::bail!("sh: 1: {cmd}: not found\n");
        };
        if spec["exit_code"] == 0 {
            Ok(spec["stdout"].as_str().unwrap().replace("{stdin}", stdin))
        } else {
            anyhow::bail!("{}", spec["stderr"].as_str().unwrap())
        }
    }
}

fn cases(file: &str) -> Vec<Value> {
    common::fixture(&format!("parse_output/{file}.json")).as_array().expect("array of cases").clone()
}

fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "critical",
        Severity::Medium => "warning",
        Severity::Info => "info",
        other => panic!("alert severity never coerces to {other:?}"),
    }
}

#[test]
fn output_goldens() {
    let mut failures: Vec<String> = Vec::new();
    let (mut n_extract, mut n_alerts) = (0, 0);

    for c in cases("extract") {
        n_extract += 1;
        let i = &c["input"];
        let ex = extract(i["stdout"].as_str().unwrap(), &i["output_regex"], &fake_runner(&i["commands"]));
        let got = json!({
            "extracted": ex.iter().map(|e| json!({"key": e.key, "value": e.value, "data_type": e.data_type})).collect::<Vec<_>>(),
            "parsed_output": parsed_output(&ex),
        });
        // `==` on JSON objects ignores key order; the order is part of the contract.
        let order = |v: &Value| v["parsed_output"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        if got != c["output"] || order(&got) != order(&c["output"]) {
            failures.push(format!("extract {}: got {got}, want {}", i["id"], c["output"]));
        }
    }

    for c in cases("alerts") {
        n_alerts += 1;
        let i = &c["input"];
        let got: Vec<Value> = alerts(i["stdout"].as_str().unwrap(), &i["alert_patterns"])
            .iter()
            .map(|a| {
                let evidence = if a.matched_text.is_empty() { a.context_line.clone().unwrap_or_default() } else { a.matched_text.clone() };
                json!({
                    "severity": severity_name(a.severity), "pattern": a.pattern,
                    "matched_text": a.matched_text, "line": a.context_line, "evidence": evidence,
                })
            })
            .collect();
        let want: Vec<Value> = c["output"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                json!({
                    "severity": a["severity"], "pattern": a["pattern"],
                    "matched_text": a["matched_text"], "line": a["line"], "evidence": a["evidence"],
                })
            })
            .collect();
        if got != want {
            failures.push(format!("alerts {}: got {}, want {}", i["id"], json!(got), json!(want)));
        }
    }

    assert!(failures.is_empty(), "{} golden cases failed:\n{}", failures.len(), failures.join("\n"));
    assert!(n_extract >= 50 && n_alerts >= 25, "ran {n_extract} extract and {n_alerts} alert cases");
}

#[test]
fn invalid_regex_error_result() {
    let no_cmd = |_: &str, _: &str| -> anyhow::Result<String> { panic!("no cmd extractor expected") };
    let regex = json!({
        "bad": "([",
        "lookahead": r"foo(?=bar)",
        "lookbehind": r"(?<=a)b",
        "backref": r"(a)\1",
        "good": r"port (\d+)",
    });
    let ex = extract("foobar port 80 abb", &regex, &no_cmd);
    let get = |k: &str| ex.iter().find(|e| e.key == k).unwrap();
    for (key, pattern) in [("bad", "(["), ("lookahead", "foo(?=bar)"), ("lookbehind", "(?<=a)b"), ("backref", r"(a)\1")] {
        let e = get(key);
        assert_eq!(e.value, json!(format!("Error: Invalid regex pattern: {pattern}")), "{key}");
        assert_eq!(e.data_type, "error", "{key}");
    }
    assert_eq!(get("good").value, json!(["80"]));
    assert_eq!(get("good").data_type, "list");
    let keys: Vec<&str> = ex.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["bad", "lookahead", "lookbehind", "backref", "good"]);
}

#[test]
fn cmd_extractor_failure_is_error_type() {
    use std::cell::RefCell;
    let seen: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
    let run = |cmd: &str, stdin: &str| -> anyhow::Result<String> {
        seen.borrow_mut().push((cmd.to_string(), stdin.to_string()));
        match cmd {
            "false" => anyhow::bail!("  boom \n"),
            "wc -l" => Ok(format!("  {}\n", stdin.lines().count())),
            _ => Ok(String::new()),
        }
    };
    let stdout = "\x1b[31mred\x1b[0m\nline2\n";
    let ex = extract(stdout, &json!({"fail": "cmd:false", "lines": "cmd:wc -l"}), &run);

    assert_eq!(ex[0].key, "fail");
    assert_eq!(ex[0].value, json!("Extraction Failed: boom"));
    assert_eq!(ex[0].data_type, "error");
    assert_eq!(ex[1].value, json!("2"));
    assert_eq!(ex[1].data_type, "int");
    // The command string has the `cmd:` prefix removed; stdin is the raw, unstripped stdout.
    assert_eq!(*seen.borrow(), [("false".to_string(), stdout.to_string()), ("wc -l".to_string(), stdout.to_string())]);

    let po = parsed_output(&ex);
    assert_eq!(po["fail"], json!({"value": "Extraction Failed: boom", "data_type": "error", "match_count": 1}));
}

#[test]
fn non_object_patterns_yield_nothing() {
    let run = |_: &str, _: &str| -> anyhow::Result<String> { Ok(String::new()) };
    assert!(extract("x", &json!(null), &run).is_empty());
    assert!(extract("x", &json!(["a"]), &run).is_empty());
    // Python raises on a non-string pattern, which drops the whole parse.
    assert!(extract("x", &json!({"a": "x", "b": 5}), &run).is_empty());
    assert!(alerts("x\n", &json!(null)).is_empty());
    assert!(alerts("x\n", &json!({"high": "x"})).is_empty());
    assert!(alerts("x\n", &json!({"high": ["x", 5]})).is_empty());
}
