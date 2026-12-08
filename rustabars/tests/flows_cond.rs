mod common;

use rustabars::flows::cond::eval;

fn cases() -> Vec<(String, String, bool, bool)> {
    common::fixture_dir("flows_cond")
        .into_iter()
        .map(|(name, v)| {
            let input = v["input"].as_str().expect("input").to_string();
            let value = v["output"]["value"].as_bool().expect("value");
            let error = v["output"]["error"].as_bool().expect("error");
            (name, input, value, error)
        })
        .collect()
}

#[test]
fn cond_goldens() {
    let cases = cases();
    assert!(cases.len() >= 60, "only {} goldens", cases.len());
    let bad: Vec<String> = cases
        .iter()
        .filter(|(_, input, value, _)| eval(input) != *value)
        .map(|(name, input, value, _)| format!("{name}: {input:?} expected {value}"))
        .collect();
    assert!(bad.is_empty(), "{} mismatches:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn cond_error_fails_open() {
    let errors: Vec<_> = cases().into_iter().filter(|c| c.3).collect();
    assert!(errors.len() >= 10, "only {} error goldens", errors.len());
    for (name, input, value, _) in &errors {
        assert!(*value, "{name}: golden for an error must be true");
        assert!(eval(input), "{name}: {input:?} must fail open");
    }
    // Python-ish names, arithmetic, calls and empty input all run the step.
    for expr in ["true", "x == 1", "1 + 1 == 2", "len('a') == 1", "", "   ", "1 ==", "-1 < 0"] {
        assert!(eval(expr), "{expr:?}");
    }
}

// Unbounded recursion would overflow the 2 MB test-thread stack and abort the
// process; Python raises SyntaxError/RecursionError, which fails open.
#[test]
fn cond_deep_nesting_fails_open() {
    let brackets = "[".repeat(1000) + "1" + &"]".repeat(1000);
    let parens = "(".repeat(1000) + "1" + &")".repeat(1000);
    assert!(eval(&brackets), "nested brackets");
    assert!(eval(&parens), "nested parens");
    assert!(eval(&format!("{}1", "not ".repeat(100_000))), "not chain");
    assert!(eval(&format!("{}1", "-".repeat(100_000))), "minus chain");
    assert!(eval(&format!("1{}", " ** 1".repeat(100_000))), "power chain");
    assert!(eval(&format!("{}1", "1 if 1 else ".repeat(100_000))), "ternary chain");
    // Moderate nesting still evaluates normally.
    assert!(!eval(&format!("{}0{}", "(".repeat(20), ")".repeat(20))));
    assert!(!eval(&format!("{}0", "not not ".repeat(20))));
    assert!(eval(&format!("{}1{}", "(".repeat(90), ")".repeat(90))), "90 levels still parse");
    // Mixed worst case near the limit must not overflow either.
    assert!(eval(&format!("{}1", "(not -".repeat(99))));
}
