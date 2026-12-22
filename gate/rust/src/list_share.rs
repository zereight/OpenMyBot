use serde_json::{Map, Value, json};

use crate::json::{cut_at, is_js_space, stringify, utf16_len};
use crate::schema_fit::{ANNOTATIONS, PROTECTED_TOOLS, items_of, schema_bytes};

type Json = Map<String, Value>;

const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const SCHEMA_SLOTS: [&str; 11] = [
    "items",
    "additionalProperties",
    "additionalItems",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "unevaluatedProperties",
    "unevaluatedItems",
];
const SCHEMA_LISTS: [&str; 5] = ["anyOf", "oneOf", "allOf", "prefixItems", "items"];
const VALUE_KEYS: [&str; 5] = ["enum", "const", "default", "examples", "required"];
const SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const TOOL_DESCRIPTION_FLOOR: usize = 120;
const TOOL_DESCRIPTION_MIN: usize = 40;
const WHOLE: usize = usize::MAX;

fn only_key(node: &Json, key: &str) -> bool {
    node.len() == 1 && node.contains_key(key)
}

fn bare_any_of(node: &Value) -> Option<&Vec<Value>> {
    let node = node.as_object()?;
    node.get("anyOf")?
        .as_array()
        .filter(|_| only_key(node, "anyOf"))
}

fn is_null_branch(node: &Value) -> bool {
    node.as_object()
        .is_some_and(|node| only_key(node, "type") && node["type"] == "null")
}

fn is_json_text(node: &Value) -> bool {
    node.get("type").is_some_and(|kind| kind == "string")
        && node
            .get("contentMediaType")
            .is_some_and(|media| media == "application/json")
}

fn same_primitive(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(_) | Value::Object(_), _) => false,
        _ => a == b,
    }
}

fn tag_of<'a>(branch: &'a Json, key: &str) -> Option<&'a Value> {
    let property = branch
        .get("properties")?
        .as_object()?
        .get(key)?
        .as_object()?;
    match property.get("enum") {
        Some(Value::Array(choices)) if choices.len() == 1 => choices.first(),
        _ => property.get("const"),
    }
}

fn required_of(object: &Json) -> &[Value] {
    match object.get("required") {
        Some(Value::Array(required)) => required,
        _ => &[],
    }
}

fn merged_tagged_objects(branches: &[Value]) -> Option<Value> {
    if branches.len() < 2 {
        return None;
    }
    let objects: Vec<(&Json, &Json)> = branches
        .iter()
        .map(|branch| {
            let object = branch.as_object()?;
            let properties = object.get("properties")?.as_object()?;
            (object.get("type")? == "object").then_some((object, properties))
        })
        .collect::<Option<_>>()?;
    let (tag, tags) = objects[0].1.keys().find_map(|key| {
        let tags: Vec<&str> = objects
            .iter()
            .map(|(object, _)| tag_of(object, key)?.as_str())
            .collect::<Option<_>>()?;
        let distinct = tags
            .iter()
            .enumerate()
            .all(|(at, tag)| !tags[..at].contains(tag));
        distinct.then_some((key, tags))
    })?;
    let mut properties = Json::new();
    properties.insert(tag.clone(), json!({ "type": "string", "enum": tags }));
    for (_, declared) in &objects {
        for (name, property) in *declared {
            if name == tag {
                continue;
            }
            let Some(seen) = properties.get(name) else {
                properties.insert(name.clone(), property.clone());
                continue;
            };
            let options = match bare_any_of(seen) {
                Some(options) => options.clone(),
                None => vec![seen.clone()],
            };
            let wanted = stringify(property);
            if !options.iter().any(|option| stringify(option) == wanted) {
                let mut options = options;
                options.push(property.clone());
                properties.insert(name.clone(), json!({ "anyOf": options }));
            }
        }
    }
    let mut required = vec![Value::String(tag.clone())];
    required.extend(
        required_of(objects[0].0)
            .iter()
            .filter(|name| {
                name.as_str() != Some(tag)
                    && objects[1..].iter().all(|(object, _)| {
                        required_of(object)
                            .iter()
                            .any(|other| same_primitive(other, name))
                    })
            })
            .cloned(),
    );
    Some(json!({ "type": "object", "properties": properties, "required": required }))
}

