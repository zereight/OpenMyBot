use serde_json::{Map, Value};

use crate::json::{cut_at, stringify, utf16_len};

pub const LENIENT_SCHEMA_CHARS: usize = 64_000;
const MAX_PROBLEMS: usize = 8;
const MAX_DEPTH: usize = 64;
const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";
const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

const TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];
/// Assertions this checker does not judge: a schema that holds one is left to the server.
const UNJUDGED: [&str; 26] = [
    "not",
    "if",
    "then",
    "else",
    "contains",
    "minContains",
    "maxContains",
    "uniqueItems",
    "multipleOf",
    "minProperties",
    "maxProperties",
    "propertyNames",
    "dependencies",
    "dependentRequired",
    "dependentSchemas",
    "unevaluatedProperties",
    "unevaluatedItems",
    "prefixItems",
    "additionalItems",
    "$id",
    "$anchor",
    "$dynamicRef",
    "$dynamicAnchor",
    "$recursiveRef",
    "$recursiveAnchor",
    "$schema",
];
/// What a checker in front of the server must never refuse on: regular expressions and formats.
const DROPPED: [&str; 3] = ["pattern", "patternProperties", "format"];
const COMBINATORS: [&str; 3] = ["anyOf", "oneOf", "allOf"];
/// The keywords Ajv checks only for a value of one type, in the order it checks them.
const GROUPS: [(&str, &[&str]); 4] = [
    (
        "number",
        &["maximum", "minimum", "exclusiveMaximum", "exclusiveMinimum"],
    ),
    ("string", &["maxLength", "minLength"]),
    ("array", &["maxItems", "minItems", "items"]),
    (
        "object",
        &["required", "additionalProperties", "properties"],
    ),
];

fn is_schema(value: &Value) -> bool {
    value.is_object() || value.is_boolean()
}

fn length_limit(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|limit| limit >= 0.0 && limit.fract() == 0.0)
}

fn resolve<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    let mut at = root;
    for segment in pointer.strip_prefix('/')?.split('/') {
        let key = segment.replace("~1", "/").replace("~0", "~");
        at = match at {
            Value::Object(record) => record.get(&key)?,
            Value::Array(list) => list.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    is_schema(at).then_some(at)
}

/// Whether every keyword of this schema, and of each schema inside it, is one this checker reads as Ajv does.
fn judged(schema: &Value, root: &Value, depth: usize) -> bool {
    let record = match schema {
        Value::Bool(_) => return true,
        Value::Object(record) => record,
        _ => return false,
    };
    if depth > MAX_DEPTH {
        return false;
    }
    let all = |list: &Value, nonempty: bool| {
        list.as_array().is_some_and(|list| {
            (!nonempty || !list.is_empty())
                && list.iter().all(|child| judged(child, root, depth + 1))
        })
    };
    let each = |map: &Value| {
        map.as_object()
            .is_some_and(|map| map.values().all(|child| judged(child, root, depth + 1)))
    };
    for (key, value) in record {
        let fine = match key.as_str() {
            "$schema" => depth == 0,
            key if UNJUDGED.contains(&key) => false,
            key if DROPPED.contains(&key) => true,
            "$ref" => value
                .as_str()
                .is_some_and(|reference| resolve(root, reference).is_some()),
            "type" => match value {
                Value::String(name) => TYPES.contains(&name.as_str()),
                Value::Array(names) => {
                    !names.is_empty()
                        && names
                            .iter()
                            .all(|name| name.as_str().is_some_and(|name| TYPES.contains(&name)))
                        && names
                            .iter()
                            .enumerate()
                            .all(|(at, name)| !names[..at].contains(name))
                }
                _ => false,
            },
            "nullable" => value.is_boolean(),
            "required" => value.as_array().is_some_and(|names| {
                names.iter().all(Value::is_string)
                    && names
                        .iter()
                        .enumerate()
                        .all(|(at, name)| !names[..at].contains(name))
            }),
            "enum" => value.is_array(),
            "const" | "default" | "examples" => true,
            "title" | "description" | "$comment" => value.is_string(),
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => value.is_number(),
            "minLength" | "maxLength" | "minItems" | "maxItems" => length_limit(value),
            "properties" | "$defs" | "definitions" => each(value),
            "items" | "additionalProperties" => is_schema(value) && judged(value, root, depth + 1),
            "anyOf" | "oneOf" | "allOf" => all(value, true),
            _ => true,
        };
        if !fine {
            return false;
        }
    }
    true
}

fn type_matches(name: &str, data: &Value) -> bool {
    match name {
        "object" => data.is_object(),
        "array" => data.is_array(),
        "string" => data.is_string(),
        "boolean" => data.is_boolean(),
        "null" => data.is_null(),
        "number" => data.is_number(),
        "integer" => data.as_f64().is_some_and(|number| number.fract() == 0.0),
        _ => false,
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        _ => a == b,
    }
}

struct Check<'a> {
    root: &'a Value,
    problems: Vec<String>,
    walking: Vec<(*const Value, *const Value)>,
}

