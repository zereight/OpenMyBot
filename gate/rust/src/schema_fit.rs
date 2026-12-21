use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::{Map, Value, json};

use crate::json::{cut_at, is_js_space, stringify, utf16_len};

type Json = Map<String, Value>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProfileId {
    Moonshot,
    Gemini,
}

#[derive(Debug)]
pub struct Profile {
    pub id: ProfileId,
    pub provider: &'static str,
    pub max_schema_bytes: usize,
    pub max_depth: usize,
    pub measure_inlined: bool,
    pub max_list_bytes: Option<usize>,
}

const MOONSHOT: Profile = Profile {
    id: ProfileId::Moonshot,
    provider: "Kimi",
    max_schema_bytes: 12_000,
    max_depth: 30,
    measure_inlined: true,
    max_list_bytes: None,
};
const GEMINI: Profile = Profile {
    id: ProfileId::Gemini,
    provider: "Gemini",
    max_schema_bytes: 2_000,
    max_depth: 20,
    measure_inlined: false,
    max_list_bytes: Some(56_000),
};

pub fn profile(id: &str) -> Option<&'static Profile> {
    match id {
        "moonshot" => Some(&MOONSHOT),
        "gemini" => Some(&GEMINI),
        _ => None,
    }
}

pub const PROTECTED_TOOLS: [&str; 11] = [
    "coordinate_bots",
    "request_credential",
    "start_thread",
    "show_html",
    "trigger",
    "memory_update",
    "skill_manage",
    "attach_file",
    "COMPOSIO_SEARCH_TOOLS",
    "COMPOSIO_MULTI_EXECUTE_TOOL",
    "COMPOSIO_MANAGE_CONNECTIONS",
];

const MAP_SLOTS: [&str; 6] = [
    "properties",
    "patternProperties",
    "dependencies",
    "dependentSchemas",
    "$defs",
    "definitions",
];
const NESTED_SLOTS: [&str; 8] = [
    "additionalProperties",
    "items",
    "additionalItems",
    "contains",
    "propertyNames",
    "contentSchema",
    "unevaluatedProperties",
    "unevaluatedItems",
];
const NESTED_LISTS: [&str; 2] = ["prefixItems", "items"];
const ALTERNATIVE_LISTS: [&str; 3] = ["anyOf", "oneOf", "allOf"];
const ALTERNATIVES: [&str; 4] = ["not", "if", "then", "else"];
const ROOT_COMBINATORS: [&str; 4] = ["anyOf", "oneOf", "allOf", "not"];
pub const ANNOTATIONS: [&str; 9] = [
    "examples",
    "example",
    "$comment",
    "title",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$schema",
    "$id",
];
const JSON_TYPES: [&str; 7] = [
    "string", "number", "integer", "boolean", "object", "array", "null",
];
const OBJECT_PROTOTYPE_KEYS: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];
const INLINE_NODE_BUDGET: usize = 200_000;
const INLINE_DEPTH: usize = 1_000;
const ITEM_HOPS: usize = 8;
const ITEM_TYPE_VISITS: usize = 4_096;

pub fn schema_bytes<T: Serialize + ?Sized>(value: &T) -> usize {
    let text = stringify(value);
    text.len()
        + text
            .chars()
            .map(|ch| match ch {
                '<' | '>' | '&' => 5,
                '\u{2028}' | '\u{2029}' => 3,
                _ => 0,
            })
            .sum::<usize>()
}

fn walk(node: &Value, depth: usize, visit: &mut dyn FnMut(&Json, usize)) {
    let Value::Object(map) = node else { return };
    visit(map, depth);
    for slot in MAP_SLOTS {
        if let Some(Value::Object(children)) = map.get(slot) {
            for child in children.values() {
                walk(child, depth + 1, visit);
            }
        }
    }
    for slot in NESTED_SLOTS {
        if let Some(child) = map.get(slot) {
            walk(child, depth + 1, visit);
        }
    }
    for slot in NESTED_LISTS {
        if let Some(Value::Array(items)) = map.get(slot) {
            for item in items {
                walk(item, depth + 1, visit);
            }
        }
    }
    for slot in ALTERNATIVE_LISTS {
        if let Some(Value::Array(items)) = map.get(slot) {
            for item in items {
                walk(item, depth, visit);
            }
        }
    }
    for slot in ALTERNATIVES {
        if let Some(child) = map.get(slot) {
            walk(child, depth, visit);
        }
    }
}