fn compact(node: &Value, optional: bool) -> Value {
    let node = match node {
        Value::Array(items) => {
            return Value::Array(items.iter().map(|item| compact(item, false)).collect());
        }
        Value::Object(node) => node,
        other => return other.clone(),
    };
    let required: &[Value] = match node.get("required") {
        Some(Value::Array(required)) => required,
        _ => &[],
    };
    let mut result = Json::new();
    for (key, value) in node {
        if key == "additionalProperties" && *value == Value::Bool(true) {
            continue;
        }
        if (key == "maximum" && value.as_f64() == Some(SAFE_INTEGER))
            || (key == "minimum" && value.as_f64() == Some(-SAFE_INTEGER))
        {
            continue;
        }
        if key == "enum"
            && let Value::Array(choices) = value
            && choices.iter().any(|choice| !choice.is_string())
        {
            continue;
        }
        let kept = if VALUE_KEYS.contains(&key.as_str()) {
            value.clone()
        } else if key == "properties"
            && let Value::Object(properties) = value
        {
            Value::Object(
                properties
                    .iter()
                    .map(|(name, property)| {
                        let needed = required.iter().any(|key| key.as_str() == Some(name));
                        (name.clone(), compact(property, !needed))
                    })
                    .collect(),
            )
        } else {
            compact(value, false)
        };
        result.insert(key.clone(), kept);
    }
    if !result.get("anyOf").is_some_and(Value::is_array) {
        return Value::Object(result);
    }
    let Some(Value::Array(any_of)) = result.shift_remove("anyOf") else {
        return Value::Object(result);
    };
    let branches: Vec<Value> = any_of
        .into_iter()
        .flat_map(|branch| match bare_any_of(&branch) {
            Some(inner) => inner.clone(),
            None => vec![branch],
        })
        .filter(|branch| !(optional && is_null_branch(branch)))
        .collect();
    let kept: Vec<Value> =
        if branches.len() > 1 && branches.iter().any(|branch| !is_json_text(branch)) {
            branches
                .into_iter()
                .filter(|branch| !is_json_text(branch))
                .collect()
        } else {
            branches
        };
    let only = if kept.len() == 1 {
        Some(kept[0].clone())
    } else {
        merged_tagged_objects(&kept)
    };
    match only {
        Some(Value::Object(mut only)) => {
            only.extend(result);
            Value::Object(only)
        }
        _ => {
            result.insert("anyOf".into(), Value::Array(kept));
            Value::Object(result)
        }
    }
}

fn accepts_array(kind: Option<&Value>) -> bool {
    match kind {
        Some(Value::String(kind)) => kind == "array",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "array"),
        _ => false,
    }
}

fn each_subschema(node: &Json, child: &mut dyn FnMut(&Value) -> Value) -> Json {
    node.iter()
        .map(|(key, value)| {
            let key_name = key.as_str();
            let kept = match value {
                Value::Object(map) if SCHEMA_MAPS.contains(&key_name) => Value::Object(
                    map.iter()
                        .map(|(name, value)| (name.clone(), child(value)))
                        .collect(),
                ),
                Value::Array(list) if SCHEMA_LISTS.contains(&key_name) => {
                    Value::Array(list.iter().map(&mut *child).collect())
                }
                Value::Object(_) if SCHEMA_SLOTS.contains(&key_name) => child(value),
                other => other.clone(),
            };
            (key.clone(), kept)
        })
        .collect()
}

