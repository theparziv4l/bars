//! User-regex extraction, `cmd:` extractors, type inference and alert
//! detection (`core/parser.py:OutputParser`, `core/notifications.py`). Owned by Task 14.
//!
//! User patterns run with Python's `re.MULTILINE | re.IGNORECASE` on the `regex`
//! crate (decision D3): syntax the crate rejects (lookaround, backreferences)
//! gets the same error result Python gives an invalid pattern.

use crate::model::{Alert, Severity};
use crate::pycompat::{findall, strip_ansi};
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

/// One extracted key. `data_type`: list | int | float | string | error.
/// Injection skips `error` values (F15).
#[derive(Debug, Clone, PartialEq)]
pub struct Extracted {
    pub key: String,
    pub value: Value,
    pub data_type: String,
}

const EXTRACTION_FAILED: &str = "Extraction Failed:";

/// Runs every pattern of an `output_regex` object against `stdout`, in key order.
///
/// Plain patterns see ANSI-stripped text and yield a list of every match (the
/// key is omitted when nothing matches). `cmd:<shell>` patterns call
/// `run_cmd(command, stdin)` with the raw stdout as stdin: `Ok(stdout)` is the
/// result of an exit-0 run, `Err` carries the stderr of a failed run. A bad
/// regex or failed command only affects its own key. A non-object
/// `output_regex`, or a non-string pattern, yields nothing (Python raised and
/// the caller kept no results).
pub fn extract(stdout: &str, output_regex: &Value, run_cmd: &dyn Fn(&str, &str) -> anyhow::Result<String>) -> Vec<Extracted> {
    let Some(patterns) = output_regex.as_object() else { return Vec::new() };
    let clean = strip_ansi(stdout);
    let mut out = Vec::new();
    for (key, pattern) in patterns {
        let Some(pattern) = pattern.as_str() else { return Vec::new() };
        let (value, data_type) = if let Some(cmd) = pattern.strip_prefix("cmd:") {
            let value = match run_cmd(cmd, stdout) {
                Ok(s) => py_strip(&s).to_string(),
                Err(e) => format!("{EXTRACTION_FAILED} {}", py_strip(&e.to_string())),
            };
            let data_type = if value.starts_with(EXTRACTION_FAILED) { "error" } else { infer_type(&value) };
            (Value::String(value), data_type)
        } else {
            match compile(pattern) {
                Err(_) => (Value::String(format!("Error: Invalid regex pattern: {pattern}")), "error"),
                Ok(re) => {
                    let matches: Vec<Value> = findall(&re, &clean).into_iter().map(first_nonempty).collect();
                    if matches.is_empty() {
                        continue;
                    }
                    (Value::Array(matches), "list")
                }
            }
        };
        out.push(Extracted { key: key.clone(), value, data_type: data_type.to_string() });
    }
    out
}

/// `{key: {value, data_type, match_count}}`, the stored `parsed_output`.
pub fn parsed_output(ex: &[Extracted]) -> Value {
    let mut map = Map::new();
    for e in ex {
        // Python counted `raw_matches`: one per list item, one for a command
        // result (failed or not), none for an invalid-regex error.
        let match_count = match &e.value {
            Value::Array(a) => a.len(),
            Value::String(s) if e.data_type == "error" && !s.starts_with(EXTRACTION_FAILED) => 0,
            _ => 1,
        };
        map.insert(e.key.clone(), json!({"value": e.value, "data_type": e.data_type, "match_count": match_count}));
    }
    Value::Object(map)
}

/// Alerts for a command's stdout, as the live stream produced them: every line
/// plus a `\n` is one chunk. Severities go through `coerce_severity`;
/// `matched_text` is the match (first group when the pattern has groups) and
/// `context_line` the stripped first line containing it (`None` when the match
/// spans a newline), as `detect_alerts` returns them.
///
/// An invalid pattern (or a non-list pattern entry) makes Python raise on
/// every chunk, so nothing is returned. The alert path does not strip ANSI.
pub fn alerts(stdout: &str, alert_patterns: &Value) -> Vec<Alert> {
    let Some(by_severity) = alert_patterns.as_object() else { return Vec::new() };
    let mut compiled = Vec::new();
    for (severity, patterns) in by_severity {
        let Some(patterns) = patterns.as_array() else { return Vec::new() };
        for pattern in patterns {
            let Some(pattern) = pattern.as_str() else { return Vec::new() };
            let Ok(re) = compile(pattern) else { return Vec::new() };
            compiled.push((coerce_severity(severity), pattern, re));
        }
    }
    let mut out = Vec::new();
    for piece in stdout.split_inclusive('\n') {
        let line = piece.strip_suffix('\n').unwrap_or(piece);
        let chunk = format!("{line}\n");
        for (severity, pattern, re) in &compiled {
            for m in findall(re, &chunk) {
                let matched = match m {
                    Value::String(s) => s,
                    Value::Array(a) => a[0].as_str().unwrap_or_default().to_string(),
                    _ => unreachable!("findall yields strings or arrays of strings"),
                };
                // Python looks through `chunk.split('\n')`, i.e. `line` and "".
                let context_line = line.contains(matched.as_str()).then(|| py_strip(line).to_string());
                out.push(Alert { severity: *severity, pattern: pattern.to_string(), matched_text: matched, context_line });
            }
        }
    }
    out
}

/// `coerce_alert_severity` mapped onto the app's `Severity`: Python's three
/// levels become Critical, Medium (its "warning", which findings store as
/// medium) and Info. critical/high -> Critical; medium/warning/warn and
/// anything unknown -> Medium; low/info -> Info.
fn coerce_severity(key: &str) -> Severity {
    match py_strip(key).to_lowercase().as_str() {
        "critical" | "high" => Severity::Critical,
        "low" | "info" => Severity::Info,
        _ => Severity::Medium,
    }
}

fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).multi_line(true).case_insensitive(true).build()
}

/// A `findall` item as one string: a lone group or whole match as is, several
/// groups reduced to the first non-empty one (else the first).
fn first_nonempty(m: Value) -> Value {
    match m {
        Value::Array(groups) => groups.iter().find(|g| g.as_str().is_some_and(|s| !s.is_empty())).unwrap_or(&groups[0]).clone(),
        s => s,
    }
}

/// Python `str.isspace` set: Unicode White_Space plus `\x1c-\x1f`.
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.strip()`.
fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

// Unicode data from Python 3.13 `str.isdecimal` / `str.isdigit`, generated with `unicodedata`.
/// First code point (digit zero) of each run of ten decimal digits.
const DECIMAL_ZEROS: [u32; 68] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0,
    0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620,
    0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0,
    0x112f0, 0x11450, 0x114d0, 0x11650, 0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50,
    0x16a60, 0x16ac0, 0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];
/// Code points `isdigit` accepts that are not decimal (superscripts, circled digits, ...).
const OTHER_DIGITS: [(u32, u32); 20] = [
    (0xb2, 0xb3), (0xb9, 0xb9), (0x1369, 0x1371), (0x19da, 0x19da), (0x2070, 0x2070), (0x2074, 0x2079),
    (0x2080, 0x2089), (0x2460, 0x2468), (0x2474, 0x247c), (0x2488, 0x2490), (0x24ea, 0x24ea), (0x24f5, 0x24fd),
    (0x24ff, 0x24ff), (0x2776, 0x277e), (0x2780, 0x2788), (0x278a, 0x2792), (0x10a40, 0x10a43), (0x10e60, 0x10e68),
    (0x11052, 0x1105a), (0x1f100, 0x1f10a),
];

/// Value of a Unicode decimal digit (Python `unicodedata.decimal`).
fn decimal_value(c: char) -> Option<u32> {
    let cp = c as u32;
    let zero = DECIMAL_ZEROS.iter().rev().find(|&&z| z <= cp)?;
    (cp - zero < 10).then_some(cp - zero)
}

/// Python `str.isdigit` for one character.
fn is_digit(c: char) -> bool {
    let cp = c as u32;
    decimal_value(c).is_some() || OTHER_DIGITS.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

static FLOAT_RE: LazyLock<Regex> = LazyLock::new(|| {
    let digits = r"[0-9]+(?:_[0-9]+)*";
    let number = format!(r"(?:{digits}(?:\.(?:{digits})?)?|\.{digits})(?:[eE][+-]?{digits})?");
    Regex::new(&format!(r"^[+-]?(?:{number}|(?i:inf|infinity|nan))$")).expect("static regex")
});

/// Whether Python `float(s)` accepts `s`: surrounding ASCII/Unicode whitespace, Unicode
/// decimal digits, underscores between digits, `inf`/`infinity`/`nan`.
fn is_py_float(s: &str) -> bool {
    let ascii: String = s
        .chars()
        .map(|c| match c {
            c if c.is_ascii() => c,
            c if is_py_space(c) => ' ',
            c => decimal_value(c).map_or(c, |d| char::from(b'0' + d as u8)),
        })
        .collect();
    // Only ASCII whitespace is trimmed (so `\x1c` is not).
    FLOAT_RE.is_match(ascii.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']))
}

/// `_infer_type` for a string: int (`isdigit`), float (`float()` succeeds), else string.
fn infer_type(value: &str) -> &'static str {
    if !value.is_empty() && value.chars().all(is_digit) {
        "int"
    } else if is_py_float(value) {
        "float"
    } else {
        "string"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden(name: &str) -> Vec<Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/parse_output/{name}.json"));
        serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json")
    }

    #[test]
    fn infer_type_cases() {
        let cases = golden("infer_type");
        assert!(cases.len() >= 60);
        for c in cases {
            let input = c["input"].as_str().unwrap();
            assert_eq!(infer_type(input), c["output"].as_str().unwrap(), "{input:?}");
        }
    }

    #[test]
    fn severity_aliases() {
        let cases = golden("severity");
        assert!(cases.len() >= 20);
        for c in cases {
            let input = c["input"].as_str().unwrap();
            let want = match c["output"].as_str().unwrap() {
                "critical" => Severity::Critical,
                "warning" => Severity::Medium,
                "info" => Severity::Info,
                other => panic!("unexpected {other}"),
            };
            assert_eq!(coerce_severity(input), want, "{input:?}");
        }
    }

    #[test]
    fn d3_unsupported_regex_is_error_result() {
        let run = |_: &str, _: &str| -> anyhow::Result<String> { unreachable!() };
        let ex = extract("ab", &json!({"look": "a(?=b)", "ref": r"(a)\1"}), &run);
        assert_eq!(ex.len(), 2);
        assert!(ex.iter().all(|e| e.data_type == "error"));
        assert_eq!(ex[0].value, json!("Error: Invalid regex pattern: a(?=b)"));
        assert_eq!(parsed_output(&ex)["look"]["match_count"], json!(0));
    }

    #[test]
    fn match_count_of_command_results() {
        let ex = |key: &str, value: &str, data_type: &str| Extracted { key: key.into(), value: json!(value), data_type: data_type.into() };
        let po = parsed_output(&[ex("a", "", "string"), ex("b", "Extraction Failed: x", "error"), ex("c", "Error: bad", "error")]);
        let counts: Vec<&Value> = ["a", "b", "c"].iter().map(|k| &po[*k]["match_count"]).collect();
        assert_eq!(counts, [&json!(1), &json!(1), &json!(0)]);
    }
}