fn walk_mut(node: &mut Value, depth: usize, visit: &mut dyn FnMut(&mut Json, usize)) {
    let Value::Object(map) = node else { return };
    visit(map, depth);
    for slot in MAP_SLOTS {
        if let Some(Value::Object(children)) = map.get_mut(slot) {
            for child in children.values_mut() {
                walk_mut(child, depth + 1, visit);
            }
        }
    }
    for slot in NESTED_SLOTS {
        if let Some(child) = map.get_mut(slot) {
            walk_mut(child, depth + 1, visit);
        }
    }
    for slot in NESTED_LISTS {
        if let Some(Value::Array(items)) = map.get_mut(slot) {
            for item in items {
                walk_mut(item, depth + 1, visit);
            }
        }
    }
    for slot in ALTERNATIVE_LISTS {
        if let Some(Value::Array(items)) = map.get_mut(slot) {
            for item in items {
                walk_mut(item, depth, visit);
            }
        }
    }
    for slot in ALTERNATIVES {
        if let Some(child) = map.get_mut(slot) {
            walk_mut(child, depth, visit);
        }
    }
}

#[derive(Clone)]
enum Seg {
    Key(String),
    Index(usize),
}

fn at<'a>(root: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    path.iter().try_fold(root, |node, seg| match seg {
        Seg::Key(key) => node.as_object()?.get(key),
        Seg::Index(index) => node.as_array()?.get(*index),
    })
}

fn at_mut<'a>(root: &'a mut Value, path: &[Seg]) -> Option<&'a mut Value> {
    path.iter().try_fold(root, |node, seg| match seg {
        Seg::Key(key) => node.as_object_mut()?.get_mut(key),
        Seg::Index(index) => node.as_array_mut()?.get_mut(*index),
    })
}

fn children(node: &Json) -> Vec<(Vec<Seg>, usize)> {
    let key = |slot: &str| Seg::Key(slot.to_owned());
    let mut out = Vec::new();
    for slot in MAP_SLOTS {
        if let Some(Value::Object(map)) = node.get(slot) {
            out.extend(
                map.keys()
                    .map(|name| (vec![key(slot), Seg::Key(name.clone())], 1)),
            );
        }
    }
    for slot in NESTED_SLOTS {
        if node.get(slot).is_some_and(Value::is_object) {
            out.push((vec![key(slot)], 1));
        }
    }
    for slot in NESTED_LISTS {
        if let Some(Value::Array(items)) = node.get(slot) {
            out.extend((0..items.len()).map(|index| (vec![key(slot), Seg::Index(index)], 1)));
        }
    }
    for slot in ALTERNATIVE_LISTS {
        if let Some(Value::Array(items)) = node.get(slot) {
            out.extend((0..items.len()).map(|index| (vec![key(slot), Seg::Index(index)], 0)));
        }
    }
    for slot in ALTERNATIVES {
        if node.get(slot).is_some_and(Value::is_object) {
            out.push((vec![key(slot)], 0));
        }
    }
    out
}

fn each_node(
    root: &mut Value,
    path: &mut Vec<Seg>,
    depth: usize,
    visit: &mut dyn FnMut(&mut Value, &[Seg], usize),
) {
    if !at(root, path).is_some_and(Value::is_object) {
        return;
    }
    visit(root, path, depth);
    let Some(Value::Object(node)) = at(root, path) else {
        return;
    };
    for (segs, deeper) in children(node) {
        let len = path.len();
        path.extend(segs);
        each_node(root, path, depth + deeper, visit);
        path.truncate(len);
    }
}

fn schema_depth(schema: &Value) -> usize {
    let mut deepest = 0;
    walk(schema, 0, &mut |_, depth| deepest = deepest.max(depth));
    deepest
}

fn is_index(part: &str) -> bool {
    part == "0"
        || (part.bytes().all(|byte| byte.is_ascii_digit())
            && part.bytes().next().is_some_and(|byte| byte != b'0'))
}

fn pointer<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    if reference == "#" {
        return Some(root);
    }
    let mut current = root;
    for raw in reference.strip_prefix("#/")?.split('/') {
        let part = raw.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Array(list) if is_index(&part) => list.get(part.parse::<usize>().ok()?)?,
            Value::Object(map) => map.get(&part)?,
            _ => return None,
        };
    }
    Some(current)
}

struct WithoutDefinitions<'a>(&'a Json);

