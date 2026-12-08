//! Flow condition evaluator. Owned by Task 17.
//!
//! Port of `safe_eval_condition` (core/flow_manager.py). The input is an already
//! rendered condition string; it is parsed like a Python eval-mode expression and
//! only a small subset is interpreted: and/or/not, comparisons (`== != < <= > >=
//! in`, `not in`, chained), constants, and list/tuple literals. Numeric-looking
//! strings are coerced on both sides of every comparison. Anything else (names,
//! calls, arithmetic, unary minus, `is`, syntax errors, type errors) is an error,
//! and `eval` fails open: an error means the step runs (`true`).
//!
//! Known limits (all hit only by absurd input): integer literals beyond i128 and
//! `\N{...}` string escapes are errors; non-ASCII digits are not coerced; lambda,
//! comprehensions, starred items and `:=` are rejected at parse time, so they
//! differ from Python only inside the unevaluated tail of a short-circuited
//! chained comparison (Python gives false there, we give the fail-open true).

use std::cmp::Ordering;

type R<T> = Result<T, String>;

/// Evaluate a rendered condition. Any error means "run the step" (true).
pub fn eval(expr: &str) -> bool {
    try_eval(expr).unwrap_or(true)
}

/// Like [`eval`] but exposes the error, for logging.
pub fn try_eval(expr: &str) -> R<bool> {
    let toks = lex(py_strip(expr))?;
    let mut p = Parser { toks, pos: 0, depth: 0 };
    let node = p.expr()?;
    if p.peek() != &Tok::End {
        return Err("unexpected trailing tokens".into());
    }
    Ok(truthy(&ev(&node)?))
}

// ---------------------------------------------------------------- values

#[derive(Clone, Debug)]
enum Val {
    None,
    Bool(bool),
    Int(i128),
    Float(f64),
    /// Imaginary literal `Nj` (real part 0).
    Imag(f64),
    Str(String),
    Bytes(Vec<u8>),
    Ellipsis,
    List(Vec<Val>),
}

#[derive(Clone, Copy)]
enum Num {
    I(i128),
    F(f64),
}

fn num(v: &Val) -> Option<Num> {
    match v {
        Val::Bool(b) => Some(Num::I(i128::from(*b))),
        Val::Int(i) => Some(Num::I(*i)),
        Val::Float(f) => Some(Num::F(*f)),
        _ => None,
    }
}

fn num_cmp(a: Num, b: Num) -> Option<Ordering> {
    match (a, b) {
        (Num::I(x), Num::I(y)) => Some(x.cmp(&y)),
        (Num::I(x), Num::F(y)) => (x as f64).partial_cmp(&y),
        (Num::F(x), Num::I(y)) => x.partial_cmp(&(y as f64)),
        (Num::F(x), Num::F(y)) => x.partial_cmp(&y),
    }
}

fn truthy(v: &Val) -> bool {
    match v {
        Val::None => false,
        Val::Bool(b) => *b,
        Val::Int(i) => *i != 0,
        Val::Float(f) | Val::Imag(f) => *f != 0.0,
        Val::Str(s) => !s.is_empty(),
        Val::Bytes(b) => !b.is_empty(),
        Val::Ellipsis => true,
        Val::List(l) => !l.is_empty(),
    }
}

/// Python `str.strip()` whitespace (Unicode whitespace plus the 0x1c-0x1f separators).
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// `_coerce_num`: numeric-looking strings become numbers, everything else is kept.
fn coerce(v: Val) -> Val {
    let Val::Str(s) = &v else { return v };
    let t = py_strip(s);
    if let Some(i) = py_int(t) {
        Val::Int(i)
    } else if let Some(f) = py_float(t) {
        Val::Float(f)
    } else {
        v
    }
}

/// Underscores are only legal between two ASCII digits.
fn underscores_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.iter().enumerate().all(|(i, &c)| {
        c != b'_'
            || (i > 0 && b[i - 1].is_ascii_digit() && b.get(i + 1).is_some_and(u8::is_ascii_digit))
    })
}

