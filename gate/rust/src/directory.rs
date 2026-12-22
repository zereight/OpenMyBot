use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regress::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::argument_check::argument_problems;
use crate::json::{cut_at, is_js_space, stringified_len, stringify, utf16_len};

pub const SEARCH_TOOL: &str = "search_tools";
pub const DESCRIBE_TOOL: &str = "describe_tool";
pub const CALL_TOOL: &str = "call_tool";

const LISTED_TOOLS_MAX: usize = 40;
const LISTED_CHARS_MAX: usize = 100_000;
const SEARCH_LIMIT_DEFAULT: f64 = 8.0;
const SEARCH_LIMIT_MAX: f64 = 20.0;
const DESCRIPTION_CHARS: usize = 200;
const SIGNATURE_CHARS: usize = 300;
const AREAS_CHARS: usize = 2_000;
const QUERY_CHARS: usize = 1_000;
const SCHEMA_TEXT_CHARS: usize = 4_000;
const DESCRIBE_BYTES: usize = 40_000;

const STOP_WORDS: [&str; 97] = [
    "a", "about", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "being", "but",
    "by", "can", "could", "did", "do", "does", "doing", "for", "from", "had", "has", "have",
    "having", "he", "her", "here", "him", "his", "how", "i", "if", "in", "into", "is", "it", "its",
    "just", "like", "many", "me", "might", "more", "most", "much", "must", "my", "need", "no",
    "not", "of", "on", "or", "our", "ours", "please", "she", "should", "so", "some", "than",
    "that", "the", "their", "them", "then", "there", "these", "they", "this", "those", "to", "too",
    "us", "very", "want", "was", "we", "were", "what", "when", "where", "which", "while", "who",
    "whom", "whose", "why", "will", "with", "would", "you", "your", "yours",
];
const LIST_INTENT: [&str; 9] = [
    "who", "which", "what", "show", "list", "recent", "newest", "latest", "all",
];
const SUBSCHEMA_LISTS: [&str; 4] = ["anyOf", "oneOf", "allOf", "prefixItems"];
const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const SCHEMA_CHILDREN: [&str; 10] = [
    "items",
    "additionalProperties",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedItems",
    "unevaluatedProperties",
];
const ANNOTATIONS: [&str; 4] = ["examples", "example", "default", "$comment"];
const ANNOTATIONS_AND_WORDS: [&str; 6] = [
    "examples",
    "example",
    "default",
    "$comment",
    "description",
    "title",
];

struct Compaction {
    note: &'static str,
    keywords: &'static [&'static str],
    depth: usize,
}

const COMPACTIONS: [Compaction; 3] = [
    Compaction {
        note: "Examples and defaults were left out of the schema to fit.",
        keywords: &ANNOTATIONS,
        depth: 0,
    },
    Compaction {
        note: "Examples, defaults and the descriptions of nested fields were left out of the schema to fit.",
        keywords: &ANNOTATIONS_AND_WORDS,
        depth: 2,
    },
    Compaction {
        note: "Examples, defaults and every field description were left out of the schema to fit.",
        keywords: &ANNOTATIONS_AND_WORDS,
        depth: 0,
    },
];

const K1: f64 = 1.2;
const B: f64 = 0.75;
const NAME_WEIGHT: f64 = 2.0;
const TEXT_WEIGHT: f64 = 1.0;
const SCHEMA_WEIGHT: f64 = 0.5;
const LIST_WEIGHT: f64 = 0.5;

struct Patterns {
    lower_then_upper: Regex,
    acronym_then_word: Regex,
    not_word: Regex,
    not_letter_or_number: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let unicode =
        |source: &str| Regex::with_flags(source, "u").expect("a directory pattern compiles");
    Patterns {
        lower_then_upper: unicode(r"([\p{Ll}\p{N}])(\p{Lu})"),
        acronym_then_word: unicode(r"(\p{Lu}+)(\p{Lu}\p{Ll})"),
        not_word: unicode(r"[^\p{L}\p{M}\p{N}]+"),
        not_letter_or_number: unicode(r"[^\p{L}\p{N}]+"),
    }
});

pub fn is_directory_tool(name: &str) -> bool {
    name == SEARCH_TOOL || name == DESCRIBE_TOOL || name == CALL_TOOL
}

fn tool_name(tool: &Value) -> &str {
    tool.get("name").and_then(Value::as_str).unwrap_or_default()
}

pub fn searches_catalog(tools: &[Value]) -> bool {
    if tools.len() > LISTED_TOOLS_MAX || tools.iter().any(|tool| is_directory_tool(tool_name(tool)))
    {
        return true;
    }
    let mut chars = 0;
    tools.iter().any(|tool| {
        chars += stringified_len(tool) + 1;
        chars > LISTED_CHARS_MAX
    })
}

