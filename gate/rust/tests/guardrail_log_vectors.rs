use omb_gate::guardrail_log::{iso_time, observation_excerpt, observation_rows};
use omb_gate::guardrails::{LogTarget, Observation, Tool, Verdict, parse_tool_guardrails};
use serde_json::{Value, json};

#[test]
fn writes_the_shared_observations_as_tool_guardrail_log_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/tool-guardrail-log.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let list = |key: &str| vectors[key].as_array().unwrap();
    let units = |value: &Value| usize::try_from(value.as_u64().unwrap()).unwrap();
    for vector in list("excerpts") {
        let text = vector["text"].as_str().unwrap();
        assert_eq!(
            observation_excerpt(text, units(&vector["index"])),
            vector["excerpt"].as_str().unwrap(),
            "excerpt of {vector}"
        );
    }
    for vector in list("times") {
        assert_eq!(
            iso_time(vector["ms"].as_u64().unwrap()),
            vector["iso"].as_str().unwrap()
        );
    }
    for record in list("records") {
        let blocker = record["blockedBy"].as_str().map(|id| {
            parse_tool_guardrails(Some(&json!([{ "id": id, "tools": ["*"], "message": "m" }])))
                .unwrap()
        });
        let verdict = Verdict {
            blocking: blocker.as_ref().and_then(|rules| rules.first()),
            observed: record["observed"]
                .as_array()
                .unwrap()
                .iter()
                .map(|seen| Observation {
                    rule_id: seen["ruleId"].as_str().unwrap().to_owned(),
                    text: seen["text"].as_str().unwrap().to_owned(),
                    index: units(&seen["index"]),
                })
                .collect(),
        };
        let target = LogTarget {
            bot_id: record["botId"].as_str().unwrap().to_owned(),
            dir: String::new(),
        };
        assert_eq!(
            observation_rows(
                &target,
                Tool::Mcp {
                    server: record["server"].as_str().unwrap(),
                    name: record["name"].as_str().unwrap(),
                },
                &verdict,
                &iso_time(record["ms"].as_u64().unwrap()),
            ),
            record["written"].as_str().unwrap()
        );
    }
    assert!(list("excerpts").len() > 15 && list("times").len() > 50 && list("records").len() > 1);
}

#[test]
fn drops_a_character_the_excerpt_window_would_split() {
    let face = "\u{1f600}";
    let text = format!("{}xpush{}y", face.repeat(60), face.repeat(60));
    assert_eq!(
        observation_excerpt(&text, 121),
        format!("{}xpush{}", face.repeat(39), face.repeat(38))
    );
    assert_eq!(
        observation_excerpt(&text, 122),
        format!("{}xpush{}", face.repeat(39), face.repeat(38))
    );
}