fn with_array_items(node: &Value, root: &Value) -> Value {
    let Value::Object(map) = node else {
        return node.clone();
    };
    let mut result = each_subschema(map, &mut |child| with_array_items(child, root));
    if accepts_array(map.get("type")) && !map.contains_key("items") {
        result.insert("items".into(), items_of(map, root));
    }
    Value::Object(result)
}

pub fn cut_text(text: &str, max: usize) -> Option<String> {
    if max == WHOLE || utf16_len(text) <= max {
        return Some(text.to_owned());
    }
    if max <= 1 {
        return None;
    }
    let mut end = None;
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= max {
            break;
        }
        if matches!(ch, '.' | '!' | '?') && text[index + 1..].starts_with(is_js_space) {
            end = Some(index + 1);
        }
        units += ch.len_utf16();
    }
    if let Some(end) = end {
        return Some(text[..end].to_owned());
    }
    let head = cut_at(text, max - 1);
    let words = match head.rfind(is_js_space) {
        Some(space) => head[..space].trim_end_matches(is_js_space),
        None => head,
    };
    (!words.is_empty()).then(|| format!("{words}…"))
}

fn with_schema_level(node: &Value, parameters: usize, annotations: bool) -> Value {
    let Value::Object(map) = node else {
        return node.clone();
    };
    let mut result = Json::new();
    for (key, value) in map {
        if key == "description"
            && let Value::String(text) = value
        {
            if let Some(kept) = cut_text(text, parameters) {
                result.insert(key.clone(), Value::String(kept));
            }
            continue;
        }
        if annotations && ANNOTATIONS.contains(&key.as_str()) {
            continue;
        }
        result.insert(key.clone(), value.clone());
    }
    Value::Object(each_subschema(&result, &mut |child| {
        with_schema_level(child, parameters, annotations)
    }))
}

fn collapsed_field(property: &Value, root: &Value) -> Value {
    let Value::Object(map) = property else {
        return property.clone();
    };
    if !map.contains_key("type") {
        return property.clone();
    }
    let holds_object = |key: &str| map.get(key).is_some_and(Value::is_object);
    let list_of_objects = map.get("items").is_some_and(|items| {
        items.is_object()
            && (items.get("properties").is_some_and(Value::is_object)
                || items
                    .get("additionalProperties")
                    .is_some_and(Value::is_object))
    });
    let nested = holds_object("properties")
        || holds_object("additionalProperties")
        || list_of_objects
        || ["anyOf", "oneOf", "allOf"]
            .iter()
            .any(|key| map.get(*key).is_some_and(Value::is_array));
    let array = accepts_array(map.get("type"));
    if !nested {
        let mut kept = map.clone();
        if array && !map.contains_key("items") {
            kept.insert("items".into(), items_of(map, root));
        }
        return Value::Object(kept);
    }
    let mut kept: Json = ["type", "enum"]
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), map.get(*key)?.clone())))
        .collect();
    if list_of_objects {
        kept.insert("items".into(), json!({ "type": "object" }));
    } else if array {
        kept.insert("items".into(), items_of(map, root));
    }
    Value::Object(kept)
}