pub fn bounded(text: &str, max_chars: usize) -> String {
    if utf16_len(text) <= max_chars {
        return text.to_owned();
    }
    format!(
        "{}…",
        cut_at(text, max_chars.saturating_sub(1)).trim_end_matches(is_js_space)
    )
}

fn one_line(text: Option<&Value>, max_chars: usize) -> String {
    let Some(text) = text.and_then(Value::as_str) else {
        return String::new();
    };
    let mut line = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if !is_js_space(ch) {
            line.push(ch);
        } else if !in_space {
            line.push(' ');
        }
        in_space = is_js_space(ch);
    }
    bounded(line.trim_matches(is_js_space), max_chars)
}

fn uri_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
            if !hex.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn array_index(key: &str) -> Option<usize> {
    let canonical = key == "0" || (!key.starts_with('0') && !key.is_empty());
    if !canonical || !key.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>()
        .ok()
        .filter(|index| *index < u32::MAX)
        .map(|index| index as usize)
}

fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    if reference == "#" {
        return Some(root);
    }
    let mut node = root;
    for raw in reference.strip_prefix("#/")?.split('/') {
        let key = uri_component(raw)?.replace("~1", "/").replace("~0", "~");
        node = match node {
            Value::Object(map) => map.get(&key)?,
            Value::Array(list) => list.get(array_index(&key)?)?,
            _ => return None,
        };
    }
    Some(node)
}

fn sole_choice(schema: &Map<String, Value>) -> Option<&Value> {
    let list = |key: &str| schema.get(key).and_then(Value::as_array);
    if let Some(all) = list("allOf").filter(|all| all.len() == 1) {
        return all.first();
    }
    let mut choices = list("anyOf")
        .or_else(|| list("oneOf"))?
        .iter()
        .filter(|choice| {
            choice
                .as_object()
                .is_none_or(|choice| choice.get("type").and_then(Value::as_str) != Some("null"))
        });
    let first = choices.next()?;
    choices.next().is_none().then_some(first)
}

fn deref<'a>(
    root: &'a Value,
    node: Option<&'a Value>,
    taken: &mut HashSet<String>,
) -> Option<&'a Value> {
    let mut current = node;
    for _ in 0..16 {
        let Some(schema) = current.and_then(Value::as_object) else {
            break;
        };
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            if !taken.insert(reference.to_owned()) {
                return None;
            }
            current = resolve_ref(root, reference);
            continue;
        }
        if schema.get("properties").is_some_and(Value::is_object) {
            return current;
        }
        match sole_choice(schema) {
            Some(choice) => current = Some(choice),
            None => return current,
        }
    }
    current
}

pub fn stem(word: &str) -> String {
    let mut w = word.to_owned();
    let before_es = |w: &str| {
        w.strip_suffix("es").is_some_and(|head| {
            head.ends_with(['s', 'x', 'z']) || head.ends_with("ch") || head.ends_with("sh")
        })
    };
    if w.len() > 4 && w.ends_with("ies") {
        w.truncate(w.len() - 3);
        w.push('y');
    } else if (w.len() > 4 && w.ends_with("sses")) || (w.len() > 4 && before_es(&w)) {
        w.truncate(w.len() - 2);
    } else if w.len() > 3
        && w.ends_with('s')
        && !(w.ends_with("ss") || w.ends_with("us") || w.ends_with("is"))
    {
        w.truncate(w.len() - 1);
    }
    if w.len() > 5 && w.ends_with("ing") {
        w.truncate(w.len() - 3);
    } else if w.len() > 4 && w.ends_with("ed") {
        w.truncate(w.len() - 2);
    }
    if w.len() > 3 && w.ends_with('e') {
        w.truncate(w.len() - 1);
    }
    w
}

fn spaced(text: &str, boundary: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in boundary.find_iter(text) {
        let second = found
            .group(2)
            .expect("a boundary pattern has two groups")
            .start;
        out.push_str(&text[last..second]);
        out.push(' ');
        last = second;
    }
    out.push_str(&text[last..]);
    out
}

fn pieces<'a>(text: &'a str, separator: &Regex) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut last = 0;
    for found in separator.find_iter(text) {
        out.push(&text[last..found.start()]);
        last = found.end();
    }
    out.push(&text[last..]);
    out
}

fn is_ascii_word(word: &str) -> bool {
    word.bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

pub fn terms(text: &str) -> Vec<String> {
    let normal: String = text.nfkc().collect();
    let split = spaced(
        &spaced(&normal, &PATTERNS.lower_then_upper),
        &PATTERNS.acronym_then_word,
    )
    .to_lowercase();
    pieces(&split, &PATTERNS.not_word)
        .into_iter()
        .filter(|word| {
            let lone_ascii = word.len() == 1 && is_ascii_word(word);
            !(word.is_empty() || lone_ascii || STOP_WORDS.contains(word))
        })
        .map(|word| {
            if is_ascii_word(word) {
                stem(word)
            } else {
                word.to_owned()
            }
        })
        .collect()
}

struct SchemaWords<'a> {
    root: &'a Value,
    text: String,
    units: usize,
    followed: HashSet<&'a str>,
}

