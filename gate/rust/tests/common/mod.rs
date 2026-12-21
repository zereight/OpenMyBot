use serde_json::Value;

pub fn unpack(value: Value) -> Value {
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
