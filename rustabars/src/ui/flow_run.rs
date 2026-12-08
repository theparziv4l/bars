//! What the two Execute Flow modals (project page, flow run viewer) share: reading their inputs,
//! building the engine's `FlowStart`, and the warning for a start without targets.

use rustabars::flows::engine::FlowStart;
use serde_json::{Map, Value};

/// Manual targets: one per line, trimmed, blanks dropped.
pub fn manual_targets(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// The variables box: empty is `{}`; anything else must be a JSON object.
pub fn parse_vars(text: &str) -> Result<Map<String, Value>, String> {
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err("Variables must be a JSON object".into()),
        Err(e) => Err(format!("Variables are not valid JSON: {e}")),
    }
}

/// What the Execute button starts. Like the React payload and the Python manager: manual targets
/// win; otherwise the selected hosts (`hosts` as (id, ip)) are resolved to their IPs (hosts
/// without one are skipped); one selected host with no manual targets also goes as `host_id`;
/// exactly one manual target also goes as `target`. Selected hosts that all lack an IP are
/// refused: empty targets would run the flow on every project host.
pub fn start_request(hosts: &[(i64, &str)], selected: &[i64], manual: &str, vars: &str) -> Result<FlowStart, String> {
    let variables = parse_vars(vars)?;
    let manual = manual_targets(manual);
    let host_id = if let ([only], true) = (selected, manual.is_empty()) { Some(*only) } else { None };
    let target = if let [only] = manual.as_slice() { Some(only.clone()) } else { None };
    let targets: Vec<String> = if manual.is_empty() {
        hosts.iter().filter(|(id, ip)| selected.contains(id) && !ip.is_empty()).map(|(_, ip)| (*ip).to_string()).collect()
    } else {
        manual
    };
    if targets.is_empty() && !selected.is_empty() {
        return Err("Selected hosts have no IP address".into());
    }
    Ok(FlowStart { variables, target, targets, host_id })
}

/// The warning to confirm before a start with no targets at all, which the engine turns into a
/// run against every in-scope host of the project (`in_scope` of them). None when the start has
/// targets, or there is no host it could reach.
pub fn all_hosts_notice(req: &FlowStart, in_scope: usize) -> Option<String> {
    (req.targets.is_empty() && req.host_id.is_none() && in_scope > 0)
        .then(|| format!("No targets selected: runs against all {in_scope} in-scope hosts. Start anyway?"))
}

/// Sorts hosts by IP, numerically (F22); hosts without an IP go last.
pub fn sort_by_ip<T>(hosts: &mut [T], ip: impl Fn(&T) -> &str) {
    hosts.sort_by_cached_key(|h| {
        let ip = ip(h);
        (ip.is_empty(), rustabars::model::ip_sort_key(ip))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOSTS: [(i64, &str); 4] = [(1, "10.0.0.1"), (2, "10.0.0.2"), (3, ""), (4, "10.0.0.4")];

    #[test]
    fn start_request_resolves_hosts_to_ips() {
        // Several hosts: their IPs in picker order, ip-less hosts skipped, no host_id.
        let r = start_request(&HOSTS, &[4, 3, 1], "", "").unwrap();
        assert_eq!((r.targets.clone(), r.host_id, r.target.clone()), (vec!["10.0.0.1".to_string(), "10.0.0.4".to_string()], None, None));
        // One host: also host_id.
        let r = start_request(&HOSTS, &[2], "", "").unwrap();
        assert_eq!((r.targets.clone(), r.host_id), (vec!["10.0.0.2".to_string()], Some(2)));
        // Manual targets win over the picker; lines trimmed, blanks dropped; no host_id.
        let r = start_request(&HOSTS, &[2], "  a.example \n\n b.example\n", "").unwrap();
        assert_eq!((r.targets.clone(), r.host_id, r.target.clone()), (vec!["a.example".to_string(), "b.example".to_string()], None, None));
        // Exactly one manual target also goes as `target`.
        let r = start_request(&HOSTS, &[], "10.9.9.9", "").unwrap();
        assert_eq!((r.targets.clone(), r.target.clone(), r.host_id), (vec!["10.9.9.9".to_string()], Some("10.9.9.9".into()), None));
        // Hosts chosen but none has an IP (or a stale id): refused, never empty targets.
        for sel in [&[3][..], &[3, 99][..], &[99][..]] {
            assert_eq!(start_request(&HOSTS, sel, "", "").unwrap_err(), "Selected hosts have no IP address");
        }
        // Manual targets make the picker irrelevant, so ip-less hosts do not block.
        assert!(start_request(&HOSTS, &[3], "a.example", "").is_ok());
        // Nothing chosen: empty (the engine then resolves the project's hosts).
        let r = start_request(&HOSTS, &[], "", "").unwrap();
        assert_eq!((r.targets.is_empty(), r.target, r.host_id), (true, None, None));
        // Variables pass through; bad ones refuse.
        assert_eq!(start_request(&HOSTS, &[], "", "{\"k\": \"v\"}").unwrap().variables["k"], json!("v"));
        assert!(start_request(&HOSTS, &[], "", "{oops").is_err());
    }

    #[test]
    fn vars_must_be_a_json_object() {
        assert_eq!(parse_vars("  "), Ok(Map::new()));
        assert_eq!(parse_vars("{\"a\": 1}").unwrap()["a"], json!(1));
        assert!(parse_vars("[1]").is_err());
        assert!(parse_vars("{oops").is_err());
    }

    /// C2: only a start with no targets at all needs the confirmation.
    #[test]
    fn empty_start_warns_with_the_host_count() {
        let empty = start_request(&HOSTS, &[], "", "").unwrap();
        assert_eq!(all_hosts_notice(&empty, 7).unwrap(), "No targets selected: runs against all 7 in-scope hosts. Start anyway?");
        assert_eq!(all_hosts_notice(&empty, 0), None, "nothing to run against");
        for ok in [start_request(&HOSTS, &[1], "", ""), start_request(&HOSTS, &[1, 2], "", ""), start_request(&HOSTS, &[], "a.example", "")] {
            assert_eq!(all_hosts_notice(&ok.unwrap(), 7), None);
        }
    }

    #[test]
    fn hosts_sort_numerically_by_ip() {
        let mut v = vec!["10.0.0.10", "", "10.0.0.2", "9.1.1.1"];
        sort_by_ip(&mut v, |s| s);
        assert_eq!(v, ["9.1.1.1", "10.0.0.2", "10.0.0.10", ""]);
    }
}