impl<'a> SchemaWords<'a> {
    fn add(&mut self, part: Option<&Value>) {
        match part {
            Some(Value::String(text)) => self.add_text(text),
            Some(number @ Value::Number(_)) => self.add_text(&stringify(number)),
            _ => {}
        }
    }

    fn add_text(&mut self, part: &str) {
        if self.units < SCHEMA_TEXT_CHARS {
            let kept = cut_at(part, SCHEMA_TEXT_CHARS - self.units);
            self.text.push(' ');
            self.text.push_str(kept);
            self.units += 1 + utf16_len(kept);
        }
    }

    fn visit(&mut self, node: Option<&'a Value>, depth: usize) {
        let Some(schema) = node.and_then(Value::as_object) else {
            return;
        };
        if depth > 8 || self.units >= SCHEMA_TEXT_CHARS {
            return;
        }
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str)
            && self.followed.insert(reference)
        {
            self.visit(resolve_ref(self.root, reference), depth + 1);
        }
        self.add(schema.get("description"));
        for value in schema
            .get("enum")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.add(Some(value));
        }
        self.add(schema.get("const"));
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (key, child) in properties {
                self.add_text(key);
                self.visit(Some(child), depth + 1);
            }
        }
        self.visit(schema.get("items"), depth + 1);
        self.visit(schema.get("additionalProperties"), depth + 1);
        for list in SUBSCHEMA_LISTS {
            for child in schema
                .get(list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                self.visit(Some(child), depth + 1);
            }
        }
    }
}

pub fn schema_text(schema: Option<&Value>) -> String {
    let Some(root) = schema else {
        return String::new();
    };
    let mut words = SchemaWords {
        root,
        text: String::new(),
        units: 0,
        followed: HashSet::new(),
    };
    words.visit(Some(root), 0);
    words.text.trim_matches(is_js_space).to_owned()
}

pub fn tool_area(name: &str) -> String {
    let prefix = &name[..name.find('_').unwrap_or(0)];
    if !prefix.trim_matches(is_js_space).is_empty() {
        return cut_at(&prefix.to_lowercase(), 40).to_owned();
    }
    let head = name
        .split(|ch: char| is_js_space(ch) || "_./:-".contains(ch))
        .find(|part| !part.is_empty())
        .unwrap_or(name);
    let bytes = head.as_bytes();
    let run = |from: usize, wanted: fn(&u8) -> bool| {
        bytes[from..].iter().take_while(|byte| wanted(byte)).count()
    };
    let lower_or_digit = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let capital = usize::from(bytes.first().is_some_and(u8::is_ascii_uppercase));
    let word_end = match run(capital, lower_or_digit) {
        0 => {
            let capitals = run(0, |byte| byte.is_ascii_uppercase());
            let before_lower = bytes.get(capitals).is_some_and(u8::is_ascii_lowercase);
            capitals - usize::from(before_lower && capitals > 0)
        }
        tail => capital + tail,
    };
    let word = if word_end == 0 {
        head
    } else {
        &head[..word_end]
    };
    cut_at(&word.to_lowercase(), 40).to_owned()
}

struct Counted {
    counts: HashMap<String, f64>,
    length: f64,
}

fn counted(text: &str) -> Counted {
    let words = terms(text);
    let length = words.len() as f64;
    let mut counts = HashMap::new();
    for word in words {
        *counts.entry(word).or_insert(0.0) += 1.0;
    }
    Counted { counts, length }
}

struct Doc<'a> {
    tool: &'a Value,
    fields: [(f64, Counted); 3],
    area: Counted,
    lists: bool,
}

fn rarity(total: f64, holding: f64) -> f64 {
    (1.0 + (total - holding + 0.5) / (holding + 0.5)).ln()
}

fn saturated(tf: f64) -> f64 {
    (tf * (K1 + 1.0)) / (tf + K1)
}