/// Python `int(str)` for ASCII input (None on failure or i128 overflow).
fn py_int(t: &str) -> Option<i128> {
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if !digits.as_bytes().first()?.is_ascii_digit()
        || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'_')
        || !underscores_ok(digits)
    {
        return None;
    }
    let n: i128 = digits.replace('_', "").parse().ok()?;
    Some(if t.starts_with('-') { -n } else { n })
}

/// Python `float(str)` for ASCII input.
fn py_float(t: &str) -> Option<f64> {
    if !t.is_ascii() || !underscores_ok(t) {
        return None;
    }
    t.replace('_', "").parse().ok()
}

// ---------------------------------------------------------------- tokens

#[derive(Clone, Debug, PartialEq)]
enum Lit {
    Str(String),
    Bytes(Vec<u8>),
    /// f-string: parsed but never evaluated (JoinedStr is unsupported).
    F,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Name(String),
    Num(NumLit),
    Str(Lit),
    Op(&'static str),
    End,
}

/// Number literal; `PartialEq` on floats is only used to compare tokens structurally.
#[derive(Clone, Debug, PartialEq)]
enum NumLit {
    Int(i128),
    Float(f64),
    Imag(f64),
}

const OPS: &[&str] = &[
    "...", "**", "//", "<<", ">>", "==", "!=", "<=", ">=", ":=", "->", "(", ")", "[", "]", "{", "}",
    ",", ":", ".", ";", "+", "-", "*", "/", "%", "@", "&", "|", "^", "~", "<", ">",
];

fn is_id_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_id_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn lex(src: &str) -> R<Vec<Tok>> {
    let cs: Vec<char> = src.chars().collect();
    let mut toks = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            ' ' | '\t' | '\x0c' => i += 1,
            '#' => {
                while i < cs.len() && cs[i] != '\n' && cs[i] != '\r' {
                    i += 1;
                }
            }
            '\n' | '\r' => {
                if depth > 0 {
                    i += 1;
                } else {
                    // Outside brackets a newline ends the expression: only blanks
                    // and comments may follow.
                    let rest: String = cs[i..].iter().collect();
                    let code = rest
                        .lines()
                        .any(|l| !l.trim_matches(is_py_space).is_empty() && !l.trim_start().starts_with('#'));
                    if code {
                        return Err("unexpected newline".into());
                    }
                    break;
                }
            }
            '\\' => match (cs.get(i + 1), cs.get(i + 2)) {
                (Some('\n'), _) => i += 2,
                (Some('\r'), Some('\n')) => i += 3,
                (Some('\r'), _) => i += 2,
                _ => return Err("unexpected backslash".into()),
            },
            '0'..='9' => {
                let (n, next) = lex_number(&cs, i)?;
                toks.push(Tok::Num(n));
                i = next;
            }
            '.' if cs.get(i + 1).is_some_and(char::is_ascii_digit) => {
                let (n, next) = lex_number(&cs, i)?;
                toks.push(Tok::Num(n));
                i = next;
            }
            '"' | '\'' => {
                let (lit, next) = lex_string(&cs, i, "")?;
                toks.push(Tok::Str(lit));
                i = next;
            }
            _ if is_id_start(c) => {
                let start = i;
                while i < cs.len() && is_id_char(cs[i]) {
                    i += 1;
                }
                let word: String = cs[start..i].iter().collect();
                let lower = word.to_ascii_lowercase();
                let is_prefix = matches!(lower.as_str(), "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf");
                if is_prefix && matches!(cs.get(i), Some('"' | '\'')) {
                    let (lit, next) = lex_string(&cs, i, &lower)?;
                    toks.push(Tok::Str(lit));
                    i = next;
                } else {
                    toks.push(Tok::Name(word));
                }
            }
            _ => {
                let op = OPS
                    .iter()
                    .find(|op| op.chars().enumerate().all(|(k, ch)| cs.get(i + k) == Some(&ch)))
                    .ok_or_else(|| format!("invalid character {c:?}"))?;
                match *op {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth = depth.checked_sub(1).ok_or("unmatched bracket")?,
                    _ => {}
                }
                toks.push(Tok::Op(op));
                i += op.len();
            }
        }
    }
    toks.push(Tok::End);
    Ok(toks)
}