fn with_top_level_fields(schema: &Value) -> Value {
    let Some(Value::Object(properties)) = schema.get("properties") else {
        return schema.clone();
    };
    let collapsed: Json = properties
        .iter()
        .map(|(name, property)| (name.clone(), collapsed_field(property, schema)))
        .collect();
    let mut kept = schema.clone();
    kept["properties"] = Value::Object(collapsed);
    kept
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptionLevel {
    pub parameters: usize,
    pub tools: usize,
    pub annotations: bool,
    pub top_level_only: bool,
}

const FULL_DESCRIPTIONS: DescriptionLevel = DescriptionLevel {
    parameters: WHOLE,
    tools: WHOLE,
    annotations: false,
    top_level_only: false,
};

fn name_of(tool: &Json) -> &str {
    tool.get("name").and_then(Value::as_str).unwrap_or("")
}

fn protected(tool: &Json) -> bool {
    PROTECTED_TOOLS.contains(&name_of(tool))
}

fn with_description_level(tools: &[Json], level: DescriptionLevel) -> Vec<Json> {
    tools
        .iter()
        .map(|tool| {
            let mut kept = tool.clone();
            if let Some(Value::String(text)) = tool.get("description") {
                kept["description"] =
                    Value::String(cut_text(text, level.tools).unwrap_or_default());
            }
            if let Some(schema) = tool.get("inputSchema") {
                let mut schema = if level.parameters == WHOLE && !level.annotations {
                    schema.clone()
                } else {
                    with_schema_level(schema, level.parameters, level.annotations)
                };
                if level.top_level_only && !protected(tool) {
                    schema = with_top_level_fields(&schema);
                }
                kept["inputSchema"] = schema;
            }
            kept
        })
        .collect()
}

fn with_compact_schemas(tools: &[Json]) -> Vec<Json> {
    tools
        .iter()
        .map(|tool| {
            let mut kept = tool.clone();
            if let Some(schema @ Value::Object(_)) = tool.get("inputSchema") {
                let schema = compact(schema, false);
                kept["inputSchema"] = with_array_items(&schema, &schema);
            }
            kept
        })
        .collect()
}

fn definition_bytes(tool: &Json) -> usize {
    let or = |key: &str, fallback: Value| match tool.get(key) {
        None | Some(Value::Null) => fallback,
        Some(value) => value.clone(),
    };
    let mut definition = Json::new();
    definition.insert("name".into(), tool.get("name").cloned().unwrap_or_default());
    definition.insert("description".into(), or("description", json!("")));
    definition.insert(
        "parameters".into(),
        or("inputSchema", json!({ "type": "object" })),
    );
    schema_bytes(&definition)
}

fn definition_list_bytes(tools: &[Json]) -> usize {
    tools.iter().map(definition_bytes).sum()
}

fn parameter_descriptions(node: &Value, longest: &mut usize) {
    let Value::Object(map) = node else { return };
    if let Some(Value::String(text)) = map.get("description") {
        *longest = (*longest).max(utf16_len(text));
    }
    for (key, value) in map {
        let key = key.as_str();
        match value {
            Value::Object(children) if SCHEMA_MAPS.contains(&key) => {
                for child in children.values() {
                    parameter_descriptions(child, longest);
                }
            }
            Value::Array(children) if SCHEMA_LISTS.contains(&key) => {
                for child in children {
                    parameter_descriptions(child, longest);
                }
            }
            _ if SCHEMA_SLOTS.contains(&key) => parameter_descriptions(value, longest),
            _ => {}
        }
    }
}

fn largest_fitting(mut low: usize, mut high: usize, fits: &dyn Fn(usize) -> bool) -> usize {
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

fn description_level_for(tools: &[Json], budget: usize) -> (DescriptionLevel, bool) {
    let bytes_at =
        |level: DescriptionLevel| definition_list_bytes(&with_description_level(tools, level));
    if bytes_at(FULL_DESCRIPTIONS) <= budget {
        return (FULL_DESCRIPTIONS, true);
    }
    let plain = DescriptionLevel {
        annotations: true,
        ..FULL_DESCRIPTIONS
    };
    if bytes_at(plain) <= budget {
        return (plain, true);
    }
    let bare = DescriptionLevel {
        parameters: 0,
        ..plain
    };
    if bytes_at(bare) <= budget {
        let mut longest = 0;
        for tool in tools {
            if let Some(schema) = tool.get("inputSchema") {
                parameter_descriptions(schema, &mut longest);
            }
        }
        let parameters = largest_fitting(0, longest, &|chars| {
            bytes_at(DescriptionLevel {
                parameters: chars,
                ..plain
            }) <= budget
        });
        return (
            DescriptionLevel {
                parameters,
                ..plain
            },
            true,
        );
    }
    let longest = tools
        .iter()
        .filter_map(|tool| tool.get("description")?.as_str())
        .map(utf16_len)
        .max()
        .unwrap_or(0);
    let shortest = |from: DescriptionLevel, floor: usize| DescriptionLevel {
        tools: largest_fitting(floor, floor.max(longest), &|max| {
            bytes_at(DescriptionLevel { tools: max, ..from }) <= budget
        }),
        ..from
    };
    for floor in [TOOL_DESCRIPTION_FLOOR, TOOL_DESCRIPTION_MIN] {
        if bytes_at(DescriptionLevel {
            tools: floor,
            ..bare
        }) <= budget
        {
            return (shortest(bare, floor), true);
        }
    }
    let floor = DescriptionLevel {
        tools: TOOL_DESCRIPTION_MIN,
        top_level_only: true,
        ..bare
    };
    if bytes_at(floor) > budget {
        return (floor, false);
    }
    (shortest(floor, TOOL_DESCRIPTION_MIN), true)
}

fn smallest(tool: &Json) -> Json {
    let mut kept = tool.clone();
    if let Some(Value::String(text)) = tool.get("description") {
        let mut previous = None;
        let first = text
            .char_indices()
            .find(|(_, ch)| {
                let ends = is_js_space(*ch) && matches!(previous, Some('.' | '!' | '?'));
                previous = Some(*ch);
                ends
            })
            .map_or(text.as_str(), |(index, _)| &text[..index]);
        kept["description"] =
            Value::String(cut_text(first, TOOL_DESCRIPTION_FLOOR).unwrap_or_default());
    }
    if let Some(schema) = tool.get("inputSchema") {
        kept["inputSchema"] = with_top_level_fields(schema);
    }
    kept
}

pub struct FittedToolList {
    pub tools: Vec<Value>,
    pub bytes: usize,
    pub fits: bool,
    pub left: Vec<String>,
}

pub fn is_tool(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|tool| tool.get("name").is_some_and(Value::is_string))
}

pub fn fit_tool_list_to_share(tools: &[Value], share: usize) -> FittedToolList {
    let tools: Vec<Json> = tools
        .iter()
        .filter_map(|tool| tool.as_object().cloned())
        .collect();
    let compacted = with_compact_schemas(&tools);
    let (level, fits) = description_level_for(&compacted, share);
    let mut fitted = with_description_level(&compacted, level);
    let mut left: Vec<String> = Vec::new();
    if !fits {
        let nested = with_description_level(
            &compacted,
            DescriptionLevel {
                top_level_only: false,
                ..level
            },
        );
        for (tool, nested) in fitted.iter_mut().zip(&nested) {
            if protected(tool) {
                *tool = smallest(nested);
            }
        }
        let mut bytes = definition_list_bytes(&fitted);
        let mut largest_first: Vec<(usize, &str)> = fitted
            .iter()
            .filter(|tool| !protected(tool))
            .map(|tool| (definition_bytes(tool), name_of(tool)))
            .collect();
        largest_first.sort_by(|a, b| b.0.cmp(&a.0));
        for (size, name) in largest_first {
            if bytes <= share {
                break;
            }
            bytes -= size;
            left.push(name.to_owned());
        }
        fitted.retain(|tool| !left.iter().any(|name| name == name_of(tool)));
    }
    FittedToolList {
        bytes: definition_list_bytes(&fitted),
        tools: fitted.into_iter().map(Value::Object).collect(),
        fits,
        left,
    }
}

pub fn unfit_note(fitted: &FittedToolList, share: usize) -> String {
    let over = if fitted.bytes > share {
        format!(
            "; still {} bytes over with only protected tools left",
            fitted.bytes - share
        )
    } else {
        String::new()
    };
    let left = Some(fitted.left.join(", "))
        .filter(|left| !left.is_empty())
        .unwrap_or_else(|| "none".to_owned());
    format!(
        "tool list is over its {share}-byte share of the session's tool budget at its shortest: left out {} tool(s), largest first ({left}){over}",
        fitted.left.len()
    )
}
