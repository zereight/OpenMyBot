use omb_gate::browser_launch::opens_browser_window;
use serde_json::Value;

#[test]
fn refuses_the_calls_browser_launch_guard_ts_refused() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/browser_launch_vectors.json"
    );
    let vectors: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let wrong: Vec<String> = vectors
        .iter()
        .filter(|vector| {
            opens_browser_window(vector["tool"].as_str().unwrap(), &vector["input"])
                != vector["denied"].as_bool().unwrap()
        })
        .map(Value::to_string)
        .collect();
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let denied = vectors
        .iter()
        .filter(|vector| vector["denied"] == true)
        .count();
    assert!(
        vectors.len() > 1_000 && denied > 400,
        "{} vectors, {denied} denied",
        vectors.len()
    );
}
