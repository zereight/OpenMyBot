use omb_gate::scope::{allows_tool, parse_tool_scope};
use serde_json::Value;

#[test]
fn answers_the_shared_vectors_as_tool_scope_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../shared/tool-scope.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for scope in vectors["invalid"].as_array().unwrap() {
        assert!(
            parse_tool_scope(scope).is_none(),
            "parsed an invalid selection: {scope}"
        );
    }
    let calls = vectors["calls"].as_array().unwrap();
    let mut checked = 0;
    for (scope, row) in vectors["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .zip(vectors["allowed"].as_array().unwrap())
    {
        let parsed =
            parse_tool_scope(scope).unwrap_or_else(|| panic!("refused a valid selection: {scope}"));
        for (call, expected) in calls.iter().zip(row.as_str().unwrap().chars()) {
            let allowed = allows_tool(
                &parsed,
                call["server"].as_str().unwrap(),
                call["name"].as_str().unwrap(),
                call.get("args"),
            );
            assert_eq!(allowed, expected == '1', "selection {scope} on call {call}");
            checked += 1;
        }
    }
    assert!(checked > 6_000, "only {checked} vectors were read");
}
