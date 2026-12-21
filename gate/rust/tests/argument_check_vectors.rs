use omb_gate::argument_check::argument_problems;
use serde_json::Value;

#[test]
fn checks_arguments_as_the_lenient_ajv_check_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/mcp-argument-check.vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut wrong = Vec::new();
    let (mut checked, mut left) = (0, 0);
    for entry in vectors.as_array().unwrap() {
        for check in entry["checks"].as_array().unwrap() {
            let gave = argument_problems(Some(&entry["schema"]), &check["args"]);
            let want: Option<Vec<String>> =
                serde_json::from_value(check["problems"].clone()).unwrap();
            if entry["judged"] == false {
                left += 1;
                if gave.is_some() {
                    wrong.push(format!(
                        "{} with {} is not this checker's to judge, gave {gave:?}",
                        cut(&entry["schema"]),
                        check["args"]
                    ));
                }
                continue;
            }
            checked += 1;
            if gave != want {
                wrong.push(format!(
                    "{} with {}\n  gave {gave:?}\n  want {want:?}",
                    cut(&entry["schema"]),
                    check["args"]
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} differ:\n{}",
        wrong.len(),
        checked + left,
        wrong.join("\n")
    );
    assert!(
        checked > 80 && left > 5,
        "{checked} checked, {left} left to the server"
    );
}

fn cut(schema: &Value) -> String {
    schema.to_string().chars().take(160).collect()
}
