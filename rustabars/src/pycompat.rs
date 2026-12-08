//! Python-exact formatting and splitting helpers. Owned by Task 2.
//!
//! The templating engine and the parsers must produce the same bytes as the
//! Python app, so these re-implement the Python behaviors that differ from the
//! obvious Rust ones: `str()`/`json.dumps` of JSON values, `str.splitlines`,
//! `str.split()`, `shlex`, `re.findall` and `strip_ansi`.
//!
//! Known limits: `serde_json` (without `arbitrary_precision`) turns integers
//! beyond `u64` into floats, and `Value` cannot hold NaN or infinity, so those
//! Python-only cases are not reproduced. `repr` of a string treats unassigned
//! code points as printable (Python escapes them).

use anyhow::{Result, bail};
use regex::Regex;
use serde_json::{Number, Value};
use std::sync::LazyLock;

// ------------------------------------------------------------------ str / json

/// Python `repr(float)`: shortest round-trip digits, exponent form when the
/// decimal exponent is below -4 or above 16 (`1e+16`, `1e-05`, `0.0001`).
fn float_repr(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    if !f.is_finite() {
        // Unreachable for a serde_json Number; kept for completeness.
        return if f.is_nan() { "nan" } else if f < 0.0 { "-inf" } else { "inf" }.into();
    }
    let sci = format!("{:e}", f.abs());
    let (mant, exp) = sci.split_once('e').expect("LowerExp always has an exponent");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let exp: i32 = exp.parse().expect("integer exponent");
    let decpt = exp + 1; // value = 0.DIGITS * 10^decpt
    let sign = if f < 0.0 { "-" } else { "" };
    let n = digits.len() as i32;
    let body = if -4 < decpt && decpt <= 16 {
        if decpt <= 0 {
            format!("0.{}{digits}", "0".repeat((-decpt) as usize))
        } else if decpt >= n {
            format!("{digits}{}.0", "0".repeat((decpt - n) as usize))
        } else {
            format!("{}.{}", &digits[..decpt as usize], &digits[decpt as usize..])
        }
    } else {
        let e = decpt - 1;
        let m = if n == 1 { digits } else { format!("{}.{}", &digits[..1], &digits[1..]) };
        format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
    };
    format!("{sign}{body}")
}

fn number_repr(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float_repr(n.as_f64().expect("finite f64"))
    }
}

/// Non-ASCII ranges Python's `str.isprintable` rejects (categories Cc, Cf,
/// Cs, Co, Zl, Zp, Zs), generated from `unicodedata` of Python 3.13.
const NON_PRINTABLE: [(u32, u32); 27] = [
    (0x80, 0xa0), (0xad, 0xad), (0x600, 0x605), (0x61c, 0x61c), (0x6dd, 0x6dd), (0x70f, 0x70f),
    (0x890, 0x891), (0x8e2, 0x8e2), (0x1680, 0x1680), (0x180e, 0x180e), (0x2000, 0x200f),
    (0x2028, 0x202f), (0x205f, 0x2064), (0x2066, 0x206f), (0x3000, 0x3000), (0xd800, 0xf8ff),
    (0xfeff, 0xfeff), (0xfff9, 0xfffb), (0x110bd, 0x110bd), (0x110cd, 0x110cd),
    (0x13430, 0x1343f), (0x1bca0, 0x1bca3), (0x1d173, 0x1d17a), (0xe0001, 0xe0001),
    (0xe0020, 0xe007f), (0xf0000, 0xffffd), (0x100000, 0x10fffd),
];

fn is_printable(c: char) -> bool {
    let cp = c as u32;
    if cp < 0x80 {
        return (0x20..0x7f).contains(&cp);
    }
    !NON_PRINTABLE.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

/// Python `repr(str)`.
fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if is_printable(c) => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xff {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else if cp <= 0xffff {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => number_repr(n),
        Value::String(s) => str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            let items: Vec<String> = o.iter().map(|(k, v)| format!("{}: {}", str_repr(k), py_repr(v))).collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// `str()` of the Python object `json.loads` produces from `v`: strings raw,
/// `True`/`False`/`None`, float repr, lists and dicts as Python `repr`.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn json_into(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number_repr(n)),
        Value::String(s) => json_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                json_into(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                json_str(k, out);
                out.push_str(": ");
                json_into(x, out);
            }
            out.push('}');
        }
    }
}

