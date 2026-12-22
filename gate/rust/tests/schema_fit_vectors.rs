use omb_gate::schema_fit::{fit_tool_list, profile};
use serde_json::json;

mod common;
use common::unpack;

#[test]
fn fits_the_shared_tool_lists_as_mcp_tool_schema_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/mcp-tool-schema.vectors.json"
    );
    let vectors = unpack(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap());
    let lists = vectors["lists"].as_array().unwrap();
    let mut wrong: Vec<String> = Vec::new();
    let mut logged = 0;
    for (at, list) in lists.iter().enumerate() {
        let profile = profile(list["profile"].as_str().unwrap()).unwrap();
        let mut log = Vec::new();
        let fitted = fit_tool_list(
            list["tools"].as_array().unwrap().clone(),
            profile,
            &mut |line| log.push(line),
        );
        logged += log.len();
        if json!(log) != list["log"] {
            wrong.push(format!(
                "list {at}: logged {}\n  want {}",
                json!(log),
                list["log"]
            ));
        }
        let wanted = list["fitted"].as_array().unwrap();
        if fitted.len() != wanted.len() {
            wrong.push(format!(
                "list {at}: {} tools, want {}",
                fitted.len(),
                wanted.len()
            ));
        }
        for (tool, want) in fitted.iter().zip(wanted) {
            if serde_json::to_string(tool).unwrap() != serde_json::to_string(want).unwrap() {
                wrong.push(format!("list {at}:\n  gave {tool}\n  want {want}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(
        lists.len() > 15 && logged > 15,
        "only {} lists and {logged} log lines were read",
        lists.len()
    );
}
