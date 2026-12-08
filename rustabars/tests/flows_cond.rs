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
