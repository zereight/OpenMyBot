use omb_gate::redact::redact_secrets_in_text;
use serde_json::Value;

#[test]
fn redacts_the_shared_vectors_as_redact_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../shared/redact.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let vectors = vectors.as_array().unwrap();
    let wrong: Vec<String> = vectors
        .iter()
        .filter_map(|vector| {
            let text = vector["text"].as_str().unwrap();
            let redacted = redact_secrets_in_text(text);
            (redacted != vector["redacted"].as_str().unwrap()).then(|| {
                format!(
                    "{text:?}\n  gave {redacted:?}\n  want {}",
                    vector["redacted"]
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(
        vectors.len() > 200,
        "only {} vectors were read",
        vectors.len()
    );
}