fn utf16_order(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn average(total: f64, docs: usize) -> f64 {
    let mean = total / docs.max(1) as f64;
    if mean == 0.0 { 1.0 } else { mean }
}

fn ranked<'a>(query: &str, tools: &'a [Value], limit: usize) -> Vec<&'a Value> {
    let mut wanted: Vec<String> = Vec::new();
    for term in terms(query) {
        if !wanted.contains(&term) {
            wanted.push(term);
        }
    }
    let lowered = query.to_lowercase();
    let exact = lowered.trim_matches(is_js_space);
    let listing = !wanted.iter().any(|term| term == "list")
        && pieces(&lowered, &PATTERNS.not_letter_or_number)
            .iter()
            .any(|word| LIST_INTENT.contains(word));
    let docs: Vec<Doc> = tools
        .iter()
        .map(|tool| {
            let name = counted(tool_name(tool));
            let text = [tool.get("title"), tool.get("description")]
                .into_iter()
                .filter_map(|part| part.and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            let lists = name.counts.contains_key("list")
                || tool
                    .get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|description| {
                        terms(cut_at(description, 40)).first().map(String::as_str) == Some("list")
                    });
            Doc {
                tool,
                fields: [
                    (NAME_WEIGHT, name),
                    (TEXT_WEIGHT, counted(&text)),
                    (
                        SCHEMA_WEIGHT,
                        counted(&schema_text(tool.get("inputSchema"))),
                    ),
                ],
                area: counted(&tool_area(tool_name(tool))),
                lists,
            }
        })
        .collect();
    let total = docs.len() as f64;
    let field_average: [f64; 3] = std::array::from_fn(|field| {
        average(
            docs.iter()
                .fold(0.0, |sum, doc| sum + doc.fields[field].1.length),
            docs.len(),
        )
    });
    let area_average = average(
        docs.iter().fold(0.0, |sum, doc| sum + doc.area.length),
        docs.len(),
    );
    let holding = |holds: &dyn Fn(&Doc, &str) -> bool| -> Vec<f64> {
        wanted
            .iter()
            .map(|term| docs.iter().filter(|doc| holds(doc, term)).count() as f64)
            .collect()
    };
    let df = holding(&|doc, term| {
        doc.fields
            .iter()
            .any(|(_, field)| field.counts.contains_key(term))
    });
    let area_df = holding(&|doc, term| doc.area.counts.contains_key(term));
    let list_rarity = rarity(total, docs.iter().filter(|doc| doc.lists).count() as f64);
    let mut scored: Vec<(&Value, f64)> = Vec::new();
    for doc in &docs {
        let mut score = if tool_name(doc.tool).to_lowercase() == exact {
            1_000.0
        } else {
            0.0
        };
        for (at, term) in wanted.iter().enumerate() {
            let mut tf = 0.0;
            for (field, (weight, counts)) in doc.fields.iter().enumerate() {
                if let Some(count) = counts.counts.get(term) {
                    tf += (weight * count) / (1.0 - B + (B * counts.length) / field_average[field]);
                }
            }
            if tf != 0.0 {
                score += rarity(total, df[at]) * saturated(tf);
            }
            if let Some(in_area) = doc.area.counts.get(term) {
                score += rarity(total, area_df[at])
                    * saturated(
                        (NAME_WEIGHT * in_area) / (1.0 - B + (B * doc.area.length) / area_average),
                    );
            }
        }
        if score > 0.0 && listing && doc.lists {
            score += LIST_WEIGHT * list_rarity;
        }
        if score > 0.0 {
            scored.push((doc.tool, score));
        }
    }
    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| utf16_order(tool_name(a.0), tool_name(b.0)))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(tool, _)| tool)
        .collect()
}

fn literal(value: &Value) -> String {
    let text = stringify(value);
    if utf16_len(&text) <= 30 {
        text
    } else {
        format!("{}…", cut_at(&text, 29))
    }
}

fn union(parts: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for part in parts {
        if !unique.contains(&part) {
            unique.push(part);
        }
    }
    unique.join(" | ")
}

fn type_text(schema: Option<&Value>, depth: usize, root: &Value, hops: usize) -> String {
    let Some(map) = schema.and_then(Value::as_object) else {
        return "unknown".to_owned();
    };
    if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
        return if hops < 4 {
            type_text(resolve_ref(root, reference), depth, root, hops + 1)
        } else {
            "unknown".to_owned()
        };
    }
    if let Some(constant) = map.get("const") {
        return literal(constant);
    }
    if let Some(values) = map
        .get("enum")
        .and_then(Value::as_array)
        .filter(|values| !values.is_empty())
    {
        let shown = union(values.iter().take(6).map(literal).collect())
            + if values.len() > 6 { " | …" } else { "" };
        if utf16_len(&shown) <= 80 {
            return shown;
        }
    }
    let list = |key: &str| map.get(key).and_then(Value::as_array);
    if let Some(choices) = list("anyOf")
        .or_else(|| list("oneOf"))
        .filter(|choices| !choices.is_empty())
    {
        return bounded(
            &union(
                choices
                    .iter()
                    .map(|choice| type_text(Some(choice), depth, root, hops))
                    .collect(),
            ),
            120,
        );
    }
    typed(map, map.get("type"), depth, root, hops)
}

