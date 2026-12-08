mod common;

use rustabars::templating::*;
use serde_json::{Value, json};
use std::process::Command;

// ------------------------------------------------------------------ harness

/// The lookup state the Python `render` receives, as plain JSON.
struct Ctx {
    vars: Value,
    outs: Value,
    names: Value,
    latest: Value,
}

impl Ctx {
    fn vars(vars: Value) -> Ctx {
        Ctx { vars, outs: Value::Null, names: Value::Null, latest: Value::Null }
    }

    /// Same lookup order as `TemplateEngine.render`: simple var, else exec id
    /// (digits) or item name (latest map falls back to the name map), then
    /// path navigation over the stored output (`{}` when the exec has none).
    fn lookup(&self, p: &Placeholder) -> Option<Value> {
        let Some(scope) = &p.scope else {
            let Some(Seg::Key(k)) = p.path.first() else { return None };
            return self.vars.get(k).filter(|v| !v.is_null()).cloned();
        };
        let exec_id = if !scope.is_empty() && scope.chars().all(|c| c.is_ascii_digit()) {
            scope.parse::<u64>().ok()?
        } else {
            let non_empty = |m: &Value| m.as_object().filter(|o| !o.is_empty()).cloned();
            let map = if p.latest { non_empty(&self.latest).or_else(|| non_empty(&self.names)) } else { non_empty(&self.names) };
            map?.get(scope)?.as_u64()?
        };
        let data = self.outs.get(exec_id.to_string()).cloned().unwrap_or_else(|| json!({}));
        navigate(&data, &p.path)
    }

    fn render(&self, template: &str, mode: Mode) -> Rendered {
        render(template, mode, &|p| self.lookup(p))
    }
}