impl Serialize for WithoutDefinitions<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in self.0 {
            if key != "$defs" && key != "definitions" {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

fn drop_unused_definitions(schema: &mut Value) {
    let Value::Object(map) = schema else { return };
    let rest = stringify(&WithoutDefinitions(map));
    for bucket in ["$defs", "definitions"] {
        if !rest.contains(&format!("\"#/{bucket}/")) {
            map.shift_remove(bucket);
        }
    }
}

struct Inliner<'a> {
    root: &'a Value,
    nodes: usize,
    stack: Vec<&'a str>,
}

impl<'a> Inliner<'a> {
    fn resolve(&mut self, node: &'a Value, depth: usize) -> Option<Value> {
        self.nodes += 1;
        if self.nodes > INLINE_NODE_BUDGET || depth > INLINE_DEPTH {
            return None;
        }
        match node {
            Value::Array(items) => items
                .iter()
                .map(|item| self.resolve(item, depth + 1))
                .collect::<Option<Vec<Value>>>()
                .map(Value::Array),
            Value::Object(map) => {
                if let Some(Value::String(reference)) = map.get("$ref")
                    && !self.stack.contains(&reference.as_str())
                    && let Some(target) = pointer(self.root, reference)
                {
                    self.stack.push(reference);
                    let resolved = self.resolve(target, depth + 1);
                    self.stack.pop();
                    let mut merged = match resolved? {
                        Value::Object(merged) => merged,
                        other => return Some(other),
                    };
                    for (key, value) in map {
                        if key != "$ref" {
                            let value = self.resolve(value, depth + 1)?;
                            merged.insert(key.clone(), value);
                        }
                    }
                    return Some(Value::Object(merged));
                }
                map.iter()
                    .map(|(key, value)| Some((key.clone(), self.resolve(value, depth + 1)?)))
                    .collect::<Option<Json>>()
                    .map(Value::Object)
            }
            other => Some(other.clone()),
        }
    }
}

fn inline_refs(schema: &Value) -> Option<Value> {
    let mut inlined = Inliner {
        root: schema,
        nodes: 0,
        stack: Vec::new(),
    }
    .resolve(schema, 0)
    .filter(|inlined| !inlined.is_null())?;
    drop_unused_definitions(&mut inlined);
    Some(inlined)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn fits(schema: &Value, profile: &Profile) -> bool {
    schema_bytes(schema) <= profile.max_schema_bytes && schema_depth(schema) <= profile.max_depth
}

fn strip_annotations(schema: &mut Value) {
    walk_mut(schema, 0, &mut |node, _| {
        node.retain(|key, _| !ANNOTATIONS.contains(&key.as_str()) && !key.starts_with("x-"));
    });
}

fn shortened(text: Option<&Value>, chars: usize) -> Option<String> {
    let Some(Value::String(text)) = text else {
        return None;
    };
    if chars == 0 || text.trim_matches(is_js_space).is_empty() {
        return None;
    }
    let flat = text
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&flat) <= chars {
        return Some(flat);
    }
    let head = cut_at(&flat, chars - 1);
    let head = head.rfind(' ').map_or(head, |space| &head[..space]);
    Some(format!("{head}…"))
}

fn shorten_descriptions(schema: &mut Value, from_depth: usize, chars: usize) {
    walk_mut(schema, 0, &mut |node, depth| {
        if depth < from_depth {
            return;
        }
        match shortened(node.get("description"), chars) {
            Some(description) => {
                node.insert("description".into(), Value::String(description));
            }
            None => {
                node.shift_remove("description");
            }
        }
    });
}

fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) => {
            if number.is_i64()
                || number.is_u64()
                || number
                    .as_f64()
                    .is_some_and(|float| float.is_finite() && float.fract() == 0.0)
            {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn unique<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut out = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn has_referenced_type(node: &Json, root: &Value) -> bool {
    let mut seen: Vec<*const Json> = Vec::new();
    let mut current = node;
    while let Some(Value::String(reference)) = current.get("$ref") {
        if seen.contains(&(current as *const Json)) {
            return false;
        }
        seen.push(current);
        let Some(Value::Object(target)) = pointer(root, reference) else {
            return false;
        };
        if target.contains_key("type") {
            return true;
        }
        current = target;
    }
    false
}

fn with_typed_mixed_enums(schema: &Value) -> Value {
    let mut copy = schema.clone();
    each_node(&mut copy, &mut Vec::new(), 0, &mut |root, path, _| {
        let Some(Value::Object(node)) = at(root, path) else {
            return;
        };
        let Some(Value::Array(choices)) = node.get("enum") else {
            return;
        };
        if node.contains_key("type") || has_referenced_type(node, root) {
            return;
        }
        let mut types = unique(choices.iter().map(value_type));
        if types.contains(&"number") {
            types.retain(|kind| *kind != "integer");
        }
        if types.len() < 2 {
            return;
        }
        if let Some(Value::Object(node)) = at_mut(root, path) {
            node.insert("type".into(), json!(types));
        }
    });
    copy
}

struct Visits {
    left: usize,
    spent: bool,
}

fn types_of(
    node: &Json,
    root: &Value,
    hops: usize,
    mut visits: Option<&mut Visits>,
) -> Vec<String> {
    if hops > 16 {
        return Vec::new();
    }
    if let Some(visits) = visits.as_deref_mut() {
        if visits.spent {
            return Vec::new();
        }
        if visits.left == 0 {
            visits.spent = true;
            return Vec::new();
        }
        visits.left -= 1;
    }
    match node.get("type") {
        Some(Value::String(kind)) => return vec![kind.clone()],
        Some(Value::Array(kinds)) => {
            return kinds
                .iter()
                .filter_map(|kind| kind.as_str().map(str::to_owned))
                .collect();
        }
        _ => {}
    }
    if let Some(Value::String(reference)) = node.get("$ref")
        && let Some(Value::Object(target)) = pointer(root, reference)
    {
        return types_of(target, root, hops + 1, visits);
    }
    let branches: Vec<&Json> = ALTERNATIVE_LISTS
        .iter()
        .filter_map(|slot| node.get(*slot)?.as_array())
        .flatten()
        .filter_map(Value::as_object)
        .collect();
    if !branches.is_empty() {
        let mut found = Vec::new();
        for branch in branches {
            if visits.as_deref().is_some_and(|visits| visits.spent) {
                break;
            }
            for kind in types_of(branch, root, hops + 1, visits.as_deref_mut()) {
                if !found.contains(&kind) {
                    found.push(kind);
                }
            }
        }
        return found;
    }
    if let Some(Value::Array(choices)) = node.get("enum")
        && !choices.is_empty()
    {
        return unique(choices.iter().map(value_type))
            .into_iter()
            .map(str::to_owned)
            .collect();
    }
    if let Some(fixed) = node.get("const") {
        return vec![value_type(fixed).to_owned()];
    }
    if node.get("properties").is_some_and(Value::is_object)
        || node.contains_key("additionalProperties")
        || node.get("required").is_some_and(Value::is_array)
    {
        return vec!["object".into()];
    }
    if node.contains_key("items") || node.contains_key("prefixItems") {
        return vec!["array".into()];
    }
    Vec::new()
}

fn includes_array(kind: Option<&Value>) -> bool {
    match kind {
        Some(Value::String(kind)) => kind == "array",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "array"),
        _ => false,
    }
}

pub fn items_of(node: &Json, root: &Value) -> Value {
    projected_items(
        node,
        root,
        &mut Vec::new(),
        0,
        &mut Visits {
            left: ITEM_TYPE_VISITS,
            spent: false,
        },
    )
}

fn projected_items(
    node: &Json,
    root: &Value,
    seen: &mut Vec<String>,
    hops: usize,
    visits: &mut Visits,
) -> Value {
    let string = || json!({ "type": "string" });
    if hops > ITEM_HOPS || visits.spent {
        return string();
    }
    let Some(Value::Object(items)) = schema_items(node, root, seen, hops) else {
        return string();
    };
    let types = unique(
        types_of(items, root, 0, Some(visits))
            .into_iter()
            .filter(|kind| JSON_TYPES.contains(&kind.as_str())),
    );
    if visits.spent || types.len() != 1 {
        return string();
    }
    if types[0] == "array" {
        json!({ "type": "array", "items": projected_items(items, root, seen, hops + 1, visits) })
    } else {
        json!({ "type": types[0] })
    }
}

fn schema_items<'a>(
    node: &'a Json,
    root: &'a Value,
    seen: &mut Vec<String>,
    hops: usize,
) -> Option<&'a Value> {
    if let Some(items) = node.get("items") {
        return Some(items);
    }
    let Some(Value::String(reference)) = node.get("$ref") else {
        return None;
    };
    if seen.contains(reference) || hops > ITEM_HOPS {
        return None;
    }
    let Value::Object(target) = pointer(root, reference)? else {
        return None;
    };
    seen.push(reference.clone());
    schema_items(target, root, seen, hops + 1)
}

