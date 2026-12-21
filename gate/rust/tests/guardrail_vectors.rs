use omb_gate::guardrails::{blocking_rule, parse_tool_guardrails};
use serde_json::Value;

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
    for (rules, row) in list("policies").iter().zip(list("blockedBy")) {
        let parsed = parse_tool_guardrails(Some(rules))
            .unwrap_or_else(|error| panic!("refused valid rules ({error}): {rules}"));
        for (call, expected) in list("calls").iter().zip(row.as_array().unwrap()) {
            let blocked = blocking_rule(
                &parsed,
                call["server"].as_str().unwrap(),
                call["name"].as_str().unwrap(),
                &call["args"],
            )
            .map_or("", |rule| rule.id.as_str());
            assert_eq!(
                blocked,
                expected.as_str().unwrap(),
                "rules {rules} on call {call}"
            );
            checked += 1;
        }
    }
    assert!(checked > 3_000, "only {checked} vectors were read");
}
