use std::fs;

use omb_gate::list_front::{ListFront, Out, secret_values};
use serde_json::{Value, json};

#[test]
fn answers_the_shared_vectors_as_mcp_list_front_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/mcp-list-front.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let start = vectors["now"].as_u64().unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    for (index, case) in cases.iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let dir =
            std::env::temp_dir().join(format!("omb-list-vectors-{}-{index}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let folder = dir.join("bot");
        let file = folder.join(vectors["file"].as_str().unwrap());
        let others = case["others"].as_array().unwrap();
        if !case["savedText"].is_null() || !others.is_empty() {
            fs::create_dir_all(&folder).unwrap();
        }
        if let Some(text) = case["savedText"].as_str() {
            fs::write(&file, text).unwrap();
        }
        for other in others {
            fs::write(folder.join(other.as_str().unwrap()), "{}").unwrap();
        }
        let secrets = case["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|secret| secret.as_str().unwrap().to_owned())
            .collect();
        let mut now = start;
        let mut front = ListFront::new(
            Some(file.clone()),
            "This tool server",
            secrets,
            case["waitMs"].as_f64().unwrap(),
            now,
        );
        let steps = case["steps"].as_array().unwrap();
        for (at, (step, expected)) in steps
            .iter()
            .zip(case["outputs"].as_array().unwrap())
            .enumerate()
        {
            let outs = if let Some(line) = step["client"].as_str() {
                front.from_client(line, now)
            } else if let Some(line) = step["server"].as_str() {
                front.from_server(line, now)
            } else if let Some(advance) = step["advance"].as_u64() {
                now += advance;
                front.tick(now)
            } else {
                front.ended()
            };
            let outs: Vec<Value> = outs
                .into_iter()
                .map(|out| match out {
                    Out::Client(line) => json!(["client", line]),
                    Out::Server(line) => json!(["server", line]),
                    Out::Listed => json!(["listed"]),
                })
                .collect();
            assert_eq!(&Value::Array(outs), expected, "{name}: step {at} {step}");
        }
        let record = fs::read_to_string(&file)
            .ok()
            .map_or(Value::Null, |text| serde_json::from_str(&text).unwrap());
        assert_eq!(record, case["record"], "{name}: the record left on disk");
        let mut left: Vec<String> = fs::read_dir(&folder)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        left.sort();
        assert_eq!(json!(left), case["left"], "{name}: the files left");
        let _ = fs::remove_dir_all(&dir);
    }
    assert!(cases.len() > 30, "only {} cases were read", cases.len());

    for one in vectors["secrets"].as_array().unwrap() {
        let env = one["env"].as_object().unwrap();
        let found = secret_values(
            env.iter()
                .map(|(name, value)| (name.as_str(), value.as_str().unwrap())),
        );
        assert_eq!(json!(found), one["values"], "secrets of {}", one["env"]);
    }
}
