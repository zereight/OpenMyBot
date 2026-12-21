use omb_gate::guardrails::{Policy, Tool, parse_raw_tool_identity, parse_tool_guardrails};
use serde_json::Value;
use serde_json::json;

#[test]
fn answers_the_shared_vectors_as_tool_guardrails_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../shared/tool-guardrails.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let list = |key: &str| vectors[key].as_array().unwrap();
    for rules in list("invalid") {
        assert!(
            parse_tool_guardrails(Some(rules)).is_err(),
            "parsed invalid rules: {rules}"
        );
    }
    for rules in list("valid") {
        if let Err(error) = parse_tool_guardrails(Some(rules)) {
            panic!("refused valid rules ({error}): {rules}");
        }
    }
    let mut checked = 0;
    let mut observations = 0;
    for ((rules, blocked_by), observed) in list("policies")
        .iter()
        .zip(list("blockedBy"))
        .zip(list("observed"))
    {
        let parsed = parse_tool_guardrails(Some(rules))
            .unwrap_or_else(|error| panic!("refused valid rules ({error}): {rules}"));
        let policy = Policy::new(parsed, Vec::new(), None);
        let expected = blocked_by
            .as_array()
            .unwrap()
            .iter()
            .zip(observed.as_array().unwrap());
        for (call, (blocked_by, observed)) in list("calls").iter().zip(expected) {
            let verdict = policy.evaluate(
                Tool::Mcp {
                    server: call["server"].as_str().unwrap(),
                    name: call["name"].as_str().unwrap(),
                },
                &call["args"],
            );
            assert_eq!(
                verdict.blocking.map_or("", |rule| rule.id.as_str()),
                blocked_by.as_str().unwrap(),
                "rules {rules} on call {call}"
            );
            let seen: Vec<Value> = verdict
                .observed
                .iter()
                .map(|seen| json!({ "ruleId": seen.rule_id, "text": seen.text, "index": seen.index }))
                .collect();
            assert_eq!(
                &Value::Array(seen),
                observed,
                "rules {rules} on call {call}"
            );
            checked += 1;
            observations += verdict.observed.len();
        }
    }
    assert!(checked > 3_000, "only {checked} vectors were read");
    assert!(
        observations > 200,
        "only {observations} observations were read"
    );
    let protected: Vec<String> = list("protectedPaths")
        .iter()
        .map(|path| path.as_str().unwrap().to_owned())
        .collect();
    let (mut hook_calls, mut refused) = (0, 0);
    for (rules, verdicts) in list("hookPolicies").iter().zip(list("hookVerdicts")) {
        let parsed = parse_tool_guardrails(Some(rules))
            .unwrap_or_else(|error| panic!("refused valid rules ({error}): {rules}"));
        let policy = Policy::new(parsed, protected.clone(), None);
        for (call, expected) in list("hookCalls").iter().zip(verdicts.as_array().unwrap()) {
            let tool = parse_raw_tool_identity(call["tool"].as_str().unwrap());
            let verdict = policy.evaluate(tool, &call["input"]);
            let seen: Vec<Value> = verdict
                .observed
                .iter()
                .map(|seen| json!({ "ruleId": seen.rule_id, "text": seen.text, "index": seen.index }))
                .collect();
            assert_eq!(
                json!({
                    "tool": tool.label(),
                    "blockedBy": verdict.blocking.map_or("", |rule| rule.id.as_str()),
                    "message": verdict.blocking.map_or("", |rule| rule.message.as_str()),
                    "observed": seen,
                }),
                *expected,
                "rules {rules} on hook call {call}"
            );
            hook_calls += 1;
            refused += usize::from(verdict.blocking.is_some());
        }
    }
    assert!(hook_calls > 400, "only {hook_calls} hook calls were read");
    assert!(refused > 60, "only {refused} hook calls were refused");
}