fn typed(
    schema: &Map<String, Value>,
    kind: Option<&Value>,
    depth: usize,
    root: &Value,
    hops: usize,
) -> String {
    if let Some(kinds) = kind.and_then(Value::as_array) {
        return union(
            kinds
                .iter()
                .map(|kind| typed(schema, Some(kind), depth, root, hops))
                .collect(),
        );
    }
    match kind.and_then(Value::as_str) {
        Some("string") => return "string".to_owned(),
        Some("integer" | "number") => return "number".to_owned(),
        Some("boolean") => return "boolean".to_owned(),
        Some("null") => return "null".to_owned(),
        Some("object") => return "object".to_owned(),
        Some("array") => {
            let item = if depth < 2 {
                type_text(schema.get("items"), depth + 1, root, hops)
            } else {
                "unknown".to_owned()
            };
            return if item.contains(' ') {
                format!("({item})[]")
            } else {
                format!("{item}[]")
            };
        }
        _ => {}
    }
    if schema.get("properties").is_some_and(Value::is_object) {
        return "object".to_owned();
    }
    match schema.get("allOf").and_then(Value::as_array) {
        Some(all) if all.len() == 1 => type_text(all.first(), depth, root, hops),
        _ => "unknown".to_owned(),
    }
}

fn is_identifier(key: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
    key.bytes()
        .next()
        .is_some_and(|first| word(first) && !first.is_ascii_digit())
        && key.bytes().all(word)
}

fn required_keys(schema: &Map<String, Value>) -> HashSet<&str> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub fn input_signature(root: Option<&Value>) -> String {
    let schema = root
        .and_then(|root| deref(root, Some(root), &mut HashSet::new()))
        .and_then(Value::as_object);
    let (Some(root), Some(schema)) = (root, schema) else {
        return "{}".to_owned();
    };
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return "{}".to_owned();
    };
    let required = required_keys(schema);
    let field = |key: &String| {
        format!(
            "{}{}: {}",
            if is_identifier(key) {
                key.clone()
            } else {
                stringify(key)
            },
            if required.contains(key.as_str()) {
                ""
            } else {
                "?"
            },
            type_text(properties.get(key), 0, root, 0)
        )
    };
    let fields: Vec<String> = properties
        .keys()
        .filter(|key| required.contains(key.as_str()))
        .chain(
            properties
                .keys()
                .filter(|key| !required.contains(key.as_str())),
        )
        .map(field)
        .collect();
    if fields.is_empty() {
        return "{}".to_owned();
    }
    let whole = format!("{{ {} }}", fields.join("; "));
    if utf16_len(&whole) <= SIGNATURE_CHARS {
        return whole;
    }
    let mut body = String::new();
    let mut kept = 0;
    for field in &fields {
        let next = if body.is_empty() {
            field.clone()
        } else {
            format!("{body}; {field}")
        };
        let left = fields.len() - kept - 1;
        let more = if left > 0 {
            format!("; … {left} more")
        } else {
            String::new()
        };
        if utf16_len(&format!("{{ {next}{more} }}")) > SIGNATURE_CHARS {
            break;
        }
        body = next;
        kept += 1;
    }
    if kept > 0 {
        return format!("{{ {body}; … {} more }}", fields.len() - kept);
    }
    let tail = if fields.len() > 1 {
        format!("; … {} more }}", fields.len() - 1)
    } else {
        " }".to_owned()
    };
    format!(
        "{{ {}…{tail}",
        cut_at(
            &fields[0],
            SIGNATURE_CHARS.saturating_sub(3 + utf16_len(&tail))
        )
    )
}

