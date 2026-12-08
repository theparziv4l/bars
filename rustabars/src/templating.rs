//! {placeholder} engine and shell quote-context renderer. Port of
//! `core/templating.py` with fix F16 (`${...}` literal, `{{` and `}}` escapes).
//!
//! The engine only scans and substitutes. Looking a placeholder up (project
//! variables, stored outputs, item name to execution id) is the caller's job,
//! passed in as the `resolve` closure; [`navigate`] walks a `Placeholder::path`
//! over a stored output.

use crate::pycompat::{json_dumps, py_str, shlex_quote, split_ws};
use regex::{Captures, Regex};
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Escape every substituted value for the sh quoting context it sits in.
    Shell,
    /// Plain text, for conditions and non-shell uses.
    Raw,
}

/// One step of a key path. `All` is `[*]`: it returns the whole list and ends navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seg {
    Key(String),
    Index(usize),
    All,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placeholder {
    /// The matched text, braces included.
    pub raw: String,
    pub latest: bool,
    /// Execution id (digits) or item name before the first `.`; `None` for a simple variable.
    pub scope: Option<String>,
    /// Simple variable: a single `Key`. Otherwise the parsed key path.
    pub path: Vec<Seg>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rendered {
    pub text: String,
    /// Raw text of every placeholder left in place, deduplicated, first-seen order.
    pub unresolved: Vec<String>,
}

// `\s` is widened with \x1c-\x1f: Python's `\s` on str matches them, the regex crate's does not.
static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\{(?:(?P<latest>latest:)?(?:(?P<exec_id>\d+)|(?P<item_name>[a-zA-Z0-9_\s\x1c-\x1f-]+))\.(?P<key>[a-zA-Z_][a-zA-Z0-9_\.\[\]\*]*)|(?P<simple_var>[a-zA-Z_][a-zA-Z0-9_]*))\}",
    )
    .expect("placeholder pattern")
});

fn placeholder(c: &Captures) -> Placeholder {
    let raw = c[0].to_string();
    if let Some(v) = c.name("simple_var") {
        return Placeholder { raw, latest: false, scope: None, path: vec![Seg::Key(v.as_str().into())] };
    }
    let scope = c.name("exec_id").or_else(|| c.name("item_name")).map(|m| m.as_str().to_string());
    Placeholder { raw, latest: c.name("latest").is_some(), scope, path: parse_path(&c["key"]) }
}

/// Python's `get_nested_value` tokenizer: `[digits|*]` is an index token (then one optional `.`
/// is eaten), otherwise the text up to the next `.` or `[` is a key.
fn parse_path(key: &str) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut rest = key;
    while !rest.is_empty() {
        if let Some((seg, after)) = index_token(rest) {
            segs.push(seg);
            rest = after.strip_prefix('.').unwrap_or(after);
            continue;
        }
        let cut = match (rest.find('.'), rest.find('[')) {
            (None, None) => {
                segs.push(Seg::Key(rest.into()));
                break;
            }
            // Python loops forever on a `[` that is not a valid index; keep the garbage as a
            // key nothing will match, so the placeholder is simply unresolved.
            (_, Some(0)) => {
                segs.push(Seg::Key(rest.into()));
                break;
            }
            (Some(d), Some(b)) if d < b => (d, d + 1),
            (Some(d), None) => (d, d + 1),
            (_, Some(b)) => (b, b),
        };
        segs.push(Seg::Key(rest[..cut.0].into()));
        rest = &rest[cut.1..];
    }
    segs
}

fn index_token(s: &str) -> Option<(Seg, &str)> {
    let inner = s.strip_prefix('[')?;
    let end = inner.find(']')?;
    let (tok, after) = (&inner[..end], &inner[end + 1..]);
    if tok == "*" {
        return Some((Seg::All, after));
    }
    if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Huge numbers are valid in Python and just out of range.
    Some((Seg::Index(tok.parse().unwrap_or(usize::MAX)), after))
}

/// Python `get_nested_value` over JSON: keys only on objects, indexes on arrays,
/// `[*]` returns the array and ignores the rest. JSON null and misses are `None`.
pub fn navigate(data: &Value, path: &[Seg]) -> Option<Value> {
    let mut cur = data;
    for seg in path {
        cur = match (seg, cur) {
            (Seg::Key(k), Value::Object(o)) => o.get(k)?,
            (Seg::Index(i), Value::Array(a)) => a.get(*i)?,
            (Seg::All, Value::Array(_)) => return Some(cur.clone()),
            _ => return None,
        };
    }
    (!cur.is_null()).then(|| cur.clone())
}

// ------------------------------------------------------------------ scanning

enum Tok {
    Lit(String),
    Ph { ph: Placeholder, start: usize },
}