fn with_array_items(mut schema: Value) -> Value {
    each_node(&mut schema, &mut Vec::new(), 0, &mut |root, path, _| {
        let Some(Value::Object(node)) = at(root, path) else {
            return;
        };
        if node.contains_key("items") || !includes_array(node.get("type")) {
            return;
        }
        let items = items_of(node, root);
        if let Some(Value::Object(node)) = at_mut(root, path) {
            node.insert("items".into(), items);
        }
    });
    schema
}

fn placeholder(node: &Json, root: &Value) -> Value {
    let types: Vec<String> = types_of(node, root, 0, None)
        .into_iter()
        .filter(|kind| JSON_TYPES.contains(&kind.as_str()))
        .collect();
    let has_number = types.iter().any(|kind| kind == "number");
    let kinds = unique(types.iter().map(|kind| {
        if kind == "integer" && has_number {
            "number"
        } else {
            kind.as_str()
        }
    }));
    let with_items = |mut result: Json, array: bool| {
        if array {
            result.insert("items".into(), items_of(node, root));
        }
        Value::Object(result)
    };
    let [declared] = kinds[..] else {
        let declared = if kinds.is_empty() {
            JSON_TYPES.to_vec()
        } else {
            kinds
        };
        let array = declared.contains(&"array");
        let mut result = Json::new();
        result.insert("type".into(), json!(declared));
        return with_items(result, array);
    };
    if declared == "object" {
        return json!({ "type": "object", "additionalProperties": true });
    }
    let choices = match (node.get("enum"), node.get("const")) {
        (Some(Value::Array(choices)), _) => Some(choices.clone()),
        (_, Some(fixed)) => Some(vec![fixed.clone()]),
        _ => None,
    };
    let same_type = |value: &Value| {
        let kind = value_type(value);
        kind == declared || (declared == "number" && kind == "integer")
    };
    let mut result = Json::new();
    result.insert("type".into(), json!(declared));
    if let Some(choices) = choices
        && declared != "array"
        && choices.len() <= 64
        && choices.iter().all(same_type)
        && schema_bytes(&choices) <= 1_024
    {
        result.insert("enum".into(), Value::Array(choices));
    }
    with_items(result, declared == "array")
}

