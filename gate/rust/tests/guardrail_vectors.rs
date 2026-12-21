use omb_gate::guardrails::{evaluate, parse_tool_guardrails};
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
        let expected = blocked_by
            .as_array()
            .unwrap()
            .iter()
            .zip(observed.as_array().unwrap());
        for (call, (blocked_by, observed)) in list("calls").iter().zip(expected) {
            let verdict = evaluate(
                &parsed,
                call["server"].as_str().unwrap(),
                call["name"].as_str().unwrap(),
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
}