/// Scan `digit (["_"] digit)*` starting at `i`; returns the end index.
fn scan_digits(cs: &[char], mut i: usize, ok: fn(&char) -> bool) -> usize {
    if !cs.get(i).is_some_and(ok) {
        return i;
    }
    i += 1;
    loop {
        match (cs.get(i), cs.get(i + 1)) {
            (Some(c), _) if ok(c) => i += 1,
            (Some('_'), Some(c)) if ok(c) => i += 2,
            _ => return i,
        }
    }
}

fn lex_number(cs: &[char], start: usize) -> R<(NumLit, usize)> {
    let text = |a: usize, b: usize| cs[a..b].iter().filter(|c| **c != '_').collect::<String>();
    let radix = match (cs[start], cs.get(start + 1)) {
        ('0', Some('x' | 'X')) => Some(16),
        ('0', Some('o' | 'O')) => Some(8),
        ('0', Some('b' | 'B')) => Some(2),
        _ => None,
    };
    let (lit, end) = if let Some(radix) = radix {
        let mut i = start + 2;
        if cs.get(i) == Some(&'_') {
            i += 1;
        }
        let end = scan_digits(cs, i, |c| c.is_ascii_hexdigit());
        let digits = text(i, end);
        let n = i128::from_str_radix(&digits, radix).map_err(|e| format!("bad number: {e}"))?;
        (NumLit::Int(n), end)
    } else {
        let mut i = scan_digits(cs, start, char::is_ascii_digit);
        let int_end = i;
        let mut is_float = false;
        if cs.get(i) == Some(&'.') {
            is_float = true;
            i = scan_digits(cs, i + 1, char::is_ascii_digit);
        }
        if matches!(cs.get(i), Some('e' | 'E')) {
            let j = i + 1 + usize::from(matches!(cs.get(i + 1), Some('+' | '-')));
            let end = scan_digits(cs, j, char::is_ascii_digit);
            if end > j {
                is_float = true;
                i = end;
            }
        }
        let body = text(start, i);
        if matches!(cs.get(i), Some('j' | 'J')) {
            let f = body.parse::<f64>().map_err(|e| e.to_string())?;
            (NumLit::Imag(f), i + 1)
        } else if is_float {
            (NumLit::Float(body.parse::<f64>().map_err(|e| e.to_string())?), i)
        } else {
            debug_assert_eq!(i, int_end);
            if body.len() > 1 && body.starts_with('0') && body.bytes().any(|b| b != b'0') {
                return Err("leading zeros in decimal integer".into());
            }
            (NumLit::Int(body.parse().map_err(|e| format!("bad integer: {e}"))?), i)
        }
    };
    if cs.get(end).copied().is_some_and(is_id_char) {
        return Err("invalid number literal".into());
    }
    Ok((lit, end))
}

/// Lex one string literal whose opening quote is at `start`; `prefix` is lowercase.
fn lex_string(cs: &[char], start: usize, prefix: &str) -> R<(Lit, usize)> {
    let (raw, bytes, fstr) = (prefix.contains('r'), prefix.contains('b'), prefix.contains('f'));
    let q = cs[start];
    let triple = cs.get(start + 1) == Some(&q) && cs.get(start + 2) == Some(&q);
    let mut i = start + if triple { 3 } else { 1 };
    let mut out: Vec<char> = Vec::new();
    loop {
        let Some(&c) = cs.get(i) else { return Err("unterminated string".into()) };
        if c == q && (!triple || (cs.get(i + 1) == Some(&q) && cs.get(i + 2) == Some(&q))) {
            i += if triple { 3 } else { 1 };
            break;
        }
        if (c == '\n' || c == '\r') && !triple {
            return Err("newline in string".into());
        }
        if bytes && !c.is_ascii() {
            return Err("non-ASCII character in bytes literal".into());
        }
        if c != '\\' {
            out.push(c);
            i += 1;
            continue;
        }
        let Some(&n) = cs.get(i + 1) else { return Err("unterminated string".into()) };
        if raw {
            out.extend([c, n]);
            i += 2;
            continue;
        }
        i += 2;
        let hex = |len: usize, i: &mut usize| -> R<char> {
            let digits: String = cs.get(*i..*i + len).ok_or("truncated escape")?.iter().collect();
            if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("bad escape".into());
            }
            *i += len;
            char::from_u32(u32::from_str_radix(&digits, 16).map_err(|e| e.to_string())?)
                .ok_or_else(|| "bad code point".to_string())
        };
        match n {
            '\n' => {}
            '\r' => {
                if cs.get(i) == Some(&'\n') {
                    i += 1;
                }
            }
            '\\' | '\'' | '"' => out.push(n),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '0'..='7' => {
                let mut v = n.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match cs.get(i).and_then(|d| d.to_digit(8)) {
                        Some(d) => {
                            v = v * 8 + d;
                            i += 1;
                        }
                        None => break,
                    }
                }
                let v = if bytes { v & 0xff } else { v };
                out.push(char::from_u32(v).ok_or("bad octal escape")?);
            }
            'x' => out.push(hex(2, &mut i)?),
            'u' if !bytes => out.push(hex(4, &mut i)?),
            'U' if !bytes => out.push(hex(8, &mut i)?),
            'N' if !bytes => return Err("\\N{...} escapes are not supported".into()),
            _ => out.extend(['\\', n]),
        }
    }
    let lit = if fstr {
        Lit::F
    } else if bytes {
        Lit::Bytes(out.iter().map(|&c| c as u8).collect())
    } else {
        Lit::Str(out.into_iter().collect())
    };
    Ok((lit, i))
}