fn collapse_at(schema: &mut Value, depth: usize) {
    each_node(schema, &mut Vec::new(), 0, &mut |root, path, at_depth| {
        if at_depth + 1 != depth {
            return;
        }
        let Some(Value::Object(node)) = at(root, path) else {
            return;
        };
        let mut slots: Vec<Vec<Seg>> = Vec::new();
        for slot in MAP_SLOTS {
            if let Some(Value::Object(map)) = node.get(slot) {
                slots.extend(
                    map.keys()
                        .map(|key| vec![Seg::Key(slot.to_owned()), Seg::Key(key.clone())]),
                );
            }
        }
        slots.extend(NESTED_SLOTS.map(|slot| vec![Seg::Key(slot.to_owned())]));
        for slot in NESTED_LISTS {
            if let Some(Value::Array(list)) = node.get(slot) {
                slots.extend(
                    (0..list.len()).map(|index| vec![Seg::Key(slot.to_owned()), Seg::Index(index)]),
                );
            }
        }
        for slot in slots {
            let place = [path, &slot].concat();
            let Some(Value::Object(child)) = at(root, &place) else {
                continue;
            };
            let flat = placeholder(child, root);
            if let Some(child) = at_mut(root, &place) {
                *child = flat;
            }
        }
    });
    drop_unused_definitions(schema);
}

fn top_level_only(schema: &Value, description_chars: usize) -> Value {
    let mut properties = Json::new();
    if let Some(Value::Object(declared)) = schema.get("properties") {
        let empty = Json::new();
        for (key, child) in declared {
            let mut flat = placeholder(child.as_object().unwrap_or(&empty), schema);
            if let Some(description) = shortened(child.get("description"), description_chars)
                && let Value::Object(flat) = &mut flat
            {
                flat.insert("description".into(), Value::String(description));
            }
            properties.insert(key.clone(), flat);
        }
    }
    let required: Vec<Value> = match schema.get("required") {
        Some(Value::Array(required)) => required
            .iter()
            .filter(|key| key.as_str().is_some_and(|key| properties.contains_key(key)))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let mut top = Json::new();
    top.insert("type".into(), json!("object"));
    top.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        top.insert("required".into(), Value::Array(required));
    }
    top.insert("additionalProperties".into(), Value::Bool(true));
    Value::Object(top)
}