/// Python `json.dumps(v)` with defaults: ASCII-only output, `", "` and `": "`
/// separators, keys in insertion order.
pub fn json_dumps(v: &Value) -> String {
    let mut out = String::new();
    json_into(v, &mut out);
    out
}

// ------------------------------------------------------------------ splitting

/// Python `str.splitlines()`: breaks at `\n \r \r\n \v \f \x1c-\x1e \x85 U+2028 U+2029`.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            continue;
        }
        lines.push(&s[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            chars.next();
            start += 1;
        }
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// Python `str.isspace` set, which `str.split()` uses: Unicode White_Space
/// plus `\x1c-\x1f`.
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.split()` with no arguments.
pub fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_py_space).filter(|t| !t.is_empty()).collect()
}

// ------------------------------------------------------------------ shlex

/// Python `shlex.quote`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        return s.into();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

const SHLEX_WORDCHARS: &str = "abcdfeghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_\
    ßàáâãäåæçèéêëìíîïðñòóôõöøùúûüýþÿÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖØÙÚÛÜÝÞ~-./*?=";
const SHLEX_PUNCT: &str = "();<>|&";

#[derive(Clone, Copy, PartialEq)]
enum St {
    Space,
    Word,
    Punct,
    Quote(char),
    Escape,
    Eof,
}

/// Port of `shlex.shlex(s, posix=True, punctuation_chars=True)` with
/// `whitespace_split = True`, the configuration `_command_executables` uses.
/// Unlike `shlex.split` it keeps `#` comments (commenters stay `#`).
struct Lexer {
    chars: Vec<char>,
    pos: usize,
    pushback: Vec<char>,
    state: St,
}

impl Lexer {
    fn next_char(&mut self) -> Option<char> {
        if let Some(c) = self.pushback.pop() {
            return Some(c);
        }
        let c = self.chars.get(self.pos).copied();
        self.pos += c.is_some() as usize;
        c
    }

    /// `instream.readline()`: drop the rest of the current line.
    fn skip_line(&mut self) {
        while let Some(&c) = self.chars.get(self.pos) {
            self.pos += 1;
            if c == '\n' {
                break;
            }
        }
    }

    /// One `read_token` call: `Ok(None)` at end of input.
    fn read_token(&mut self) -> Result<Option<String>> {
        let mut token = String::new();
        let mut quoted = false;
        let mut escaped_state = St::Space;
        let is_ws = |c: char| " \t\r\n".contains(c);
        loop {
            let ch = self.next_char();
            match self.state {
                St::Eof => {
                    token.clear();
                    break;
                }
                St::Space => match ch {
                    None => {
                        self.state = St::Eof;
                        break;
                    }
                    Some(c) if is_ws(c) => {
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some('#') => self.skip_line(),
                    Some('\\') => {
                        escaped_state = St::Word;
                        self.state = St::Escape;
                    }
                    Some(c) if SHLEX_WORDCHARS.contains(c) => {
                        token.push(c);
                        self.state = St::Word;
                    }
                    Some(c) if SHLEX_PUNCT.contains(c) => {
                        token.push(c);
                        self.state = St::Punct;
                    }
                    Some(c @ ('\'' | '"')) => self.state = St::Quote(c),
                    Some(c) => {
                        token.push(c);
                        self.state = St::Word;
                    }
                },
                St::Quote(q) => {
                    quoted = true;
                    match ch {
                        None => bail!("No closing quotation"),
                        Some(c) if c == q => self.state = St::Word,
                        Some('\\') if q == '"' => {
                            escaped_state = St::Quote(q);
                            self.state = St::Escape;
                        }
                        Some(c) => token.push(c),
                    }
                }
                St::Escape => match ch {
                    None => bail!("No escaped character"),
                    Some(c) => {
                        // Inside quotes only the quote or a backslash can be escaped;
                        // for anything else the backslash stays.
                        if let St::Quote(q) = escaped_state
                            && c != '\\'
                            && c != q
                        {
                            token.push('\\');
                        }
                        token.push(c);
                        self.state = escaped_state;
                    }
                },
                St::Word | St::Punct => match ch {
                    None => {
                        self.state = St::Eof;
                        break;
                    }
                    Some(c) if is_ws(c) => {
                        self.state = St::Space;
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some('#') => {
                        self.skip_line();
                        self.state = St::Space;
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some(c) if self.state == St::Punct => {
                        if SHLEX_PUNCT.contains(c) {
                            token.push(c);
                        } else {
                            self.pushback.push(c);
                            self.state = St::Space;
                            break;
                        }
                    }
                    Some(c @ ('\'' | '"')) => self.state = St::Quote(c),
                    Some('\\') => {
                        escaped_state = St::Word;
                        self.state = St::Escape;
                    }
                    // wordchars, or (whitespace_split) anything that is not punctuation
                    Some(c) if !SHLEX_PUNCT.contains(c) => token.push(c),
                    Some(c) => {
                        self.pushback.push(c);
                        self.state = St::Space;
                        if !token.is_empty() || quoted {
                            break;
                        }
                    }
                },
            }
        }
        Ok(if token.is_empty() && !quoted { None } else { Some(token) })
    }
}

/// Split like `list(shlex.shlex(s, posix=True, punctuation_chars=True))` with
/// `whitespace_split=True`: POSIX quoting and escapes, runs of `();<>|&` as
/// their own tokens, `#` starts a comment. An unbalanced quote or a trailing
/// backslash is an error (Python raises `ValueError`).
pub fn shlex_split(s: &str) -> Result<Vec<String>> {
    let mut lex = Lexer { chars: s.chars().collect(), pos: 0, pushback: Vec::new(), state: St::Space };
    let mut out = Vec::new();
    while let Some(t) = lex.read_token()? {
        out.push(t);
    }
    Ok(out)
}

// ------------------------------------------------------------------ regex

/// Python `re.findall`: whole match for 0 groups, the group for 1 group (empty
/// string when it did not participate), an array of groups for more.
///
/// Python 3.7+ also reports an empty match right after a non-empty one, which
/// `Regex::find_iter` skips, so iteration is done by hand. After an empty
/// match Python retries the same position for a non-empty alternative; here
/// the search just moves one character on (differs only for patterns like
/// `a*?` or `|a` where a lower-priority alternative is non-empty).
pub fn findall(re: &Regex, s: &str) -> Vec<Value> {
    let groups = re.captures_len() - 1;
    let mut out = Vec::new();
    let mut pos = 0;
    while pos <= s.len() {
        let Some(caps) = re.captures_at(s, pos) else { break };
        let whole = caps.get(0).expect("group 0 always participates");
        let text = |i: usize| Value::String(caps.get(i).map_or("", |m| m.as_str()).to_string());
        out.push(match groups {
            0 => text(0),
            1 => text(1),
            n => Value::Array((1..=n).map(text).collect()),
        });
        pos = whole.end();
        if whole.is_empty() {
            match s[pos..].chars().next() {
                Some(c) => pos += c.len_utf8(),
                None => break,
            }
        }
    }
    out
}

static ANSI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07]*\x07").expect("static regex"));

/// Remove ANSI CSI sequences and OSC sequences ending in BEL
/// (`core/service_parser.py:strip_ansi`).
pub fn strip_ansi(s: &str) -> String {
    ANSI_RE.replace_all(s, "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn py_str_repr() {
        assert_eq!(py_str(&json!("raw")), "raw");
        assert_eq!(py_str(&json!(true)), "True");
        assert_eq!(py_str(&json!(null)), "None");
        assert_eq!(py_str(&json!(1.0)), "1.0");
        assert_eq!(py_str(&json!(1e16)), "1e+16");
        assert_eq!(py_str(&json!(1e15)), "1000000000000000.0");
        assert_eq!(py_str(&json!(1e-5)), "1e-05");
        assert_eq!(py_str(&json!(0.0001)), "0.0001");
        assert_eq!(py_str(&json!(1e20)), "1e+20");
        assert_eq!(py_str(&json!(1.5e300)), "1.5e+300");
        assert_eq!(py_str(&json!(-0.0)), "-0.0");
        // A literal is parsed exactly; serde_json's default JSON float parser is not
        // (it reads "123456789.12345679" as 123456789.1234568), see the task report.
        assert_eq!(py_str(&json!(123456789.12345679_f64)), "123456789.12345679");
        assert_eq!(py_str(&json!([1, "a", null, [2.5]])), "[1, 'a', None, [2.5]]");
        assert_eq!(py_str(&json!({"k": "it's"})), "{'k': \"it's\"}");
        assert_eq!(py_str(&json!(["\u{e9}\n\u{85}"])), "['\u{e9}\\n\\x85']");
    }

    #[test]
    fn json_dumps_flavor() {
        assert_eq!(json_dumps(&json!({"a": [1, 2.0], "b": null})), r#"{"a": [1, 2.0], "b": null}"#);
        assert_eq!(json_dumps(&json!("caf\u{e9}\u{1f600}\u{7f}")), r#""caf\u00e9\ud83d\ude00\u007f""#);
        assert_eq!(json_dumps(&json!({})), "{}");
        assert_eq!(json_dumps(&json!([])), "[]");
        let ordered: Value = serde_json::from_str(r#"{"z": 1, "a": 2}"#).unwrap();
        assert_eq!(json_dumps(&ordered), r#"{"z": 1, "a": 2}"#);
    }

    #[test]
    fn py_split_and_splitlines() {
        assert_eq!(splitlines("a\r\nb\rc\n"), ["a", "b", "c"]);
        assert_eq!(splitlines("a\u{85}b\u{2028}c\u{1c}"), ["a", "b", "c"]);
        assert_eq!(splitlines("\n"), [""]);
        assert!(splitlines("").is_empty());
        assert_eq!(split_ws(" a\u{1c}b\u{a0}c\u{3000}"), ["a", "b", "c"]);
        assert_eq!(split_ws("a\u{200b}b"), ["a\u{200b}b"]);
        assert!(split_ws(" \t").is_empty());
    }

    #[test]
    fn shlex_quote_exact() {
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("a'b"), r#"'a'"'"'b'"#);
        assert_eq!(shlex_quote("@%+=:,./-"), "@%+=:,./-");
        assert_eq!(shlex_quote("caf\u{e9}"), "'caf\u{e9}'");
        assert_eq!(shlex_quote("a b"), "'a b'");
    }

    #[test]
    fn shlex_posix_punctuation_split() {
        let split = |s| shlex_split(s).unwrap();
        assert_eq!(split("a && b|c;d"), ["a", "&&", "b", "|", "c", ";", "d"]);
        assert_eq!(split("echo 'a b' \"c d\" e\\ f"), ["echo", "a b", "c d", "e f"]);
        assert_eq!(split("cmd # comment"), ["cmd"]);
        assert_eq!(split("a 2>&1"), ["a", "2", ">&", "1"]);
        assert_eq!(split("''"), [""]);
        assert!(shlex_split("echo 'x").is_err());
        assert!(shlex_split("echo x\\").is_err());
    }

    #[test]
    fn findall_empty_match_after_nonempty() {
        let re = Regex::new(r"\d*").unwrap();
        assert_eq!(findall(&re, "a1"), [json!(""), json!("1"), json!("")]);
    }

    #[test]
    fn strip_ansi_cases() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m \u{1b}]0;t\u{7}x\u{1b}[?25l"), "red x");
    }
}