fn mode(shell: bool) -> Mode {
    if shell { Mode::Shell } else { Mode::Raw }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

fn fixture(rel: &str) -> Vec<Value> {
    common::fixture(&format!("templating/{rel}")).as_array().expect("array of cases").clone()
}

/// Cases whose expected output changes because of F16 (`${...}` stays literal,
/// `{{` and `}}` are literal braces). Each: (golden name, new expected text, reason).
/// None of these has unresolved placeholders in either version.
const F16_ENGINE: &[(&str, &str, &str)] = &[
    ("edge-'{{a}}'-True", "{a}", "{{ and }} are escapes, so {a} is not a placeholder"),
    ("edge-'{{a}}'-False", "{a}", "{{ and }} are escapes, so {a} is not a placeholder"),
    ("edge-'{{a}'-True", "{a}", "{{ is an escape, the lone } stays literal"),
    ("edge-'{{a}'-False", "{a}", "{{ is an escape, the lone } stays literal"),
    ("edge-'${a}'-True", "${a}", "${...} is shell parameter expansion and stays literal"),
    ("edge-'${a}'-False", "${a}", "${...} is shell parameter expansion and stays literal"),
];

/// Not an F-fix: serde_json (without `arbitrary_precision`) reads the Python int 10**20 as the
/// float 1e20, so it renders `1e+20`. Integers above u64::MAX are the only affected values.
const BIG_INT_CASE: &str = "type17-";

// ------------------------------------------------------------------ goldens

#[test]
fn templating_goldens_engine() {
    let mut failures = Vec::new();
    let mut f16_seen = 0;
    let cases = fixture("engine_cases.json");
    for c in &cases {
        let name = c["name"].as_str().unwrap();
        let ctx = Ctx { vars: c["variables"].clone(), outs: c["execution_outputs"].clone(), names: c["item_name_to_execution"].clone(), latest: c["latest_item_name_to_execution"].clone() };
        let got = ctx.render(c["template"].as_str().unwrap(), mode(c["shell"].as_bool().unwrap()));
        let python_text = c["expected"].as_str().unwrap();
        let python_text: &str = &if name.starts_with(BIG_INT_CASE) { python_text.replace("100000000000000000000", "1e+20") } else { python_text.to_string() };
        let (want, reason) = match F16_ENGINE.iter().find(|(n, _, _)| *n == name) {
            Some((_, text, why)) => {
                f16_seen += 1;
                assert_ne!(*text, python_text, "{name}: F16 entry equals the Python output ({why})");
                (*text, Some(*why))
            }
            None => (python_text, None),
        };
        let want_unresolved = strings(&c["expected_unresolved"]);
        if got.text != want || got.unresolved != want_unresolved {
            let tag = reason.map_or(String::new(), |r| format!(" [F16: {r}]"));
            failures.push(format!("{name}{tag}: template {:?} got {:?} {:?}, want {:?} {:?}", c["template"], got.text, got.unresolved, want, want_unresolved));
        }
    }
    assert_eq!(f16_seen, F16_ENGINE.len(), "every F16 entry must name an existing golden case");
    assert!(failures.is_empty(), "{} of {} cases failed:\n{}", failures.len(), cases.len(), failures.join("\n"));
}

/// No corpus case changes under F16: the library has `${n%/*}`-style expansions, none of which
/// ever matched the placeholder grammar, and no `{{` or `}}`.
#[test]
fn templating_goldens_corpus() {
    let mut failures = Vec::new();
    let cases = fixture("corpus_cases.json");
    assert_eq!(cases.len(), 239);
    for c in &cases {
        let template = c["template"].as_str().unwrap();
        let src = c["sources"][0].as_str().unwrap();
        let ctx = Ctx::vars(c["variables"].clone());
        let shell = ctx.render(template, Mode::Shell);
        let raw = ctx.render(template, Mode::Raw);
        if shell.text != c["expected_shell"].as_str().unwrap() || shell.unresolved != strings(&c["expected_unresolved_shell"]) {
            failures.push(format!("{src} (shell): got {:?} want {}", shell.text, c["expected_shell"]));
        }
        if raw.text != c["expected_raw"].as_str().unwrap() || !raw.unresolved.is_empty() {
            failures.push(format!("{src} (raw): got {:?} want {}", raw.text, c["expected_raw"]));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

// ------------------------------------------------------------------ F16

#[test]
fn render_shell_braces_literal() {
    let ctx = Ctx::vars(json!({"HOME": "/root", "a": "A", "p": "x y"}));
    for m in [Mode::Shell, Mode::Raw] {
        // awk program with escaped braces; the dollar-one is not a placeholder
        let r = ctx.render("awk '{{print $1}}' f", m);
        assert_eq!((r.text.as_str(), r.unresolved.len()), ("awk '{print $1}' f", 0));
        // parameter expansion stays untouched even though HOME and a are variables
        let r = ctx.render("echo ${HOME} ${a}", m);
        assert_eq!((r.text.as_str(), r.unresolved.len()), ("echo ${HOME} ${a}", 0));
        // brace group with spaces is no placeholder
        let r = ctx.render("{ cmd; } && echo {a}", m);
        assert_eq!((r.text.as_str(), r.unresolved.len()), ("{ cmd; } && echo A", 0));
        // escapes and a placeholder side by side
        assert_eq!(ctx.render("x}} {{ {{{a}}}", m).text, "x} { {A}");
    }
    // `${n%/*}` style expansions never matched the grammar and still do not
    let r = ctx.render("whois \"${n%/*}\" ${d%%.*} ${mx:-NONE}", Mode::Shell);
    assert_eq!(r.text, "whois \"${n%/*}\" ${d%%.*} ${mx:-NONE}");
    // a `$` that is not followed by a brace does not stop a placeholder
    assert_eq!(ctx.render("$a {a} $", Mode::Raw).text, "$a A $");
    // a placeholder next to a literal expansion is still quoted by context
    assert_eq!(ctx.render("${HOME}/'{p}'", Mode::Shell).text, "${HOME}/'x y'");
}

#[test]
fn f16_dollar_brace_literal_and_double_brace_escape() {
    let ctx = Ctx::vars(json!({"a": "A"}));
    assert_eq!(ctx.render("${a}", Mode::Raw).text, "${a}");
    assert_eq!(ctx.render("${{a}}", Mode::Raw).text, "${a}");
    assert_eq!(ctx.render("{{a}}", Mode::Raw).text, "{a}");
    assert_eq!(ctx.render("{{{a}}}", Mode::Raw).text, "{A}");
    // a literal ${...} or escaped placeholder is not reported as unresolved or collected
    let r = ctx.render("${zzz} {{zzz}}", Mode::Raw);
    assert!(r.unresolved.is_empty());
    assert!(placeholders("${zzz} {{zzz}}").is_empty());
}

// ------------------------------------------------------------------ language rules

#[test]
fn placeholders_parse() {
    let ph = placeholders("a {t} {12.ports[0].name} {latest:Nmap Scan.x[*]} {latest} {1a.x}");
    assert_eq!(ph.len(), 5);
    assert_eq!((ph[0].raw.as_str(), ph[0].latest, ph[0].scope.clone(), ph[0].path.clone()), ("{t}", false, None, vec![Seg::Key("t".into())]));
    assert_eq!(ph[1].scope.as_deref(), Some("12"));
    assert_eq!(ph[1].path, vec![Seg::Key("ports".into()), Seg::Index(0), Seg::Key("name".into())]);
    assert!(ph[2].latest);
    assert_eq!(ph[2].scope.as_deref(), Some("Nmap Scan"));
    assert_eq!(ph[2].path, vec![Seg::Key("x".into()), Seg::All]);
    assert_eq!(ph[3].scope, None); // {latest} is a simple variable
    assert_eq!(ph[3].path, vec![Seg::Key("latest".into())]);
    assert_eq!(ph[4].scope.as_deref(), Some("1a")); // digit-leading item name
}

#[test]
fn navigate_paths() {
    let d = json!({"x": [10, 20], "y": {"z": [{"w": "deep"}]}, "s": "str", "n": null});
    let p = |t: &str| placeholders(t).remove(0).path;
    assert_eq!(navigate(&d, &p("{1.x[1]}")), Some(json!(20)));
    assert_eq!(navigate(&d, &p("{1.x[2]}")), None);
    assert_eq!(navigate(&d, &p("{1.x[99999999999999999999]}")), None);
    assert_eq!(navigate(&d, &p("{1.y.z[0].w}")), Some(json!("deep")));
    assert_eq!(navigate(&d, &p("{1.x[*]}")), Some(json!([10, 20])));
    // `[*]` ends navigation; the rest of the path is dropped
    assert_eq!(navigate(&d, &p("{1.x[*].y}")), Some(json!([10, 20])));
    assert_eq!(navigate(&d, &p("{1.s[*]}")), None);
    assert_eq!(navigate(&d, &p("{1.s.q}")), None);
    assert_eq!(navigate(&d, &p("{1.n}")), None);
    assert_eq!(navigate(&d, &p("{1.x[0][0]}")), None);
    // an index token that Python's tokenizer would spin on is simply unresolvable here
    assert_eq!(navigate(&d, &p("{1.x[a]}")), None);
}

#[test]
fn falsy_values_substitute() {
    let ctx = Ctx::vars(json!({"z": 0, "f": false, "e": "", "l": [], "d": {}, "n": null}));
    let r = ctx.render("{z}|{f}|{e}|{l}|{d}|{n}|{missing}", Mode::Raw);
    assert_eq!(r.text, "0|false|||{}|{n}|{missing}");
    assert_eq!(r.unresolved, vec!["{n}", "{missing}"]);
}

#[test]
fn exec_and_item_refs() {
    let ctx = Ctx {
        vars: json!({}),
        outs: json!({"1": {"x": "one"}, "2": {"x": "two"}}),
        names: json!({"Scan": 1}),
        latest: json!({"Scan": 2}),
    };
    let r = ctx.render("{1.x} {Scan.x} {latest:Scan.x} {7.x} {Nope.x} {2.q}", Mode::Raw);
    assert_eq!(r.text, "one one two {7.x} {Nope.x} {2.q}");
    assert_eq!(r.unresolved, vec!["{7.x}", "{Nope.x}", "{2.q}"]);
}

#[test]
fn parsed_result_unwrap() {
    let r = |v: Value, scoped: bool| render(if scoped { "{5.k}" } else { "{k}" }, Mode::Raw, &|_| Some(v.clone())).text;
    assert_eq!(r(json!({"value": [22, 80], "data_type": "list", "match_count": 2}), true), "22 80");
    assert_eq!(r(json!({"value": null, "data_type": "string"}), true), "None");
    assert_eq!(r(json!({"value": 1}), true), "{\"value\": 1}"); // only `value`: not a wrapper
    // simple variables are never unwrapped
    assert_eq!(r(json!({"value": 80, "data_type": "int"}), false), "{\"value\": 80, \"data_type\": \"int\"}");
}

#[test]
fn unresolved_deduped_in_order() {
    let ctx = Ctx::vars(json!({"a": "A"}));
    let r = ctx.render("{b} {a} {c} {b} {1.x} {c}", Mode::Shell);
    assert_eq!(r.text, "{b} A {c} {b} {1.x} {c}");
    assert_eq!(r.unresolved, vec!["{b}", "{c}", "{1.x}"]);
}

#[test]
fn replacement_not_rescanned() {
    let ctx = Ctx::vars(json!({"a": "{b}", "b": "B"}));
    let r = ctx.render("{a}", Mode::Raw);
    assert_eq!((r.text.as_str(), r.unresolved.len()), ("{b}", 0));
    assert_eq!(ctx.render("{a}", Mode::Shell).text, "'{b}'");
}

#[test]
fn raw_format_goldens() {
    for (v, want) in [
        (json!([1, "a", true, null, 2.0]), "1 a True None 2.0"),
        (json!({"k": "é", "n": [1, 2.5]}), "{\"k\": \"\\u00e9\", \"n\": [1, 2.5]}"),
        (json!(true), "true"),
        (json!(false), "false"),
        (json!(1e20), "1e+20"),
        (json!(1e-7), "1e-07"),
        (json!("raw"), "raw"),
        (json!([[1, 2], {"k": 1}]), "[1, 2] {'k': 1}"),
    ] {
        assert_eq!(value_text(&v), want);
    }
}

// ------------------------------------------------------------------ real sh

const NASTY: &[&str] = &["P@ss$w0rd!", "a'b\"c", "x;id`whoami`$(id)", "back\\slash", "with space", "*", ""];

/// Render in shell mode, hand the result to a real `sh` as arguments, return its argv.
fn run_args(template: &str, vars: Value) -> Vec<String> {
    let cmd = Ctx::vars(vars).render(template, Mode::Shell);
    assert!(cmd.unresolved.is_empty(), "{:?}", cmd.unresolved);
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("set -- {}; printf '%s\\0' \"$@\"", cmd.text))
        .output()
        .expect("spawn sh");
    assert!(out.status.success(), "sh failed for {:?}: {}", cmd.text, String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    stdout.strip_suffix('\0').map_or_else(Vec::new, |s| s.split('\0').map(String::from).collect())
}

#[test]
fn shell_quote_contexts_real_sh() {
    for pw in NASTY {
        for tpl in ["-p '{password}'", "-p \"{password}\""] {
            assert_eq!(run_args(tpl, json!({"password": pw})), vec!["-p", pw], "{tpl} {pw:?}");
        }
        if !pw.contains(' ') {
            // bare placeholder keeps sh word splitting on whitespace; everything else is neutralised
            assert_eq!(run_args("-p {password}", json!({"password": pw})), vec!["-p", pw], "bare {pw:?}");
            let embedded = run_args("{domain}/{username}:{password}@10.0.0.1", json!({"domain": "CORP", "username": "bob", "password": pw}));
            assert_eq!(embedded, vec![format!("CORP/bob:{pw}@10.0.0.1")], "embedded {pw:?}");
        }
    }
    assert_eq!(run_args("{hosts}", json!({"hosts": "10.0.0.1 10.0.0.2"})), vec!["10.0.0.1", "10.0.0.2"]);
    assert_eq!(run_args("{hosts}", json!({"hosts": ["10.0.0.1", "a b"]})), vec!["10.0.0.1", "a b"]);
    // plain values unchanged in shell mode, and raw mode leaves `a;b` alone
    let ctx = Ctx::vars(json!({"p": "22,80", "t": "10.0.0.1", "v": "a;b"}));
    assert_eq!(ctx.render("nmap -p {p} {t}", Mode::Shell).text, "nmap -p 22,80 10.0.0.1");
    assert_eq!(ctx.render("x {v}", Mode::Raw).text, "x a;b");
}

#[test]
fn shell_quote_single_ctx() {
    let ctx = Ctx::vars(json!({"p": "it's", "l": ["a b", "c'd"], "d": {"k": "v'"}}));
    assert_eq!(ctx.render("'{p}'", Mode::Shell).text, "'it'\\''s'");
    assert_eq!(ctx.render("'{l}'", Mode::Shell).text, "'a b c'\\''d'");
    assert_eq!(ctx.render("'{d}'", Mode::Shell).text, "'{\"k\": \"v'\\''\"}'");
}

#[test]
fn shell_quote_double_ctx() {
    let ctx = Ctx::vars(json!({"p": "a\\b\"c$d`e'f!\n"}));
    assert_eq!(ctx.render("\"{p}\"", Mode::Shell).text, "\"a\\\\b\\\"c\\$d\\`e'f!\n\"");
}

#[test]
fn shell_quote_bare_ctx() {
    let ctx = Ctx::vars(json!({"w": "  a   b\tc  ", "e": "", "s": " ", "l": [], "l2": ["a b", true, null, [1, 2]], "d": {}, "caf": "café", "n": 5}));
    assert_eq!(ctx.render("{w}", Mode::Shell).text, "a b c");
    assert_eq!(ctx.render("[{e}]", Mode::Shell).text, "['']");
    assert_eq!(ctx.render("[{s}]", Mode::Shell).text, "[' ']");
    assert_eq!(ctx.render("[{l}]", Mode::Shell).text, "[]");
    assert_eq!(ctx.render("{l2}", Mode::Shell).text, "'a b' true None '1 2'");
    assert_eq!(ctx.render("{d}", Mode::Shell).text, "'{}'");
    assert_eq!(ctx.render("{caf} {n}", Mode::Shell).text, "'café' 5");
}

#[test]
fn shell_quote_embedded_word() {
    let ctx = Ctx::vars(json!({"d": "CORP", "u": "bob", "p": "P@ss$w0rd!"}));
    assert_eq!(ctx.render("{d}/{u}:{p}@10.0.0.1", Mode::Shell).text, "CORP/bob:'P@ss$w0rd!'@10.0.0.1");
}

/// Property check through real sh: for generated nasty values, the quoted and (whitespace-free)
/// bare placeholders hand the value back as exactly one argument.
#[test]
fn shell_roundtrip_random_values() {
    // tiny deterministic xorshift, no extra crate
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let alphabet: Vec<char> = "ab Z09-_./@:,'\"\\$`!*?;&|<>(){}[]#~%^=+\té\n".chars().collect();
    for _ in 0..150 {
        let len = (next() % 12) as usize;
        let value: String = (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect();
        let vars = json!({"v": value});
        assert_eq!(run_args("'{v}'", vars.clone()), vec![value.clone()], "single {value:?}");
        assert_eq!(run_args("\"{v}\"", vars.clone()), vec![value.clone()], "double {value:?}");
        if !value.is_empty() && !value.chars().any(char::is_whitespace) {
            assert_eq!(run_args("{v}", vars), vec![value.clone()], "bare {value:?}");
        }
    }
}
