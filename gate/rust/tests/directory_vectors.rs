use omb_gate::directory::{
    CALL_TOOL, Called, DESCRIBE_TOOL, SEARCH_TOOL, ToolDirectory, input_signature, schema_text,
    searches_catalog, terms, tool_area,
};
use serde_json::{Value, json};

fn unpack(value: Value) -> Value {
    match value {
        Value::Array(list) => Value::Array(list.into_iter().map(unpack).collect()),
        Value::Object(mut map) => match map.remove("$runs") {
            Some(Value::Array(runs)) => Value::String(
                runs.iter()
                    .map(|run| match run {
                        Value::String(text) => text.clone(),
                        run => run[0]
                            .as_str()
                            .unwrap()
                            .repeat(run[1].as_u64().unwrap() as usize),
                    })
                    .collect(),
            ),
            _ => Value::Object(
                map.into_iter()
                    .map(|(key, child)| (key, unpack(child)))
                    .collect(),
            ),
        },
        other => other,
    }
}

fn answered(directory: &ToolDirectory, tool: &str, args: Option<&Value>) -> Value {
    match tool {
        SEARCH_TOOL => directory.search(args),
        DESCRIBE_TOOL => directory.describe(args),
        CALL_TOOL => match directory.call(args) {
            Called::Run { name, arguments } => json!({ "name": name, "arguments": arguments }),
            Called::Answer(answer) => json!({ "answer": answer }),
        },
        other => panic!("{other} is not a directory tool"),
    }
}

#[test]
fn searches_the_shared_catalogs_as_mcp_directory_ts_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/mcp-directory.vectors.json"
    );
    let vectors = unpack(serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap());
    let list = |key: &str| vectors[key].as_array().unwrap();
    let mut wrong: Vec<String> = Vec::new();
    let mut checked = 0;
    let mut check = |what: String, gave: Value, want: &Value| {
        checked += 1;
        if gave != *want {
            wrong.push(format!("{what}\n  gave {gave}\n  want {want}"));
        }
    };
    for vector in list("terms") {
        let text = vector["text"].as_str().unwrap();
        check(
            format!("terms of {text:?}"),
            json!(terms(text)),
            &vector["terms"],
        );
    }
    for vector in list("areas") {
        let name = vector["name"].as_str().unwrap();
        check(
            format!("area of {name:?}"),
            json!(tool_area(name)),
            &vector["area"],
        );
    }
    for vector in list("signatures") {
        let schema = vector.get("schema");
        check(
            format!("signature of {}", vector["schema"]),
            json!(input_signature(schema)),
            &vector["signature"],
        );
    }
    for vector in list("schemaTexts") {
        let schema = vector.get("schema");
        check(
            format!("schema text of {}", vector["schema"]),
            json!(schema_text(schema)),
            &vector["text"],
        );
    }
    for (at, catalog) in list("catalogs").iter().enumerate() {
        let tools = catalog["tools"].as_array().unwrap();
        check(
            format!("catalog {at}: searches"),
            json!(searches_catalog(tools)),
            &catalog["searches"],
        );
        let directory = ToolDirectory::new(tools.clone());
        let kept: Vec<&Value> = directory.tools().iter().map(|tool| &tool["name"]).collect();
        check(format!("catalog {at}: kept"), json!(kept), &catalog["kept"]);
        if let Some(listed) = catalog.get("listed") {
            check(
                format!("catalog {at}: listed"),
                json!(directory.listed("srv")),
                listed,
            );
        }
        for asked in catalog["asked"].as_array().unwrap() {
            let tool = asked["tool"].as_str().unwrap();
            check(
                format!("catalog {at}: {tool}({})", asked["arguments"]),
                answered(&directory, tool, asked.get("arguments")),
                &asked["answer"],
            );
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(checked > 200, "only {checked} vectors were read");
}

#[test]
fn reads_a_tool_in_the_key_order_json_parse_gives_it() {
    let tool: Value = serde_json::from_str(
        r#"{"name":"numbered","inputSchema":{"type":"object","properties":{"b":{"type":"string"},"10":{"type":"string"},"9":{"type":"number"},"01":{}},"1":"one"}}"#,
    )
    .unwrap();
    let directory = ToolDirectory::new(vec![tool]);
    assert_eq!(
        directory.describe(Some(&json!({ "name": "numbered" })))["content"][0]["text"],
        r#"{"name":"numbered","description":"","inputSchema":{"1":"one","type":"object","properties":{"9":{"type":"number"},"10":{"type":"string"},"b":{"type":"string"},"01":{}}}}"#
    );
}