pub fn area_summary(tools: &[Value], max_chars: usize) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for tool in tools {
        let area = tool_area(tool_name(tool));
        match counts.iter_mut().find(|(known, _)| *known == area) {
            Some((_, count)) => *count += 1,
            None => counts.push((area, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| utf16_order(&a.0, &b.0)));
    let mut text = String::new();
    let mut units = 0;
    let mut shown = 0;
    for (area, count) in &counts {
        let part = format!("{}{area} ({count})", if shown > 0 { ", " } else { "" });
        let reserve = if shown == counts.len() - 1 { 0 } else { 24 };
        if units + utf16_len(&part) + reserve > max_chars {
            break;
        }
        units += utf16_len(&part);
        text.push_str(&part);
        shown += 1;
    }
    if shown < counts.len() {
        format!(
            "{text}{}… and {} more",
            if shown > 0 { ", " } else { "" },
            counts.len() - shown
        )
    } else {
        text
    }
}

fn guidance(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn how_to_search() -> String {
    format!(
        r#"Find tool names with {SEARCH_TOOL}({{ "query": "what you want to do" }}), then run one with {CALL_TOOL}({{ "name": "...", "arguments": {{...}} }})."#
    )
}

fn unknown_tool(name: &str) -> Value {
    guidance(format!(
        "No tool named {} on this server. {}",
        stringify(&one_line(Some(&Value::String(name.to_owned())), 100)),
        how_to_search()
    ))
}

fn without_keywords(schema: &Value, keywords: &[&str], depth: usize, at: usize) -> Value {
    let map = match schema {
        Value::Array(list) => {
            return Value::Array(
                list.iter()
                    .map(|child| without_keywords(child, keywords, depth, at))
                    .collect(),
            );
        }
        Value::Object(map) => map,
        _ => return schema.clone(),
    };
    let mut copy = Map::new();
    for (key, value) in map {
        let key_name = key.as_str();
        if at >= depth && keywords.contains(&key_name) {
            continue;
        }
        let kept = match value {
            Value::Object(children) if SCHEMA_MAPS.contains(&key_name) => Value::Object(
                children
                    .iter()
                    .map(|(name, child)| {
                        (
                            name.clone(),
                            without_keywords(child, keywords, depth, at + 1),
                        )
                    })
                    .collect(),
            ),
            _ if SUBSCHEMA_LISTS.contains(&key_name) || SCHEMA_CHILDREN.contains(&key_name) => {
                without_keywords(value, keywords, depth, at + 1)
            }
            _ => value.clone(),
        };
        copy.insert(key.clone(), kept);
    }
    Value::Object(copy)
}

struct SchemaFields<'a> {
    root: &'a Value,
    fields: Vec<Value>,
}

impl<'a> SchemaFields<'a> {
    fn visit(
        &mut self,
        start: Option<&'a Value>,
        prefix: &str,
        depth: usize,
        taken: &mut HashSet<String>,
    ) {
        let Some(node) = deref(self.root, start, taken).and_then(Value::as_object) else {
            return;
        };
        let Some(properties) = node.get("properties").and_then(Value::as_object) else {
            return;
        };
        if depth > 6 {
            return;
        }
        let required = required_keys(node);
        for (key, child) in properties {
            let path = bounded(
                &if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                },
                200,
            );
            let mut field = Map::new();
            field.insert("path".to_owned(), Value::String(path.clone()));
            field.insert(
                "type".to_owned(),
                Value::String(bounded(&type_text(Some(child), 0, self.root, 0), 200)),
            );
            if required.contains(key.as_str()) {
                field.insert("required".to_owned(), Value::Bool(true));
            }
            self.fields.push(Value::Object(field));
            let mut branch = taken.clone();
            let Some(value) = deref(self.root, Some(child), &mut branch).filter(|v| v.is_object())
            else {
                continue;
            };
            match value.get("items").filter(|items| items.is_object()) {
                Some(items) => {
                    self.visit(Some(items), &format!("{path}[]"), depth + 1, &mut branch)
                }
                None => self.visit(Some(value), &path, depth + 1, &mut branch),
            }
        }
    }
}

fn js_key_order(value: Value) -> Value {
    match value {
        Value::Array(list) => Value::Array(list.into_iter().map(js_key_order).collect()),
        Value::Object(map) => {
            let mut indexed: Vec<(usize, String, Value)> = Vec::new();
            let mut named: Vec<(String, Value)> = Vec::new();
            for (key, child) in map {
                match array_index(&key) {
                    Some(index) => indexed.push((index, key, js_key_order(child))),
                    None => named.push((key, js_key_order(child))),
                }
            }
            indexed.sort_by_key(|(index, _, _)| *index);
            Value::Object(
                indexed
                    .into_iter()
                    .map(|(_, key, child)| (key, child))
                    .chain(named)
                    .collect(),
            )
        }
        other => other,
    }
}

pub enum Called {
    Run { name: String, arguments: Value },
    Answer(Value),
}

pub const INSTRUCTIONS_CHARS: usize = 2_000;
const ABOUT_CHARS: usize = 400;
pub const SELECTION_EXCLUDES: &str =
    "Tool selection excludes this tool. Check the bot's Access settings.";

fn excluded() -> Value {
    json!({ "content": [{ "type": "text", "text": SELECTION_EXCLUDES }], "isError": true })
}

/// Whose tools a directory lists, in the words its search tool introduces itself with.
#[derive(Clone, Copy, Default)]
pub struct DirectoryContext<'a> {
    pub server: &'a str,
    pub title: Option<&'a str>,
    pub instructions: Option<&'a str>,
}

pub struct ToolDirectory {
    tools: Vec<Value>,
    index: HashMap<String, usize>,
    withheld: HashSet<String>,
}