/// Split a template into literal text (F16 escapes already applied) and placeholders.
fn scan(t: &str) -> Vec<Tok> {
    let b = t.as_bytes();
    let mut toks = Vec::new();
    let mut lit = String::new();
    let mut next: Option<Captures> = None;
    // The placeholder that starts exactly at `at`, if any. The cached search result stays
    // valid until the scan position passes its start.
    let mut match_at = |at: usize| -> Option<(Placeholder, usize)> {
        if next.as_ref().is_none_or(|c| c.get(0).unwrap().start() < at) {
            next = PATTERN.captures_at(t, at);
        }
        let c = next.as_ref()?;
        let m = c.get(0).unwrap();
        (m.start() == at).then(|| (placeholder(c), m.end()))
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'$' if b.get(i + 1) == Some(&b'{') => match match_at(i + 1) {
                // `${a}` is shell syntax: keep the whole thing literal
                Some((_, end)) => {
                    lit.push_str(&t[i..end]);
                    i = end;
                }
                None => {
                    lit.push('$');
                    i += 1;
                }
            },
            b'{' if b.get(i + 1) == Some(&b'{') => {
                lit.push('{');
                i += 2;
            }
            b'}' if b.get(i + 1) == Some(&b'}') => {
                lit.push('}');
                i += 2;
            }
            b'{' => match match_at(i) {
                Some((ph, end)) => {
                    if !lit.is_empty() {
                        toks.push(Tok::Lit(std::mem::take(&mut lit)));
                    }
                    toks.push(Tok::Ph { ph, start: i });
                    i = end;
                }
                None => {
                    lit.push('{');
                    i += 1;
                }
            },
            _ => {
                let end = t[i..].find(['$', '{', '}']).map_or(b.len(), |n| if n == 0 { i + 1 } else { i + n });
                lit.push_str(&t[i..end]);
                i = end;
            }
        }
    }
    if !lit.is_empty() {
        toks.push(Tok::Lit(lit));
    }
    toks
}

/// Every placeholder in the template, in order (what `render` would try to substitute).
pub fn placeholders(t: &str) -> Vec<Placeholder> {
    scan(t)
        .into_iter()
        .filter_map(|tok| match tok {
            Tok::Ph { ph, .. } => Some(ph),
            Tok::Lit(_) => None,
        })
        .collect()
}

// ------------------------------------------------------------------ shell quote state

/// Python `_quote_state`, kept incremental: placeholders arrive in increasing position, and the
/// scan trajectory is the same as restarting from 0 each time.
struct QuoteState {
    state: u8, // 0 bare, b'\'' or b'"'
    i: usize,
}

impl QuoteState {
    fn at(&mut self, t: &[u8], pos: usize) -> u8 {
        while self.i < pos {
            let c = t[self.i];
            if self.state == b'\'' {
                if c == b'\'' {
                    self.state = 0;
                }
            } else if c == b'\\' {
                self.i += 1; // escaped char, bare or inside "..."
            } else if c == b'"' {
                self.state = if self.state == b'"' { 0 } else { b'"' };
            } else if c == b'\'' && self.state == 0 {
                self.state = b'\'';
            }
            self.i += 1;
        }
        self.state
    }
}

// ------------------------------------------------------------------ formatting

/// How a resolved value becomes text (raw mode): list space-joined with Python `str()` of the
/// elements, dict as `json.dumps`, bool lower-case, everything else Python `str()`.
pub fn value_text(v: &Value) -> String {
    match v {
        Value::Array(a) => a.iter().map(py_str).collect::<Vec<_>>().join(" "),
        Value::Object(_) => json_dumps(v),
        Value::Bool(b) => b.to_string(),
        other => py_str(other),
    }
}

fn shell_text(v: &Value, state: u8) -> String {
    match state {
        b'\'' => value_text(v).replace('\'', "'\\''"),
        b'"' => {
            let mut out = String::new();
            for c in value_text(v).chars() {
                if matches!(c, '\\' | '"' | '$' | '`') {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        }
        _ => match v {
            Value::Array(a) => a.iter().map(|e| shlex_quote(&value_text(e))).collect::<Vec<_>>().join(" "),
            Value::Object(_) => shlex_quote(&json_dumps(v)),
            _ => {
                // Bare: keep sh word splitting on whitespace (space-separated host lists),
                // neutralise every other metacharacter.
                let text = value_text(v);
                let words: Vec<String> = split_ws(&text).into_iter().map(shlex_quote).collect();
                if words.is_empty() { shlex_quote(&text) } else { words.join(" ") }
            }
        },
    }
}

// ------------------------------------------------------------------ render

/// Substitute every placeholder. `resolve` returns the value to insert, or `None`/JSON null
/// when it is unbound; those placeholders stay in the text and are listed in `unresolved`.
/// For `{scope.key}` placeholders a stored-output wrapper (an object with both `value` and
/// `data_type`) is replaced by its `value`. Replacement text is not scanned again.
pub fn render(t: &str, mode: Mode, resolve: &dyn Fn(&Placeholder) -> Option<Value>) -> Rendered {
    let mut text = String::with_capacity(t.len());
    let mut unresolved: Vec<String> = Vec::new();
    let mut quote = QuoteState { state: 0, i: 0 };
    for tok in scan(t) {
        match tok {
            Tok::Lit(s) => text.push_str(&s),
            Tok::Ph { ph, start } => {
                let value = resolve(&ph).filter(|v| !v.is_null()).map(|v| match v {
                    Value::Object(mut o) if ph.scope.is_some() && o.contains_key("value") && o.contains_key("data_type") => o.remove("value").unwrap_or(Value::Null),
                    v => v,
                });
                match value {
                    Some(v) => match mode {
                        Mode::Raw => text.push_str(&value_text(&v)),
                        Mode::Shell => text.push_str(&shell_text(&v, quote.at(t.as_bytes(), start))),
                    },
                    None => {
                        text.push_str(&ph.raw);
                        if !unresolved.contains(&ph.raw) {
                            unresolved.push(ph.raw);
                        }
                    }
                }
            }
        }
    }
    Rendered { text, unresolved }
}