fn drop_non_string_enums(schema: &mut Value) {
    walk_mut(schema, 0, &mut |node, _| {
        if let Some(Value::Array(choices)) = node.get("enum")
            && choices.iter().any(|choice| !choice.is_string())
        {
            node.shift_remove("enum");
        }
    });
}

fn gemini_safe_schema(schema: &Value) -> Value {
    let mut clean = schema.clone();
    strip_annotations(&mut clean);
    drop_non_string_enums(&mut clean);
    match inline_refs(&clean) {
        Some(inlined) if truthy(&inlined) && !stringify(&inlined).contains("\"$ref\"") => inlined,
        _ => clean,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loss {
    Trimmed,
    Loosened,
    Minimal,
}

#[derive(Debug)]
pub enum SchemaFit {
    Kept {
        schema: Value,
        bytes: usize,
    },
    Shortened {
        loss: Loss,
        schema: Value,
        bytes: usize,
        from: usize,
    },
    Dropped {
        bytes: usize,
        from: usize,
    },
}

pub fn fit_tool_schema(schema: &Value, profile: &Profile, keep: bool) -> SchemaFit {
    let typed = match profile.id {
        ProfileId::Moonshot => with_typed_mixed_enums(schema),
        ProfileId::Gemini => with_array_items(gemini_safe_schema(schema)),
    };
    let inlined = if profile.measure_inlined {
        inline_refs(&typed)
    } else {
        None
    };
    let measured = inlined.as_ref().unwrap_or(&typed);
    let usable = (!profile.measure_inlined || inlined.is_some()) && truthy(measured);
    let from = schema_bytes(measured);
    if usable && fits(measured, profile) {
        return SchemaFit::Kept {
            schema: typed,
            bytes: from,
        };
    }
    let fitted = |loss: Loss, schema: Value| SchemaFit::Shortened {
        loss,
        bytes: schema_bytes(&schema),
        schema,
        from,
    };
    let mut working = measured.clone();
    if usable {
        strip_annotations(&mut working);
        if fits(&working, profile) {
            return fitted(Loss::Trimmed, working);
        }
        for depth in (2..=schema_depth(&working)).rev() {
            shorten_descriptions(&mut working, depth, 0);
            if fits(&working, profile) {
                return fitted(Loss::Trimmed, working);
            }
        }
        shorten_descriptions(&mut working, 0, 300);
        if fits(&working, profile) {
            return fitted(Loss::Trimmed, working);
        }
        for depth in (2..=schema_depth(&working)).rev() {
            collapse_at(&mut working, depth);
            if fits(&working, profile) {
                return fitted(Loss::Loosened, working);
            }
        }
    }
    for chars in [120, 0] {
        let top = top_level_only(&working, chars);
        if fits(&top, profile) {
            return fitted(Loss::Minimal, top);
        }
    }
    let top = top_level_only(&working, 0);
    if keep && (profile.max_list_bytes.is_some() || fits(&top, profile)) {
        fitted(Loss::Minimal, top)
    } else {
        SchemaFit::Dropped {
            bytes: schema_bytes(&top),
            from,
        }
    }
}

fn object_shape(schema: &Json) -> (Json, Vec<String>) {
    let mut properties = match schema.get("properties") {
        Some(Value::Object(properties)) => properties.clone(),
        _ => Json::new(),
    };
    let mut required: Vec<String> = match schema.get("required") {
        Some(Value::Array(required)) => unique(
            required
                .iter()
                .filter_map(|key| key.as_str().map(str::to_owned)),
        ),
        _ => Vec::new(),
    };
    let branches = |keyword: &str| -> Vec<&Json> {
        match schema.get(keyword) {
            Some(Value::Array(branches)) => branches.iter().filter_map(Value::as_object).collect(),
            _ => Vec::new(),
        }
    };
    let adopt = |properties: &mut Json, shape: Json| {
        for (key, value) in shape {
            if !properties.contains_key(&key) && !OBJECT_PROTOTYPE_KEYS.contains(&key.as_str()) {
                properties.insert(key, value);
            }
        }
    };
    let require = |required: &mut Vec<String>, key: String| {
        if !required.contains(&key) {
            required.push(key);
        }
    };
    for branch in branches("allOf") {
        let (shape, needed) = object_shape(branch);
        adopt(&mut properties, shape);
        for key in needed {
            require(&mut required, key);
        }
    }
    for keyword in ["anyOf", "oneOf"] {
        let choices: Vec<(Json, Vec<String>)> =
            branches(keyword).into_iter().map(object_shape).collect();
        let Some((_, first)) = choices.first() else {
            continue;
        };
        for key in first {
            if choices.iter().all(|(_, needed)| needed.contains(key)) {
                require(&mut required, key.clone());
            }
        }
        for (shape, _) in choices {
            adopt(&mut properties, shape);
        }
    }
    (properties, required)
}

pub fn provider_safe_input_schema(schema: Option<&Value>) -> Value {
    let describes_object = |kind: Option<&Value>| match kind {
        None => true,
        Some(Value::String(kind)) => kind == "object",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
        _ => false,
    };
    let Some(Value::Object(map)) = schema else {
        return json!({ "type": "object", "properties": {} });
    };
    if !describes_object(map.get("type")) {
        return json!({ "type": "object", "properties": {} });
    }
    if map.get("type").is_some_and(|kind| kind == "object")
        && ROOT_COMBINATORS
            .iter()
            .all(|keyword| !map.contains_key(*keyword))
    {
        return Value::Object(map.clone());
    }
    let (properties, required) = object_shape(map);
    let mut safe = map.clone();
    safe.insert("type".into(), json!("object"));
    safe.insert("properties".into(), Value::Object(properties));
    for keyword in ROOT_COMBINATORS {
        safe.shift_remove(keyword);
    }
    if required.is_empty() {
        safe.shift_remove("required");
    } else {
        safe.insert("required".into(), json!(required));
    }
    Value::Object(safe)
}

pub fn fit_tool_list(
    tools: Vec<Value>,
    profile: &Profile,
    log: &mut dyn FnMut(String),
) -> Vec<Value> {
    let limit = format!(
        "{}'s {}-byte limit for one tool",
        profile.provider, profile.max_schema_bytes
    );
    let mut fitted = Vec::with_capacity(tools.len());
    for tool in tools {
        let Value::Object(mut tool) = tool else {
            fitted.push(tool);
            continue;
        };
        let rooted = provider_safe_input_schema(tool.get("inputSchema"));
        let name = match tool.get("name") {
            Some(Value::String(name)) if !name.is_empty() => name.clone(),
            _ => "unnamed".to_owned(),
        };
        let keep = PROTECTED_TOOLS.contains(&name.as_str());
        match fit_tool_schema(&rooted, profile, keep) {
            SchemaFit::Dropped { bytes, from } => log(format!(
                "left out tool \"{name}\": its parameters are {from} bytes and still {bytes} at their shortest, over {limit}"
            )),
            SchemaFit::Kept { schema, .. } => {
                tool.insert("inputSchema".into(), schema);
                fitted.push(Value::Object(tool));
            }
            SchemaFit::Shortened {
                loss,
                schema,
                bytes,
                from,
            } => {
                let what = match loss {
                    Loss::Trimmed => "shortened the descriptions in",
                    Loss::Loosened => "left nested fields out of",
                    Loss::Minimal => "kept only the top-level fields of",
                };
                let kept = if bytes > profile.max_schema_bytes && keep {
                    "; it is kept whatever its size, because a list without it cannot do its job"
                } else {
                    ""
                };
                log(format!(
                    "{what} tool \"{name}\"'s parameters ({from} to {bytes} bytes) to fit {limit}{kept}"
                ));
                if loss != Loss::Trimmed {
                    let description = match tool.get("description") {
                        Some(Value::String(text)) if !text.trim_matches(is_js_space).is_empty() => {
                            format!("{}\n\n", text.trim_end_matches(is_js_space))
                        }
                        _ => String::new(),
                    };
                    tool.insert(
                        "description".into(),
                        Value::String(format!(
                            "{description}(OpenMyBot shortened this tool's parameters to fit {}'s size limit for one tool: give any field it no longer lists as this description says. The tool still checks every call against its full schema.)",
                            profile.provider
                        )),
                    );
                }
                tool.insert("inputSchema".into(), schema);
                fitted.push(Value::Object(tool));
            }
        }
    }
    fitted
}