impl ToolDirectory {
    /// `tools` are objects with a non-blank string `name`; a later tool with a name already taken is dropped.
    pub fn new(tools: Vec<Value>) -> Self {
        let mut directory = Self {
            tools: Vec::new(),
            index: HashMap::new(),
            withheld: HashSet::new(),
        };
        for tool in tools {
            let name = tool_name(&tool).to_owned();
            if !directory.index.contains_key(&name) {
                directory.index.insert(name, directory.tools.len());
                directory.tools.push(js_key_order(tool));
            }
        }
        directory
    }

    /// The server's tools the bot's selection leaves out: asked for by name, they are refused rather than unknown.
    pub fn withholding(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.withheld = names
            .into_iter()
            .filter(|name| !self.index.contains_key(name))
            .collect();
        self
    }

    pub fn tools(&self) -> &[Value] {
        &self.tools
    }

    pub fn has(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn listed(&self, context: DirectoryContext) -> Vec<Value> {
        let title = context
            .title
            .filter(|title| *title != context.server)
            .map(|title| format!(" ({})", one_line(Some(&json!(title)), 80)))
            .unwrap_or_default();
        let who = format!("the \"{}\" MCP server{title}", context.server);
        let about = context
            .instructions
            .map(|text| one_line(Some(&json!(text)), ABOUT_CHARS))
            .filter(|about| !about.is_empty())
            .map(|about| format!("\nAbout this server: {about}"))
            .unwrap_or_default();
        let name_field = json!({ "type": "string", "description": format!("The tool's exact name, as {SEARCH_TOOL} gave it.") });
        vec![
            json!({
                "name": SEARCH_TOOL,
                "description": format!(
                    "Search the {} tools of {who}. There are too many to list, so find the one you need here: say what you want to do in a few words. Each match comes with what it does and its input fields. Run a match with {CALL_TOOL}.\nAreas (tools in each): {}.{about}",
                    self.tools.len(),
                    area_summary(&self.tools, AREAS_CHARS)
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "What you want to do, in a few words." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": SEARCH_LIMIT_MAX as u64, "description": format!("How many matches to return. Default {SEARCH_LIMIT_DEFAULT}.") },
                    },
                    "required": ["query"],
                    "additionalProperties": false,
                },
                "annotations": { "readOnlyHint": true },
            }),
            json!({
                "name": DESCRIBE_TOOL,
                "description": format!("Get the exact description and input schema of one tool of {who}. Use it when a match's input fields are cut short or you need their exact types."),
                "inputSchema": { "type": "object", "properties": { "name": name_field }, "required": ["name"], "additionalProperties": false },
                "annotations": { "readOnlyHint": true },
            }),
            json!({
                "name": CALL_TOOL,
                "description": format!("Run one tool of {who} by its exact name, with its input as arguments, and get its result. Find the name with {SEARCH_TOOL} first; every tool it finds stays available here."),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": name_field,
                        "arguments": { "type": "object", "description": "The tool's input, matching its input fields.", "additionalProperties": true },
                    },
                    "required": ["name"],
                    "additionalProperties": false,
                },
            }),
        ]
    }

    pub fn search(&self, args: Option<&Value>) -> Value {
        let query = args
            .and_then(|args| args.get("query"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_matches(is_js_space);
        let raw_limit = args.and_then(|args| args.get("limit"));
        if query.is_empty()
            || utf16_len(query) > QUERY_CHARS
            || raw_limit.is_some_and(|limit| !limit.is_number())
        {
            return guidance(format!(
                r#"{SEARCH_TOOL} needs {{ "query": "a few words", "limit"?: a number from 1 to {SEARCH_LIMIT_MAX} }}. Say what you want to do, for example "list payments"."#
            ));
        }
        let limit = raw_limit
            .and_then(Value::as_f64)
            .unwrap_or(SEARCH_LIMIT_DEFAULT)
            .floor()
            .clamp(1.0, SEARCH_LIMIT_MAX) as usize;
        let matches: Vec<Value> = ranked(query, &self.tools, limit)
            .into_iter()
            .map(|tool| {
                let mut found = Map::new();
                found.insert("name".to_owned(), tool["name"].clone());
                let described = tool
                    .get("description")
                    .filter(|description| !description.is_null())
                    .or_else(|| tool.get("title"));
                found.insert(
                    "description".to_owned(),
                    Value::String(one_line(described, DESCRIPTION_CHARS)),
                );
                found.insert(
                    "input".to_owned(),
                    Value::String(input_signature(tool.get("inputSchema"))),
                );
                let hint = |name: &str| {
                    tool.get("annotations")
                        .and_then(Value::as_object)
                        .and_then(|annotations| annotations.get(name))
                        == Some(&Value::Bool(true))
                };
                if hint("readOnlyHint") {
                    found.insert("readOnly".to_owned(), Value::Bool(true));
                } else if hint("destructiveHint") {
                    found.insert("destructive".to_owned(), Value::Bool(true));
                }
                Value::Object(found)
            })
            .collect();
        let next = if matches.is_empty() {
            format!(
                "Nothing matched. Try other words, or one of these areas: {}.",
                area_summary(&self.tools, 600)
            )
        } else {
            format!(
                r#"Run one with {CALL_TOOL}({{ "name": "...", "arguments": {{...}} }}). {DESCRIBE_TOOL} gives a tool's exact input schema when its input is cut short."#
            )
        };
        guidance(stringify(&json!({ "matches": matches, "next": next })))
    }

    fn named(&self, name: &str) -> Option<&Value> {
        self.index.get(name).map(|at| &self.tools[*at])
    }

    pub fn describe(&self, args: Option<&Value>) -> Value {
        let Some(name) = args
            .and_then(|args| args.get("name"))
            .and_then(Value::as_str)
        else {
            return guidance(format!(
                r#"{DESCRIBE_TOOL} needs {{ "name": "the tool's exact name" }}. {}"#,
                how_to_search()
            ));
        };
        if self.withheld.contains(name) {
            return excluded();
        }
        let Some(tool) = self.named(name) else {
            return unknown_tool(name);
        };
        let given = |key: &str| tool.get(key).filter(|value| !value.is_null());
        let schema = given("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object" }));
        let mut definition = Map::new();
        definition.insert("name".to_owned(), tool["name"].clone());
        if let Some(title) = tool.get("title") {
            definition.insert("title".to_owned(), title.clone());
        }
        definition.insert(
            "description".to_owned(),
            given("description").cloned().unwrap_or_else(|| json!("")),
        );
        definition.insert("inputSchema".to_owned(), schema.clone());
        if let Some(annotations) = tool.get("annotations") {
            definition.insert("annotations".to_owned(), annotations.clone());
        }
        let whole = stringify(&definition);
        if whole.len() <= DESCRIBE_BYTES {
            return guidance(whole);
        }
        for step in &COMPACTIONS {
            let mut smaller = definition.clone();
            smaller.insert(
                "inputSchema".to_owned(),
                without_keywords(&schema, step.keywords, step.depth, 0),
            );
            smaller.insert("compacted".to_owned(), json!(step.note));
            let compacted = stringify(&smaller);
            if compacted.len() <= DESCRIBE_BYTES {
                return guidance(compacted);
            }
        }
        let mut walk = SchemaFields {
            root: &schema,
            fields: Vec::new(),
        };
        walk.visit(Some(&schema), "", 0, &mut HashSet::new());
        let fields = walk.fields;
        let outline = |kept: usize| {
            let mut outline = Map::new();
            outline.insert("name".to_owned(), json!(bounded(name, 200)));
            outline.insert(
                "description".to_owned(),
                json!(one_line(tool.get("description"), 4_000)),
            );
            outline.insert("fields".to_owned(), json!(fields[..kept]));
            if kept < fields.len() {
                outline.insert("moreFields".to_owned(), json!(fields.len() - kept));
            }
            outline.insert("compacted".to_owned(), json!("This schema is too large to show whole: these are its fields, their types and which are required."));
            stringify(&outline)
        };
        let mut kept = fields.len();
        while kept > 0 && outline(kept).len() > DESCRIBE_BYTES {
            kept = (kept as f64 * 0.9).floor() as usize;
        }
        guidance(outline(kept))
    }

    pub fn call(&self, args: Option<&Value>) -> Called {
        let name = args
            .and_then(|args| args.get("name"))
            .and_then(Value::as_str);
        let input = args.and_then(|args| args.get("arguments"));
        let (Some(name), true) = (name, input.is_none_or(Value::is_object)) else {
            return Called::Answer(guidance(format!(
                r#"{CALL_TOOL} needs {{ "name": "the tool's exact name", "arguments"?: {{...}} }}. {}"#,
                how_to_search()
            )));
        };
        if self.withheld.contains(name) {
            return Called::Answer(excluded());
        }
        let Some(tool) = self.named(name) else {
            return Called::Answer(unknown_tool(name));
        };
        let given = input.cloned().unwrap_or_else(|| json!({}));
        if let Some(problems) = argument_problems(tool.get("inputSchema"), &given) {
            return Called::Answer(guidance(stringify(&json!({
                "problems": problems,
                "input": input_signature(tool.get("inputSchema")),
                "next": format!("Nothing was run. Call {CALL_TOOL} again with arguments that fit, or ask {DESCRIBE_TOOL} for the exact schema."),
            }))));
        }
        Called::Run {
            name: name.to_owned(),
            arguments: input.cloned().unwrap_or_else(|| json!({})),
        }
    }
}