impl<'a> Check<'a> {
    fn report(&mut self, path: &[String], message: &str) {
        let line = if path.is_empty() {
            message.to_owned()
        } else {
            format!("{}: {message}", path.join("."))
        };
        self.problems.push(line);
    }

    /// Whether `data` fits, with each misfit reported in the order Ajv reports them under `allErrors`.
    fn fits(&mut self, schema: &'a Value, data: &Value, path: &mut Vec<String>) -> bool {
        let record = match schema {
            Value::Bool(true) => return true,
            Value::Object(record) => record,
            _ => {
                self.report(path, "boolean schema is false");
                return false;
            }
        };
        let here = (schema as *const Value, data as *const Value);
        if self.walking.contains(&here) || self.walking.len() > 512 {
            return true;
        }
        self.walking.push(here);
        let fits = self.keywords(record, data, path);
        self.walking.pop();
        fits
    }

    fn keywords(
        &mut self,
        schema: &'a Map<String, Value>,
        data: &Value,
        path: &mut Vec<String>,
    ) -> bool {
        let before = self.problems.len();
        if let Some(target) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| resolve(self.root, reference))
        {
            self.fits(target, data, path);
        }
        let opened = schema.contains_key("patternProperties")
            || COMBINATORS.iter().any(|key| schema.contains_key(*key));
        let nullable = schema.get("nullable") == Some(&Value::Bool(true)) && data.is_null();
        let typed = match schema.get("type") {
            Some(Value::String(name)) => nullable || type_matches(name, data),
            Some(Value::Array(names)) => {
                nullable
                    || names
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|name| type_matches(name, data))
            }
            _ => true,
        };
        let mistyped = (!typed).then(|| {
            let names = match &schema["type"] {
                Value::Array(names) => names
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(","),
                name => name.as_str().unwrap_or("").to_owned(),
            };
            format!("must be {names}")
        });
        // Ajv reports a wrong type where it checks that type's own keywords, when the schema has any; else first.
        let own_group = schema
            .get("type")
            .and_then(Value::as_str)
            .and_then(|name| GROUPS.iter().find(|(group, _)| *group == name))
            .filter(|(group, keys)| {
                keys.iter().any(|key| {
                    schema.contains_key(*key)
                        && !(opened
                            && *group == "object"
                            && *key == "additionalProperties"
                            && schema[*key] == Value::Bool(false)
                            && !keys
                                .iter()
                                .any(|other| *other != *key && schema.contains_key(*other)))
                })
            })
            .map(|(group, _)| *group);
        if let Some(message) = mistyped.as_deref().filter(|_| own_group.is_none()) {
            self.report(path, message);
        }
        if let Some(constant) = schema.get("const")
            && !same(constant, data)
        {
            self.report(path, "must be equal to constant");
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
            && !allowed.iter().any(|allowed| same(allowed, data))
        {
            let listed = stringify(allowed);
            self.report(
                path,
                &format!(
                    "must be equal to one of the allowed values: {}",
                    cut_at(&listed, 200)
                ),
            );
        }
        if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
            let mark = self.problems.len();
            let mut any = false;
            for branch in branches {
                any |= self.fits(branch, data, path);
            }
            if any {
                self.problems.truncate(mark);
            } else {
                self.report(path, "must match a schema in anyOf");
            }
        }
        if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
            let mark = self.problems.len();
            let mut matched = 0;
            for branch in branches {
                if self.fits(branch, data, path) {
                    matched += 1;
                }
                if matched == 2 {
                    break;
                }
            }
            if matched == 1 {
                self.problems.truncate(mark);
            } else {
                self.report(path, "must match exactly one schema in oneOf");
            }
        }
        if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
            for branch in branches {
                self.fits(branch, data, path);
            }
        }
        for (group, _) in GROUPS {
            if type_matches(group, data) {
                self.group(group, schema, data, path, opened);
            } else if own_group == Some(group)
                && let Some(message) = mistyped.as_deref()
            {
                self.report(path, message);
            }
        }
        self.problems.len() == before
    }

    fn group(
        &mut self,
        group: &str,
        schema: &'a Map<String, Value>,
        data: &Value,
        path: &mut Vec<String>,
        opened: bool,
    ) {
        match (group, data) {
            ("number", Value::Number(number)) => {
                let number = number.as_f64().unwrap_or(f64::NAN);
                for (key, sign, refused) in [
                    (
                        "maximum",
                        "<=",
                        (|n, limit| n > limit) as fn(f64, f64) -> bool,
                    ),
                    ("minimum", ">=", |n, limit| n < limit),
                    ("exclusiveMaximum", "<", |n, limit| n >= limit),
                    ("exclusiveMinimum", ">", |n, limit| n <= limit),
                ] {
                    if let Some(limit) = schema.get(key)
                        && refused(number, limit.as_f64().unwrap_or(f64::NAN))
                    {
                        self.report(path, &format!("must be {sign} {}", stringify(limit)));
                    }
                }
            }
            ("string", Value::String(text)) => {
                let length = text.chars().count() as f64;
                for (key, word, refused) in [
                    (
                        "maxLength",
                        "more",
                        (|n, limit| n > limit) as fn(f64, f64) -> bool,
                    ),
                    ("minLength", "fewer", |n, limit| n < limit),
                ] {
                    if let Some(limit) = schema.get(key)
                        && refused(length, limit.as_f64().unwrap_or(f64::NAN))
                    {
                        self.report(
                            path,
                            &format!("must NOT have {word} than {} characters", stringify(limit)),
                        );
                    }
                }
            }
            ("array", Value::Array(list)) => {
                let length = list.len() as f64;
                for (key, word, refused) in [
                    (
                        "maxItems",
                        "more",
                        (|n, limit| n > limit) as fn(f64, f64) -> bool,
                    ),
                    ("minItems", "fewer", |n, limit| n < limit),
                ] {
                    if let Some(limit) = schema.get(key)
                        && refused(length, limit.as_f64().unwrap_or(f64::NAN))
                    {
                        self.report(
                            path,
                            &format!("must NOT have {word} than {} items", stringify(limit)),
                        );
                    }
                }
                if let Some(items) = schema.get("items") {
                    for (at, item) in list.iter().enumerate() {
                        path.push(at.to_string());
                        self.fits(items, item, path);
                        path.pop();
                    }
                }
            }
            ("object", Value::Object(fields)) => {
                for name in schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !fields.contains_key(name) {
                        self.report(path, &format!("must have required property '{name}'"));
                    }
                }
                let properties = schema.get("properties").and_then(Value::as_object);
                let segment = |name: &str| name.replace('~', "~0").replace('/', "~1");
                match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) if opened => {}
                    None | Some(Value::Bool(true)) => {}
                    Some(extra) => {
                        for (name, value) in fields {
                            if properties.is_some_and(|properties| properties.contains_key(name)) {
                                continue;
                            }
                            if extra == &Value::Bool(false) {
                                self.report(
                                    path,
                                    &format!("must NOT have additional properties ({name})"),
                                );
                            } else {
                                path.push(segment(name));
                                self.fits(extra, value, path);
                                path.pop();
                            }
                        }
                    }
                }
                for (name, property) in properties.into_iter().flatten() {
                    if let Some(value) = fields.get(name) {
                        path.push(segment(name));
                        self.fits(property, value, path);
                        path.pop();
                    }
                }
            }
            _ => {}
        }
    }
}

/// What is wrong with a call's arguments by the tool's own schema, in Ajv's words; `None` when they fit, or when the
/// schema holds something this checker does not judge, which is then the server's to answer.
pub fn argument_problems(schema: Option<&Value>, arguments: &Value) -> Option<Vec<String>> {
    let schema = schema.filter(|schema| schema.is_object())?;
    if utf16_len(&stringify(schema)) > LENIENT_SCHEMA_CHARS {
        return None;
    }
    if schema
        .get("$schema")
        .is_some_and(|dialect| dialect != DRAFT_07 && dialect != DRAFT_2020_12)
    {
        return None;
    }
    if !judged(schema, schema, 0) {
        return None;
    }
    let mut check = Check {
        root: schema,
        problems: Vec::new(),
        walking: Vec::new(),
    };
    if check.fits(schema, arguments, &mut Vec::new()) {
        return None;
    }
    let mut unique: Vec<String> = Vec::new();
    for problem in check.problems {
        if !unique.contains(&problem) {
            unique.push(problem);
        }
    }
    unique.truncate(MAX_PROBLEMS);
    Some(unique)
}