// ---------------------------------------------------------------- parser

#[derive(Clone, Copy, Debug)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    /// `is` / `is not`: parsed but rejected at evaluation.
    Is,
}

#[derive(Debug)]
enum Node {
    Const(Val),
    List(Vec<Node>),
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
    Compare(Box<Node>, Vec<(Op, Node)>),
    /// Valid Python syntax outside the supported subset; an error when evaluated.
    Unsupported,
}

const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

/// Maximum nesting of expressions, `not` and unary chains (a bracket level costs 3). Python gives up at about
/// 200 nested brackets with a SyntaxError; an error here fails open the same way and
/// keeps the recursive descent (and `ev`, `Drop`) far from the stack limit.
const MAX_DEPTH: usize = 300;

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }

    fn is_op(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == s)
    }

    fn is_kw(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if n == s)
    }

    fn eat_op(&mut self, s: &str) -> bool {
        let hit = self.is_op(s);
        self.pos += usize::from(hit);
        hit
    }

    fn eat_kw(&mut self, s: &str) -> bool {
        let hit = self.is_kw(s);
        self.pos += usize::from(hit);
        hit
    }

    fn expect_op(&mut self, s: &str) -> R<()> {
        if self.eat_op(s) { Ok(()) } else { Err(format!("expected {s:?}")) }
    }

    /// Run `f` one nesting level deeper, failing past `MAX_DEPTH`.
    fn nested(&mut self, f: fn(&mut Self) -> R<Node>) -> R<Node> {
        if self.depth >= MAX_DEPTH {
            return Err("expression nested too deeply".into());
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    fn expr(&mut self) -> R<Node> {
        self.nested(Self::expr_inner)
    }

    /// `or_test ['if' or_test 'else' expr]`
    fn expr_inner(&mut self) -> R<Node> {
        let n = self.or_test()?;
        if self.eat_kw("if") {
            self.or_test()?;
            if !self.eat_kw("else") {
                return Err("expected 'else'".into());
            }
            self.expr()?;
            return Ok(Node::Unsupported);
        }
        Ok(n)
    }

    fn or_test(&mut self) -> R<Node> {
        let mut parts = vec![self.and_test()?];
        while self.eat_kw("or") {
            parts.push(self.and_test()?);
        }
        Ok(if parts.len() == 1 { parts.remove(0) } else { Node::Or(parts) })
    }

    fn and_test(&mut self) -> R<Node> {
        let mut parts = vec![self.not_test()?];
        while self.eat_kw("and") {
            parts.push(self.not_test()?);
        }
        Ok(if parts.len() == 1 { parts.remove(0) } else { Node::And(parts) })
    }

    fn not_test(&mut self) -> R<Node> {
        self.nested(Self::not_test_inner)
    }

    fn not_test_inner(&mut self) -> R<Node> {
        if self.eat_kw("not") {
            return Ok(Node::Not(Box::new(self.not_test()?)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> R<Node> {
        let first = self.binary(1)?;
        let mut rest = Vec::new();
        loop {
            let op = match self.peek().clone() {
                Tok::Op("==") => Op::Eq,
                Tok::Op("!=") => Op::Ne,
                Tok::Op("<") => Op::Lt,
                Tok::Op("<=") => Op::Le,
                Tok::Op(">") => Op::Gt,
                Tok::Op(">=") => Op::Ge,
                Tok::Name(n) if n == "in" => Op::In,
                Tok::Name(n) if n == "not" && self.peek_at(1) == &Tok::Name("in".into()) => {
                    self.pos += 1;
                    Op::NotIn
                }
                Tok::Name(n) if n == "is" => {
                    if self.peek_at(1) == &Tok::Name("not".into()) {
                        self.pos += 1;
                    }
                    Op::Is
                }
                _ => break,
            };
            self.pos += 1;
            rest.push((op, self.binary(1)?));
        }
        Ok(if rest.is_empty() { first } else { Node::Compare(Box::new(first), rest) })
    }

    fn binop_prec(&self) -> Option<u8> {
        match self.peek() {
            Tok::Op("|") => Some(1),
            Tok::Op("^") => Some(2),
            Tok::Op("&") => Some(3),
            Tok::Op("<<" | ">>") => Some(4),
            Tok::Op("+" | "-") => Some(5),
            Tok::Op("*" | "/" | "//" | "%" | "@") => Some(6),
            _ => None,
        }
    }

    /// Bitwise/arithmetic operators: valid syntax, never supported.
    fn binary(&mut self, min: u8) -> R<Node> {
        let mut left = self.unary()?;
        while let Some(p) = self.binop_prec().filter(|p| *p >= min) {
            self.pos += 1;
            self.binary(p + 1)?;
            left = Node::Unsupported;
        }
        Ok(left)
    }

    fn unary(&mut self) -> R<Node> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> R<Node> {
        if self.eat_op("-") || self.eat_op("+") || self.eat_op("~") {
            self.unary()?;
            return Ok(Node::Unsupported);
        }
        let n = self.primary()?;
        if self.eat_op("**") {
            self.unary()?;
            return Ok(Node::Unsupported);
        }
        Ok(n)
    }

    fn primary(&mut self) -> R<Node> {
        let mut n = self.atom()?;
        loop {
            if self.eat_op(".") {
                match self.peek().clone() {
                    Tok::Name(name) if !KEYWORDS.contains(&name.as_str()) => self.pos += 1,
                    _ => return Err("expected attribute name".into()),
                }
            } else if self.eat_op("(") {
                self.call_args()?;
            } else if self.eat_op("[") {
                self.subscript()?;
            } else {
                return Ok(n);
            }
            n = Node::Unsupported;
        }
    }

    fn call_args(&mut self) -> R<()> {
        while !self.is_op(")") {
            if self.eat_op("*") || self.eat_op("**") {
                self.expr()?;
            } else {
                if matches!(self.peek(), Tok::Name(n) if !KEYWORDS.contains(&n.as_str()))
                    && self.peek_at(1) == &Tok::Op("=")
                {
                    self.pos += 2;
                }
                self.expr()?;
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")
    }

    fn subscript(&mut self) -> R<()> {
        loop {
            let mut empty = true;
            for _ in 0..3 {
                if !(self.is_op(":") || self.is_op(",") || self.is_op("]")) {
                    self.expr()?;
                    empty = false;
                }
                if !self.eat_op(":") {
                    break;
                }
                empty = false;
            }
            if empty {
                return Err("empty subscript".into());
            }
            if !self.eat_op(",") || self.is_op("]") {
                break;
            }
        }
        self.expect_op("]")
    }

    fn atom(&mut self) -> R<Node> {
        let tok = self.peek().clone();
        self.pos += 1;
        match tok {
            Tok::Name(n) => match n.as_str() {
                "True" => Ok(Node::Const(Val::Bool(true))),
                "False" => Ok(Node::Const(Val::Bool(false))),
                "None" => Ok(Node::Const(Val::None)),
                _ if KEYWORDS.contains(&n.as_str()) => Err(format!("unexpected keyword {n:?}")),
                _ => Ok(Node::Unsupported),
            },
            Tok::Num(NumLit::Int(i)) => Ok(Node::Const(Val::Int(i))),
            Tok::Num(NumLit::Float(f)) => Ok(Node::Const(Val::Float(f))),
            Tok::Num(NumLit::Imag(f)) => Ok(Node::Const(Val::Imag(f))),
            Tok::Str(first) => {
                let mut lits = vec![first];
                while let Tok::Str(l) = self.peek().clone() {
                    self.pos += 1;
                    lits.push(l);
                }
                concat_strings(lits)
            }
            Tok::Op("...") => Ok(Node::Const(Val::Ellipsis)),
            Tok::Op("(") => {
                if self.eat_op(")") {
                    return Ok(Node::List(Vec::new()));
                }
                let first = self.expr()?;
                if self.is_kw("for") {
                    return Err("generator expressions are not supported".into());
                }
                if !self.is_op(",") {
                    self.expect_op(")")?;
                    return Ok(first);
                }
                let mut items = vec![first];
                while self.eat_op(",") && !self.is_op(")") {
                    items.push(self.expr()?);
                }
                self.expect_op(")")?;
                Ok(Node::List(items))
            }
            Tok::Op("[") => {
                let mut items = Vec::new();
                while !self.is_op("]") {
                    items.push(self.expr()?);
                    if self.is_kw("for") {
                        return Err("comprehensions are not supported".into());
                    }
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.expect_op("]")?;
                Ok(Node::List(items))
            }
            Tok::Op("{") => {
                while !self.is_op("}") {
                    self.expr()?;
                    if self.eat_op(":") {
                        self.expr()?;
                    }
                    if self.is_kw("for") {
                        return Err("comprehensions are not supported".into());
                    }
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.expect_op("}")?;
                Ok(Node::Unsupported)
            }
            other => Err(format!("unexpected token {other:?}")),
        }
    }
}

/// Adjacent string literals concatenate; mixing str and bytes is a syntax error.
fn concat_strings(lits: Vec<Lit>) -> R<Node> {
    let mut text = String::new();
    let mut data = Vec::new();
    let (mut any_str, mut any_bytes, mut any_f) = (false, false, false);
    for l in lits {
        match l {
            Lit::Str(s) => {
                any_str = true;
                text.push_str(&s);
            }
            Lit::Bytes(b) => {
                any_bytes = true;
                data.extend(b);
            }
            Lit::F => any_f = true,
        }
    }
    match (any_str || any_f, any_bytes) {
        (true, true) => Err("cannot mix bytes and nonbytes literals".into()),
        (_, true) => Ok(Node::Const(Val::Bytes(data))),
        _ if any_f => Ok(Node::Unsupported),
        _ => Ok(Node::Const(Val::Str(text))),
    }
}

// ------------------------------------------------------------ evaluation

fn ev(n: &Node) -> R<Val> {
    match n {
        Node::Const(v) => Ok(v.clone()),
        Node::List(items) => Ok(Val::List(items.iter().map(ev).collect::<R<_>>()?)),
        Node::Not(inner) => Ok(Val::Bool(!truthy(&ev(inner)?))),
        // Python evaluates every operand before and/or (no short-circuit on errors).
        Node::And(parts) => {
            let vals = parts.iter().map(ev).collect::<R<Vec<_>>>()?;
            Ok(Val::Bool(vals.iter().all(truthy)))
        }
        Node::Or(parts) => {
            let vals = parts.iter().map(ev).collect::<R<Vec<_>>>()?;
            Ok(Val::Bool(vals.iter().any(truthy)))
        }
        Node::Compare(first, rest) => {
            let mut left = ev(first)?;
            for (op, comp) in rest {
                let right = ev(comp)?;
                if !apply(*op, &coerce(left), &coerce(right.clone()))? {
                    return Ok(Val::Bool(false));
                }
                left = right;
            }
            Ok(Val::Bool(true))
        }
        Node::Unsupported => Err("unsupported expression".into()),
    }
}

fn apply(op: Op, a: &Val, b: &Val) -> R<bool> {
    match op {
        Op::Eq => Ok(py_eq(a, b)),
        Op::Ne => Ok(!py_eq(a, b)),
        Op::Lt | Op::Le | Op::Gt | Op::Ge => py_order(op, a, b),
        Op::In => contains(b, a),
        Op::NotIn => contains(b, a).map(|r| !r),
        Op::Is => Err("operator Is not allowed".into()),
    }
}

fn py_eq(a: &Val, b: &Val) -> bool {
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return num_cmp(x, y) == Some(Ordering::Equal);
    }
    match (a, b) {
        (Val::None, Val::None) | (Val::Ellipsis, Val::Ellipsis) => true,
        (Val::Str(x), Val::Str(y)) => x == y,
        (Val::Bytes(x), Val::Bytes(y)) => x == y,
        (Val::Imag(x), Val::Imag(y)) => x == y,
        (Val::Imag(x), n) | (n, Val::Imag(x)) => *x == 0.0 && num(n).is_some_and(|n| num_cmp(n, Num::I(0)) == Some(Ordering::Equal)),
        (Val::List(x), Val::List(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        _ => false,
    }
}

/// `< <= > >=`; incomparable types are a TypeError.
fn py_order(op: Op, a: &Val, b: &Val) -> R<bool> {
    let from = |o: Option<Ordering>| {
        o.is_some_and(|o| match op {
            Op::Lt => o == Ordering::Less,
            Op::Le => o != Ordering::Greater,
            Op::Gt => o == Ordering::Greater,
            _ => o != Ordering::Less,
        })
    };
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return Ok(from(num_cmp(x, y)));
    }
    match (a, b) {
        (Val::Str(x), Val::Str(y)) => Ok(from(Some(x.cmp(y)))),
        (Val::Bytes(x), Val::Bytes(y)) => Ok(from(Some(x.cmp(y)))),
        (Val::List(x), Val::List(y)) => match x.iter().zip(y).find(|(p, q)| !py_eq(p, q)) {
            Some((p, q)) => py_order(op, p, q),
            None => Ok(from(Some(x.len().cmp(&y.len())))),
        },
        _ => Err("'<' not supported between these types".into()),
    }
}

/// `item in container`.
fn contains(container: &Val, item: &Val) -> R<bool> {
    match (container, item) {
        (Val::List(l), _) => Ok(l.iter().any(|x| py_eq(item, x))),
        (Val::Str(s), Val::Str(t)) => Ok(s.contains(t.as_str())),
        (Val::Bytes(s), Val::Bytes(t)) => Ok(t.is_empty() || s.windows(t.len()).any(|w| w == t.as_slice())),
        (Val::Bytes(s), Val::Int(_) | Val::Bool(_)) => match num(item) {
            Some(Num::I(i)) => u8::try_from(i)
                .map(|byte| s.contains(&byte))
                .map_err(|_| "byte must be in range(0, 256)".to_string()),
            _ => Err("bad bytes item".into()),
        },
        _ => Err("unsupported operand types for 'in'".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar_and_coercion() {
        assert!(eval("'80' == 80"));
        assert!(eval("80 in [80, 443]"));
        assert!(eval("'80' in (80, 443)"));
        assert!(eval("1 < 2 < 3"));
        assert!(!eval("1 < 3 < 2"));
        assert!(eval("'a' not in 'bcd'"));
        assert!(!eval("'80' == 81 or not 1"));
        assert!(eval("[1, 2] == (1, 2)"));
        assert!(!eval("'a' == 1"));
        // A short-circuited chain never evaluates its unsupported tail.
        assert!(!eval("2 < 1 < foo"));
    }

    #[test]
    fn fail_open_and_truthiness() {
        assert!(!eval("0"));
        assert!(eval("1"));
        assert!(!eval("''"));
        assert!(!eval("[]"));
        assert!(!eval("None"));
        for bad in ["", "foo == 1", "true", "-1", "1 + 1", "1 is 1", "'a' < 1", "1 ==", "f(x)"] {
            assert!(eval(bad), "{bad:?} must fail open");
            assert!(try_eval(bad).is_err(), "{bad:?} must be an error");
        }
        // Operands are all evaluated, so an unsupported one errors even after a decisive one.
        assert!(try_eval("1 or foo").is_err());
    }
}
