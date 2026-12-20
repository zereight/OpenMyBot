use std::collections::VecDeque;

use serde_json::{Map, Value, json};

use crate::json::{stringify, utf16_len};
use crate::trim::{HeldResult, QUERY_TOOL_NAME, TrimInput, trim_result_text};

const MAX_KEYS: usize = 12;
const DEFAULT_MAX_BYTES: usize = 64 * 1024 * 1024;

pub fn query_tool() -> Value {
    json!({
        "name": QUERY_TOOL_NAME,
        "description": concat!(
            "Fetch exactly the part you need of a tool result that was too big to show in full. ",
            "The shaped result names its handle (\"r3\") and its shape; pass that handle and a JMESPath query that selects only ",
            "the fields and rows you need, e.g. items[?price < `200`].{name: name, price: price} | [0:30], length(items), ",
            "sort_by(items, &price)[0:5].name, or items[?contains(name, `pizza`)].id. Big answers are cut too, so narrow ",
            "the query rather than asking for everything. Read-only: it never calls the original tool again."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "result": { "type": "string", "description": "The handle named in the shaped result, such as \"r3\"." },
                "query": { "type": "string", "description": "A JMESPath expression over the whole held result." }
            },
            "required": ["result", "query"],
            "additionalProperties": false
        },
        "annotations": { "title": "Query a held result", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    })
}

fn key_list(map: &Map<String, Value>) -> String {
    if map.is_empty() {
        return "{}".into();
    }
    let shown: Vec<&str> = map.keys().take(MAX_KEYS).map(String::as_str).collect();
    format!(
        "{{{}{}}}",
        shown.join(", "),
        if map.len() > MAX_KEYS { ", …" } else { "" }
    )
}

fn first_item(items: &[Value]) -> Option<&Map<String, Value>> {
    items
        .iter()
        .find(|item| !item.is_null())
        .and_then(Value::as_object)
}

fn item_keys(items: &[Value]) -> String {
    first_item(items).map(key_list).unwrap_or_default()
}

pub fn describe_shape(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("{} items{}", items.len(), item_keys(items)),
        Value::Object(map) => {
            let head = format!("object{}", key_list(map));
            let parts: Vec<String> = map
                .iter()
                .filter_map(|(key, value)| {
                    value
                        .as_array()
                        .map(|items| format!("{key}: {} items{}", items.len(), item_keys(items)))
                })
                .collect();
            if parts.is_empty() {
                head
            } else {
                format!("{head}; {}", parts.join("; "))
            }
        }
        Value::Null => "null".into(),
        Value::String(_) => "string".into(),
        Value::Number(_) => "number".into(),
        Value::Bool(_) => "boolean".into(),
    }
}

fn identifier(key: &str) -> String {
    let mut chars = key.chars();
    let plain = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    if plain {
        key.to_owned()
    } else {
        stringify(key)
    }
}

fn pick(items: &[Value], prefix: &str) -> String {
    let fields: Vec<String> = first_item(items)
        .map(|first| {
            first
                .keys()
                .take(2)
                .map(|key| format!("{0}: {0}", identifier(key)))
                .collect()
        })
        .unwrap_or_default();
    if fields.is_empty() {
        format!("{prefix}[0:20]")
    } else {
        format!("{prefix}[0:20].{{{}}}", fields.join(", "))
    }
}

pub fn example_query(value: &Value) -> String {
    match value {
        Value::Array(items) => pick(items, ""),
        Value::Object(map) => match map.iter().find(|(_, value)| value.is_array()) {
            Some((key, Value::Array(items))) => pick(items, &identifier(key)),
            _ => "keys(@)".into(),
        },
        _ => "@".into(),
    }
}

struct Held {
    handle: String,
    text: String,
    shape: String,
    example: String,
}

pub struct ResultStore {
    entries: VecDeque<Held>,
    max_bytes: usize,
    next: usize,
    bytes: usize,
}

impl Default for ResultStore {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_MAX_BYTES)
    }
}

impl ResultStore {
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_bytes,
            next: 1,
            bytes: 0,
        }
    }

    pub fn put(&mut self, text: String, value: &Value) -> HeldResult {
        let handle = format!("r{}", self.next);
        self.next += 1;
        let shape = describe_shape(value);
        let example = example_query(value);
        self.bytes += text.len();
        self.entries.push_back(Held {
            handle: handle.clone(),
            text,
            shape: shape.clone(),
            example: example.clone(),
        });
        while self.bytes > self.max_bytes && self.entries.len() > 1 {
            if let Some(oldest) = self.entries.pop_front() {
                self.bytes -= oldest.text.len();
            }
        }
        HeldResult {
            handle,
            shape,
            example,
            queried: false,
        }
    }

    fn get(&self, handle: &str) -> Option<&Held> {
        self.entries.iter().find(|held| held.handle == handle)
    }
}

fn text_result(body: String, is_error: bool) -> Value {
    let mut result = json!({ "content": [{ "type": "text", "text": body }] });
    if is_error {
        result["isError"] = Value::Bool(true);
    }
    result
}

fn bounded(body: String, budget: usize, held: Option<&HeldResult>) -> String {
    match trim_result_text(TrimInput {
        text: &body,
        budget: budget as f64,
        spill_path: None,
        spill_hint: false,
        held,
        parsed: None,
    }) {
        Some(trimmed) => trimmed.text,
        None => body,
    }
}

pub fn answer_query(store: &ResultStore, args: Option<&Value>, budget: usize) -> Value {
    let fail = |body: String| text_result(bounded(body, budget, None), true);
    let named = args
        .and_then(Value::as_object)
        .and_then(|args| Some((args.get("result")?.as_str()?, args.get("query")?.as_str()?)));
    let Some((handle, query)) = named.filter(|(_, query)| !query.trim().is_empty()) else {
        return fail(format!(
            "{QUERY_TOOL_NAME} needs {{\"result\": \"<handle from the shaped result>\", \"query\": \"<JMESPath>\"}}."
        ));
    };
    let Some(held) = store.get(handle) else {
        return fail(format!(
            "Result \"{handle}\" is no longer held; call the original tool again and query the new handle it gives you."
        ));
    };
    let selected = jmespath::compile(query).and_then(|expression| {
        expression.search(jmespath::Variable::from_json(&held.text).map_err(|reason| {
            jmespath::JmespathError::new(query, 0, jmespath::ErrorReason::Parse(reason))
        })?)
    });
    let selected = match selected {
        Ok(selected) => selected,
        Err(error) => {
            return fail(format!(
                "Invalid JMESPath query ({error}). The held result \"{handle}\" is {}. Examples: {}; length(@).",
                held.shape, held.example
            ));
        }
    };
    let body = stringify(&*selected);
    if utf16_len(&body) <= budget {
        return text_result(body, false);
    }
    let queried = HeldResult {
        handle: handle.to_owned(),
        shape: held.shape.clone(),
        example: held.example.clone(),
        queried: true,
    };
    text_result(bounded(body, budget, Some(&queried)), false)
}
