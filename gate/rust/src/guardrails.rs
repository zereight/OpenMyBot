use std::{borrow::Cow, collections::HashSet};

use regress::Regex;
use serde_json::{Map, Value};

use crate::{
    json::{stringified_len, utf16_len},
    scope::{agents_call_identities, is_server_name},
};

const MAX_RULES: usize = 64;
const MAX_ID_LENGTH: usize = 64;
const MAX_TOOLS_PER_RULE: usize = 32;
const MAX_SELECTOR_LENGTH: usize = 256;
const MAX_WILDCARDS: usize = 4;
const MAX_PATTERNS_PER_LIST: usize = 32;
const MAX_PATTERN_LENGTH: usize = 256;
const MAX_FIELDS_PER_RULE: usize = 32;
const MAX_MESSAGE_LENGTH: usize = 500;
const MAX_EXAMPLES_PER_LIST: usize = 16;
const MAX_EXAMPLE_LENGTH: usize = 2000;
const MAX_WALK_DEPTH: usize = 12;
const MAX_WALK_NODES: usize = 512;

const NATIVE_ALIASES: [(&str, &[&str]); 5] = [
    (
        "shell",
        &[
            "bash",
            "powershell",
            "monitor",
            "exec_command",
            "shell",
            "shell_command",
            "local_shell",
            "run_command",
            "terminal",
            "write_stdin",
        ],
    ),
    (
        "edit",
        &[
            "edit",
            "multiedit",
            "notebookedit",
            "apply_patch",
            "search_replace",
            "str_replace",
            "patch_file",
        ],
    ),
    (
        "write",
        &[
            "write",
            "write_file",
            "create_file",
            "notebookedit",
            "apply_patch",
        ],
    ),
    ("read", &["read", "read_file", "view_image"]),
    ("web", &["webfetch", "websearch", "web_search", "fetch_url"]),
];
const SELF_PROTECTED_ALIASES: [&str; 3] = ["shell", "edit", "write"];

/// The tool a call names: one of the engine's own, or one an MCP server offers.
#[derive(Clone, Copy)]
pub enum Tool<'a> {
    Native(&'a str),
    Mcp { server: &'a str, name: &'a str },
}

impl Tool<'_> {
    /// The tool as rule selectors name it: `native:<name>` or `mcp:<server>:<name>`.
    pub fn label(&self) -> String {
        match self {
            Tool::Native(name) => format!("native:{name}"),
            Tool::Mcp { server, name } => format!("mcp:{server}:{name}"),
        }
    }
}

/// The tool a hook's wire name means: `mcp__<server>__<name>` is an MCP server's, anything else the engine's own.
pub fn parse_raw_tool_identity(tool_name: &str) -> Tool<'_> {
    tool_name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .filter(|(server, name)| is_server_name(server) && !name.is_empty())
        .map_or(Tool::Native(tool_name), |(server, name)| Tool::Mcp {
            server,
            name,
        })
}

enum Selector {
    Any,
    Native(String),
    Mcp {
        server: Option<String>,
        pattern: String,
    },
}

enum Pattern {
    Contains(String),
    Regex(Regex),
}

struct Match {
    patterns: Vec<Pattern>,
    all: Vec<Pattern>,
    exclude: Vec<Pattern>,
    fields: Vec<String>,
}

pub struct Rule {
    pub id: String,
    pub message: String,
    enabled: bool,
    logs: bool,
    tools: Vec<Selector>,
    matcher: Option<Match>,
}

fn js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

fn strict_control(text: &str) -> bool {
    text.chars().any(|ch| ch <= '\u{1f}' || ch == '\u{7f}')
}

fn message_control(text: &str) -> bool {
    text.chars()
        .any(|ch| ch <= '\u{8}' || ('\u{b}'..='\u{1f}').contains(&ch) || ch == '\u{7f}')
}

fn valid_pattern_segment(segment: &str) -> bool {
    !js_trim(segment).is_empty()
        && utf16_len(segment) <= MAX_SELECTOR_LENGTH
        && !strict_control(segment)
        && segment.matches('*').count() <= MAX_WILDCARDS
}

fn parse_selector(selector: &str) -> Option<Selector> {
    if utf16_len(selector) > MAX_SELECTOR_LENGTH || strict_control(selector) {
        return None;
    }
    if selector == "*" {
        return Some(Selector::Any);
    }
    if let Some(pattern) = selector.strip_prefix("native:") {
        return valid_pattern_segment(pattern).then(|| Selector::Native(pattern.to_owned()));
    }
    if selector == "mcp:*" {
        return Some(Selector::Mcp {
            server: None,
            pattern: "*".into(),
        });
    }
    let (server, pattern) = selector.strip_prefix("mcp:")?.split_once(':')?;
    ((server == "*" || is_server_name(server)) && valid_pattern_segment(pattern)).then(|| {
        Selector::Mcp {
            server: (server != "*").then(|| server.to_owned()),
            pattern: pattern.to_owned(),
        }
    })
}

fn has_unsafe_regex_construct(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        let rest = &chars[index + 1..];
        if *ch == '\\'
            && (rest.first().is_some_and(|next| ('1'..='9').contains(next))
                || rest.starts_with(&['k', '<']))
        {
            return true;
        }
        if *ch == '(' && (rest.starts_with(&['?', '<', '=']) || rest.starts_with(&['?', '<', '!']))
        {
            return true;
        }
    }
    let (mut in_class, mut escaped) = (false, false);
    let mut group_has_quantifier: Vec<bool> = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => group_has_quantifier.push(false),
            ')' => {
                let had_inner = group_has_quantifier.pop().unwrap_or(false);
                let quantified = matches!(chars.get(index + 1), Some('+' | '*' | '{'));
                if had_inner && quantified {
                    return true;
                }
                if (had_inner || quantified)
                    && let Some(outer) = group_has_quantifier.last_mut()
                {
                    *outer = true;
                }
            }
            '+' | '*' | '{' => {
                if let Some(group) = group_has_quantifier.last_mut() {
                    *group = true;
                }
            }
            _ => {}
        }
    }
    false
}

fn pattern_list(
    value: &Value,
    regex: bool,
    label: &str,
) -> Result<(Vec<Pattern>, Vec<String>), String> {
    let list = value
        .as_array()
        .filter(|list| !list.is_empty() && list.len() <= MAX_PATTERNS_PER_LIST)
        .ok_or_else(|| {
            format!(
                "Guardrail {label} must be a non-empty list of up to {MAX_PATTERNS_PER_LIST} patterns."
            )
        })?;
    let mut seen = HashSet::new();
    let mut patterns = Vec::new();
    let mut raw_list = Vec::new();
    for raw in list {
        let text = raw
            .as_str()
            .filter(|text| {
                !js_trim(text).is_empty()
                    && utf16_len(text) <= MAX_PATTERN_LENGTH
                    && !strict_control(text)
            })
            .ok_or_else(|| format!("Guardrail {label} contains an invalid pattern."))?;
        let pattern = if regex {
            Pattern::Regex(
                (!has_unsafe_regex_construct(text))
                    .then(|| Regex::with_flags(text, "i").ok())
                    .flatten()
                    .ok_or_else(|| {
                        format!("Guardrail {label} contains an invalid or unsafe regex pattern.")
                    })?,
            )
        } else {
            Pattern::Contains(text.to_lowercase())
        };
        if seen.insert(text) {
            patterns.push(pattern);
            raw_list.push(text.to_owned());
        }
    }
    Ok((patterns, raw_list))
}

fn field_name(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

#[derive(PartialEq, Eq, Hash)]
struct CanonicalMatch {
    regex: bool,
    patterns: Vec<String>,
    all_patterns: Vec<String>,
    exclude_patterns: Vec<String>,
    fields: Vec<String>,
}

#[derive(PartialEq, Eq, Hash)]
struct CanonicalSignature {
    tools: Vec<String>,
    matcher: Option<CanonicalMatch>,
}

struct ParsedMatch {
    matcher: Match,
    json: Value,
    canonical: CanonicalMatch,
}

fn sorted(mut list: Vec<String>) -> Vec<String> {
    list.sort();
    list
}

fn parse_match(value: &Value) -> Result<ParsedMatch, String> {
    let record = value
        .as_object()
        .ok_or("Guardrail match must be an object.")?;
    if let Some(key) = record.keys().find(|key| {
        ![
            "kind",
            "patterns",
            "allPatterns",
            "excludePatterns",
            "fields",
        ]
        .contains(&key.as_str())
    }) {
        return Err(format!("Unknown guardrail match field: {key}."));
    }
    let (regex, explicit_kind) = match record.get("kind") {
        None => (false, None),
        Some(Value::Null) => (false, Some("contains")),
        Some(Value::String(kind)) if kind == "contains" => (false, Some("contains")),
        Some(Value::String(kind)) if kind == "regex" => (true, Some("regex")),
        Some(_) => return Err("Guardrail match.kind must be \"contains\" or \"regex\".".into()),
    };
    let list = |key: &str| {
        record
            .get(key)
            .map(|value| pattern_list(value, regex, &format!("match.{key}")))
            .transpose()
    };
    let (patterns, raw_patterns) = list("patterns")?.unzip();
    let (all, raw_all) = list("allPatterns")?.unzip();
    let patterns = patterns.unwrap_or_default();
    let all = all.unwrap_or_default();
    if patterns.is_empty() && all.is_empty() {
        return Err("Guardrail match requires patterns or allPatterns.".into());
    }
    let (exclude, raw_exclude) = list("excludePatterns")?.unzip();
    let exclude = exclude.unwrap_or_default();
    let mut fields: Vec<String> = Vec::new();
    let has_fields = record.contains_key("fields");
    if let Some(value) = record.get("fields") {
        let list = value
            .as_array()
            .filter(|list| !list.is_empty() && list.len() <= MAX_FIELDS_PER_RULE)
            .ok_or_else(|| {
                format!("Guardrail match.fields must list 1 to {MAX_FIELDS_PER_RULE} field names.")
            })?;
        for raw in list {
            let field = raw
                .as_str()
                .map(js_trim)
                .filter(|field| field_name(field))
                .ok_or("Guardrail match.fields contains an invalid field path.")?;
            if !fields.iter().any(|seen| seen == field) {
                fields.push(field.to_owned());
            }
        }
    }
    let mut json = Map::new();
    if let Some(kind) = explicit_kind {
        json.insert("kind".into(), Value::String(kind.into()));
    }
    if let Some(list) = &raw_patterns {
        json.insert("patterns".into(), list.clone().into());
    }
    if let Some(list) = &raw_all {
        json.insert("allPatterns".into(), list.clone().into());
    }
    if let Some(list) = &raw_exclude {
        json.insert("excludePatterns".into(), list.clone().into());
    }
    if has_fields {
        json.insert("fields".into(), fields.clone().into());
    }
    let canonical = CanonicalMatch {
        regex,
        patterns: sorted(raw_patterns.unwrap_or_default()),
        all_patterns: sorted(raw_all.unwrap_or_default()),
        exclude_patterns: sorted(raw_exclude.unwrap_or_default()),
        fields: sorted(fields.clone()),
    };
    Ok(ParsedMatch {
        matcher: Match {
            patterns,
            all,
            exclude,
            fields,
        },
        json: Value::Object(json),
        canonical,
    })
}

enum Example {
    Command(String),
    Call { tool: String, input: Value },
}

impl Example {
    fn to_json(&self) -> Value {
        match self {
            Self::Command(text) => Value::String(text.clone()),
            Self::Call { tool, input } => {
                let mut map = Map::new();
                map.insert("tool".into(), Value::String(tool.clone()));
                map.insert("input".into(), input.clone());
                Value::Object(map)
            }
        }
    }

    fn shown(&self) -> String {
        match self {
            Self::Command(text) => serde_json::to_string(text).expect("string serializes"),
            Self::Call { tool, input } => {
                format!(
                    "{tool} {}",
                    serde_json::to_string(input).expect("object serializes")
                )
            }
        }
    }
}

struct ParsedExamples {
    deny: Vec<Example>,
    allow: Vec<Example>,
    json: Value,
}

fn parse_example(raw: &Value) -> Option<Example> {
    match raw {
        Value::String(text) => (!js_trim(text).is_empty()
            && utf16_len(text) <= MAX_EXAMPLE_LENGTH
            && !message_control(text))
        .then(|| Example::Command(text.clone())),
        Value::Object(call) => {
            if !call.keys().all(|key| key == "tool" || key == "input") {
                return None;
            }
            let tool = call.get("tool").and_then(Value::as_str)?;
            if js_trim(tool).is_empty()
                || utf16_len(tool) > MAX_SELECTOR_LENGTH
                || strict_control(tool)
            {
                return None;
            }
            let input = call.get("input")?;
            if !input.is_object() || stringified_len(input) > MAX_EXAMPLE_LENGTH {
                return None;
            }
            Some(Example::Call {
                tool: js_trim(tool).to_owned(),
                input: input.clone(),
            })
        }
        _ => None,
    }
}

fn parse_examples(value: &Value, has_fields: bool) -> Result<ParsedExamples, String> {
    let record = value
        .as_object()
        .filter(|record| record.keys().all(|key| key == "deny" || key == "allow"))
        .ok_or("Guardrail examples must be an object with \"deny\" and/or \"allow\" lists.")?;
    let mut deny = Vec::new();
    let mut allow = Vec::new();
    let mut json = Map::new();
    for side in ["deny", "allow"] {
        let Some(list) = record.get(side) else {
            continue;
        };
        let list = list
            .as_array()
            .filter(|list| !list.is_empty() && list.len() <= MAX_EXAMPLES_PER_LIST)
            .ok_or_else(|| {
                format!(
                    "Guardrail examples.{side} must list 1 to {MAX_EXAMPLES_PER_LIST} examples."
                )
            })?;
        let mut parsed = Vec::with_capacity(list.len());
        let mut json_list = Vec::with_capacity(list.len());
        for raw in list {
            if raw.is_string() && has_fields {
                return Err(format!(
                    "Guardrail examples.{side} must be {{\"tool\",\"input\"}} calls when match.fields is set, so each example fills the fields the rule reads."
                ));
            }
            let example = parse_example(raw).ok_or_else(|| {
                format!(
                    "Guardrail examples.{side} has an invalid example: use a command string or a {{\"tool\",\"input\"}} call."
                )
            })?;
            json_list.push(example.to_json());
            parsed.push(example);
        }
        json.insert(side.into(), Value::Array(json_list));
        if side == "deny" {
            deny = parsed;
        } else {
            allow = parsed;
        }
    }
    if json.is_empty() {
        return Err("Guardrail examples need a \"deny\" or \"allow\" list.".into());
    }
    Ok(ParsedExamples {
        deny,
        allow,
        json: Value::Object(json),
    })
}

struct ParsedRule {
    rule: Rule,
    json: Value,
    signature: CanonicalSignature,
    examples: Option<ParsedExamples>,
}

fn parse_normalized(value: Option<&Value>) -> Result<Vec<ParsedRule>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let list = value
        .as_array()
        .ok_or("Tool guardrails must be a list of rules.")?;
    if list.len() > MAX_RULES {
        return Err(format!(
            "At most {MAX_RULES} tool guardrail rules are allowed."
        ));
    }
    let mut rules: Vec<ParsedRule> = Vec::new();
    for entry in list {
        let entry = entry
            .as_object()
            .ok_or("Each tool guardrail rule must be an object.")?;
        if let Some(key) = entry.keys().find(|key| {
            ![
                "id", "enabled", "mode", "tools", "match", "examples", "message",
            ]
            .contains(&key.as_str())
        }) {
            return Err(format!("Unknown tool guardrail field: {key}."));
        }
        let id = js_trim(
            entry
                .get("id")
                .and_then(Value::as_str)
                .ok_or("Each tool guardrail rule requires a string id.")?,
        );
        if id.is_empty() || utf16_len(id) > MAX_ID_LENGTH || strict_control(id) {
            return Err("Tool guardrail rule id must be 1 to 64 printable characters.".into());
        }
        if rules.iter().any(|parsed| parsed.rule.id == id) {
            return Err(format!("Duplicate tool guardrail rule id: {id}."));
        }
        let enabled = match entry.get("enabled") {
            None => true,
            Some(Value::Bool(enabled)) => *enabled,
            Some(_) => return Err(format!("Guardrail \"{id}\" enabled must be a boolean.")),
        };
        let logs = match entry.get("mode") {
            None => false,
            Some(Value::String(mode)) if mode == "enforce" => false,
            Some(Value::String(mode)) if mode == "log" => true,
            Some(_) => {
                return Err(format!(
                    "Guardrail \"{id}\" mode must be \"enforce\" or \"log\"."
                ));
            }
        };
        let raw_tools = entry
            .get("tools")
            .and_then(Value::as_array)
            .filter(|tools| !tools.is_empty() && tools.len() <= MAX_TOOLS_PER_RULE)
            .ok_or_else(|| {
                format!("Guardrail \"{id}\" must specify 1 to {MAX_TOOLS_PER_RULE} tool selectors.")
            })?;
        let mut seen_tools = HashSet::new();
        let mut tools = Vec::new();
        let mut tool_names = Vec::new();
        for raw in raw_tools {
            let trimmed = raw
                .as_str()
                .map(js_trim)
                .ok_or_else(|| format!("Guardrail \"{id}\" has an invalid tool selector."))?;
            let selector = parse_selector(trimmed)
                .ok_or_else(|| format!("Guardrail \"{id}\" has an invalid tool selector."))?;
            if seen_tools.insert(trimmed) {
                tools.push(selector);
                tool_names.push(trimmed.to_owned());
            }
        }
        let parsed_match = entry
            .get("match")
            .map(parse_match)
            .transpose()
            .map_err(|error| format!("Guardrail \"{id}\": {error}"))?;
        let examples = match entry.get("examples") {
            None => None,
            Some(examples) => {
                let has_fields = parsed_match
                    .as_ref()
                    .is_some_and(|m| !m.matcher.fields.is_empty());
                Some(
                    parse_examples(examples, has_fields)
                        .map_err(|error| format!("Guardrail \"{id}\": {error}"))?,
                )
            }
        };
        let message = js_trim(
            entry
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("Guardrail \"{id}\" requires a message."))?,
        );
        if message.is_empty() || utf16_len(message) > MAX_MESSAGE_LENGTH || message_control(message)
        {
            return Err(format!(
                "Guardrail \"{id}\" message must be 1 to {MAX_MESSAGE_LENGTH} characters."
            ));
        }
        let mut json = Map::new();
        json.insert("id".into(), Value::String(id.to_owned()));
        if !enabled {
            json.insert("enabled".into(), Value::Bool(false));
        }
        if logs {
            json.insert("mode".into(), Value::String("log".into()));
        }
        json.insert("tools".into(), tool_names.clone().into());
        let (matcher, canonical_match) = match parsed_match {
            Some(parsed) => {
                json.insert("match".into(), parsed.json);
                (Some(parsed.matcher), Some(parsed.canonical))
            }
            None => (None, None),
        };
        if let Some(examples) = &examples {
            json.insert("examples".into(), examples.json.clone());
        }
        json.insert("message".into(), Value::String(message.to_owned()));
        rules.push(ParsedRule {
            rule: Rule {
                id: id.to_owned(),
                message: message.to_owned(),
                enabled,
                logs,
                tools,
                matcher,
            },
            json: Value::Object(json),
            signature: CanonicalSignature {
                tools: sorted(tool_names),
                matcher: canonical_match,
            },
            examples,
        });
    }
    Ok(rules)
}

pub fn parse_tool_guardrails(value: Option<&Value>) -> Result<Vec<Rule>, String> {
    parse_normalized(value).map(|rules| rules.into_iter().map(|parsed| parsed.rule).collect())
}

pub fn normalize_tool_guardrails(value: Option<&Value>) -> Result<Option<Value>, String> {
    let rules = parse_normalized(value)?;
    Ok((!rules.is_empty())
        .then(|| Value::Array(rules.into_iter().map(|parsed| parsed.json).collect())))
}

fn example_matches(rule: &Rule, example: &Example) -> bool {
    match example {
        Example::Command(text) => rule
            .matcher
            .as_ref()
            .is_none_or(|matcher| matches_arguments(matcher, &Value::String(text.clone()))),
        Example::Call { tool, input } => {
            let identity = parse_raw_tool_identity(tool);
            rule.tools
                .iter()
                .any(|selector| selects(selector, identity, input))
                && rule
                    .matcher
                    .as_ref()
                    .is_none_or(|matcher| matches_arguments(matcher, input))
        }
    }
}

pub fn tool_guardrail_example_failures(value: Option<&Value>) -> Result<Option<String>, String> {
    let rules = parse_normalized(value)?;
    let mut failures = Vec::new();
    for parsed in &rules {
        let Some(examples) = &parsed.examples else {
            continue;
        };
        for example in &examples.deny {
            if !example_matches(&parsed.rule, example) {
                failures.push(format!(
                    "\"{}\" lets deny example {} through",
                    parsed.rule.id,
                    example.shown()
                ));
            }
        }
        for example in &examples.allow {
            if example_matches(&parsed.rule, example) {
                failures.push(format!(
                    "\"{}\" blocks allow example {}",
                    parsed.rule.id,
                    example.shown()
                ));
            }
        }
    }
    Ok((!failures.is_empty()).then(|| {
        format!(
            "Guardrail examples disagree with their rules: {}. Fix the match or the example.",
            failures.join("; ")
        )
    }))
}

pub fn tool_guardrails_widens(previous: Option<&Value>, next: Option<&Value>) -> bool {
    let Ok(after) = parse_normalized(next) else {
        return false;
    };
    let Ok(before) = parse_normalized(previous) else {
        return true;
    };
    let before_enforced: Vec<CanonicalSignature> = before
        .into_iter()
        .filter(|parsed| parsed.rule.enabled && !parsed.rule.logs)
        .map(|parsed| parsed.signature)
        .collect();
    if before_enforced.is_empty() {
        return false;
    }
    let after_signatures: HashSet<CanonicalSignature> = after
        .into_iter()
        .filter(|parsed| parsed.rule.enabled && !parsed.rule.logs)
        .map(|parsed| parsed.signature)
        .collect();
    before_enforced
        .iter()
        .any(|signature| !after_signatures.contains(signature))
}

fn matches_glob(pattern: &str, candidate: &str) -> bool {
    let (pattern, value) = (pattern.to_lowercase(), candidate.to_lowercase());
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return pattern == value;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if !value.starts_with(parts[0]) {
        return false;
    }
    let mut cursor = parts[0].len();
    for part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        let Some(found) = value[cursor..].find(part) else {
            return false;
        };
        cursor += found + part.len();
    }
    let tail = parts[parts.len() - 1];
    tail.is_empty() || (value.len() >= cursor + tail.len() && value.ends_with(tail))
}

fn array_index(key: &str) -> Option<u32> {
    let canonical =
        key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
    key.parse::<u32>()
        .ok()
        .filter(|index| canonical && !key.is_empty() && *index < u32::MAX)
}

/// The order `Object.entries` gives after `JSON.parse`: keys that are array indices first, ascending.
fn js_entries(record: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u32, (&String, &Value))> = Vec::new();
    let mut named = Vec::new();
    for entry in record {
        match array_index(entry.0) {
            Some(index) => indexed.push((index, entry)),
            None => named.push(entry),
        }
    }
    indexed.sort_by_key(|(index, _)| *index);
    indexed
        .into_iter()
        .map(|(_, entry)| entry)
        .chain(named)
        .collect()
}

/// `String(number)` for a number `JSON.parse` read.
fn js_number_text(number: &serde_json::Number) -> String {
    let value = number.as_f64().unwrap_or(f64::NAN);
    if value == 0.0 {
        return "0".into();
    }
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').expect("{:e} writes an exponent");
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let (count, point) = (
        digits.len() as i32,
        exponent.parse::<i32>().expect("an exponent") + 1,
    );
    let body = if (count..=21).contains(&point) {
        format!("{digits}{}", "0".repeat((point - count) as usize))
    } else if (1..=21).contains(&point) {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    } else if (-5..=0).contains(&point) {
        format!("0.{}{digits}", "0".repeat(-point as usize))
    } else {
        let sign = if point > 0 { '+' } else { '-' };
        let fraction = if count > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        format!("{}{fraction}e{sign}{}", &digits[..1], (point - 1).abs())
    };
    if value < 0.0 {
        format!("-{body}")
    } else {
        body
    }
}

struct Walk<'a> {
    texts: Vec<Cow<'a, str>>,
    nodes: usize,
}

impl<'a> Walk<'a> {
    fn all_strings(&mut self, value: &'a Value, depth: usize) {
        if value.is_null() || depth > MAX_WALK_DEPTH || self.nodes >= MAX_WALK_NODES {
            return;
        }
        self.nodes += 1;
        match value {
            Value::String(text) if !text.is_empty() => self.texts.push(text.into()),
            Value::Array(items) => {
                for item in items {
                    self.all_strings(item, depth + 1);
                }
            }
            Value::Object(record) => {
                for (_, nested) in js_entries(record) {
                    self.all_strings(nested, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn primitive_or_strings(&mut self, value: &'a Value, depth: usize) {
        if value.is_null() || depth > MAX_WALK_DEPTH || self.nodes >= MAX_WALK_NODES {
            return;
        }
        match value {
            Value::Number(number) => self.texts.push(js_number_text(number).into()),
            Value::Bool(flag) => self.texts.push(flag.to_string().into()),
            _ => self.all_strings(value, depth),
        }
    }

    fn dot_path(&mut self, value: &'a Value, segments: &[&str], index: usize) {
        if value.is_null() || self.nodes >= MAX_WALK_NODES {
            return;
        }
        self.nodes += 1;
        if index >= segments.len() {
            return self.primitive_or_strings(value, 0);
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    self.dot_path(item, segments, index);
                }
            }
            Value::Object(record) => {
                let target = segments[index].to_lowercase();
                for (key, nested) in js_entries(record) {
                    if key.to_lowercase() == target {
                        self.dot_path(nested, segments, index + 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn key_recursive(&mut self, value: &'a Value, target: &str, depth: usize) {
        if value.is_null() || depth > MAX_WALK_DEPTH || self.nodes >= MAX_WALK_NODES {
            return;
        }
        self.nodes += 1;
        match value {
            Value::Array(items) => {
                for item in items {
                    self.key_recursive(item, target, depth + 1);
                }
            }
            Value::Object(record) => {
                for (key, nested) in js_entries(record) {
                    if key.to_lowercase() == target {
                        self.primitive_or_strings(nested, depth + 1);
                    } else {
                        self.key_recursive(nested, target, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

fn match_text(input: &Value, fields: &[String]) -> String {
    let mut walk = Walk {
        texts: Vec::new(),
        nodes: 0,
    };
    if fields.is_empty() {
        walk.all_strings(input, 0);
    }
    for field in fields {
        if field.contains('.') {
            walk.dot_path(input, &field.split('.').collect::<Vec<_>>(), 0);
        } else {
            walk.key_recursive(input, &field.to_lowercase(), 0);
        }
    }
    walk.texts.join("\n")
}

fn pattern_matches(pattern: &Pattern, text: &str, lowered: &str) -> bool {
    match pattern {
        Pattern::Contains(needle) => lowered.contains(needle.as_str()),
        Pattern::Regex(regex) => regex.find(text).is_some(),
    }
}

fn matches_arguments(matcher: &Match, input: &Value) -> bool {
    let text = match_text(input, &matcher.fields);
    if text.is_empty() {
        return false;
    }
    let lowered = text.to_lowercase();
    let hit = |pattern: &Pattern| pattern_matches(pattern, &text, &lowered);
    !matcher.exclude.iter().any(hit)
        && matcher.all.iter().all(hit)
        && (matcher.patterns.is_empty() || matcher.patterns.iter().any(hit))
}

fn matches_native_pattern(pattern: &str, tool_name: &str) -> bool {
    if matches_glob(pattern, tool_name) {
        return true;
    }
    let (pattern, name) = (pattern.to_lowercase(), tool_name.to_lowercase());
    NATIVE_ALIASES
        .iter()
        .any(|(alias, members)| *alias == pattern && members.contains(&name.as_str()))
}

fn selects(selector: &Selector, tool: Tool, input: &Value) -> bool {
    match (selector, tool) {
        (Selector::Any, _) => true,
        (Selector::Native(pattern), Tool::Native(name)) => matches_native_pattern(pattern, name),
        (Selector::Native(_), Tool::Mcp { .. }) | (Selector::Mcp { .. }, Tool::Native(_)) => false,
        (
            Selector::Mcp {
                server: wanted,
                pattern,
            },
            Tool::Mcp { server, name },
        ) => {
            if wanted.as_deref().is_some_and(|wanted| wanted != server) {
                return false;
            }
            let groups = if server == "agents" {
                agents_call_identities(name, Some(input))
            } else {
                vec![vec![name]]
            };
            groups
                .iter()
                .flatten()
                .any(|candidate| matches_glob(pattern, candidate))
        }
    }
}

fn first_match_index(matcher: Option<&Match>, text: &str) -> usize {
    let Some(matcher) = matcher else { return 0 };
    let lowered = text.to_lowercase();
    matcher
        .patterns
        .iter()
        .chain(&matcher.all)
        .find_map(|pattern| match pattern {
            Pattern::Contains(needle) => lowered
                .find(needle.as_str())
                .map(|at| utf16_len(&lowered[..at])),
            Pattern::Regex(regex) => regex
                .find(text)
                .map(|found| utf16_len(&text[..found.start()])),
        })
        .unwrap_or(0)
}

/// What a log-mode rule matched: the text it read and where its first pattern hit, in UTF-16 units.
pub struct Observation {
    pub rule_id: String,
    pub text: String,
    pub index: usize,
}

pub struct Verdict<'a> {
    pub blocking: Option<&'a Rule>,
    pub observed: Vec<Observation>,
}

/// Whether a call to one of the engine's shell, edit or write tools names a file the policy protects.
fn touches_protected_path(tool: Tool, input: &Value, protected_paths: &[String]) -> bool {
    let Tool::Native(name) = tool else {
        return false;
    };
    if !SELF_PROTECTED_ALIASES
        .iter()
        .any(|alias| matches_native_pattern(alias, name))
    {
        return false;
    }
    let text = match_text(input, &[]).replace('\\', "/").to_lowercase();
    protected_paths.iter().any(|path| {
        let path = js_trim(path).replace('\\', "/").to_lowercase();
        !path.is_empty() && text.contains(&path)
    })
}

/// The first enforced rule that matches a call, and every log-mode rule that matches it.
fn evaluate<'a>(rules: &'a [Rule], tool: Tool, input: &Value) -> Verdict<'a> {
    let mut verdict = Verdict {
        blocking: None,
        observed: Vec::new(),
    };
    for rule in rules.iter().filter(|rule| rule.enabled) {
        if (!rule.logs && verdict.blocking.is_some())
            || !rule
                .tools
                .iter()
                .any(|selector| selects(selector, tool, input))
            || !rule
                .matcher
                .as_ref()
                .is_none_or(|matcher| matches_arguments(matcher, input))
        {
            continue;
        }
        if rule.logs {
            let fields = rule
                .matcher
                .as_ref()
                .map_or(&[][..], |matcher| &matcher.fields);
            let text = match_text(input, fields);
            let index = first_match_index(rule.matcher.as_ref(), &text);
            verdict.observed.push(Observation {
                rule_id: rule.id.clone(),
                text,
                index,
            });
        } else {
            verdict.blocking = Some(rule);
        }
    }
    verdict
}

pub fn format_block(rule_id: &str, message: &str) -> String {
    format!("Blocked by bot guardrail ({rule_id}): {message}")
}

pub struct LogTarget {
    pub bot_id: String,
    pub dir: String,
}

pub struct Policy {
    pub rules: Vec<Rule>,
    pub log: Option<LogTarget>,
    protected_paths: Vec<String>,
    self_protection: Rule,
}

impl Policy {
    pub fn new(rules: Vec<Rule>, protected_paths: Vec<String>, log: Option<LogTarget>) -> Self {
        Policy {
            rules,
            log,
            protected_paths,
            self_protection: Rule {
                id: "guardrail-self-protection".into(),
                message: "Modifying OpenMyBot guardrail policy files is not allowed.".into(),
                enabled: true,
                logs: false,
                tools: Vec::new(),
                matcher: None,
            },
        }
    }

    /// What the policy says about a call: its own files are protected first, then its rules are read.
    pub fn evaluate(&self, tool: Tool, input: &Value) -> Verdict<'_> {
        if touches_protected_path(tool, input, &self.protected_paths) {
            return Verdict {
                blocking: Some(&self.self_protection),
                observed: Vec::new(),
            };
        }
        evaluate(&self.rules, tool, input)
    }
}

/// The policy file the server wrote for a turn, read again for every call.
pub fn read_policy_file(path: &str) -> Result<Policy, String> {
    let raw: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or("Guardrail policy file could not be read.")?;
    let rules = parse_tool_guardrails(raw.get("rules"))?;
    if !rules.iter().any(|rule| rule.enabled) {
        return Err("Guardrail policy file has no active rules.".into());
    }
    let protected_paths = raw
        .get("protectedPaths")
        .and_then(Value::as_array)
        .and_then(|paths| {
            paths
                .iter()
                .map(|path| path.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
        })
        .ok_or("Guardrail policy file has invalid protected paths.")?;
    let log = match raw.get("log") {
        None => None,
        Some(target) => {
            let text = |key: &str| {
                target
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            };
            let (Some(bot_id), Some(dir)) = (text("botId"), text("dir")) else {
                return Err("Guardrail policy file has an invalid log target.".into());
            };
            Some(LogTarget { bot_id, dir })
        }
    };
    Ok(Policy::new(rules, protected_paths, log))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn normalize_matches_node_rules_and_keeps_example_order() {
        assert_eq!(normalize_tool_guardrails(None).unwrap(), None);
        assert_eq!(normalize_tool_guardrails(Some(&json!([]))).unwrap(), None);
        assert!(normalize_tool_guardrails(Some(&json!(null))).is_err());

        let normalized = normalize_tool_guardrails(Some(&json!([{
            "id": "  no-push ",
            "enabled": true,
            "mode": "enforce",
            "tools": [" native:shell ", "native:shell", "mcp:github:*"],
            "match": {
                "kind": null,
                "patterns": ["push", "push"],
                "fields": [" command ", "command"]
            },
            "examples": {
                "deny": [
                    {"tool": " Bash ", "input": {"command": "git push"}},
                    {"tool": "Bash", "input": {"command": "git push"}}
                ]
            },
            "message": "  Use omb-push. "
        }])))
        .unwrap()
        .unwrap();

        assert_eq!(
            normalized,
            json!([{
                "id": "no-push",
                "tools": ["native:shell", "mcp:github:*"],
                "match": {
                    "kind": "contains",
                    "patterns": ["push"],
                    "fields": ["command"]
                },
                "examples": {
                    "deny": [
                        {"tool": "Bash", "input": {"command": "git push"}},
                        {"tool": "Bash", "input": {"command": "git push"}}
                    ]
                },
                "message": "Use omb-push."
            }])
        );

        let log_rule = normalize_tool_guardrails(Some(&json!([{
            "id": "watch",
            "enabled": false,
            "mode": "log",
            "tools": ["*"],
            "message": "Watch."
        }])))
        .unwrap()
        .unwrap();
        assert_eq!(
            log_rule,
            json!([{
                "id": "watch",
                "enabled": false,
                "mode": "log",
                "tools": ["*"],
                "message": "Watch."
            }])
        );

        let too_long_tool = format!(" {} ", "a".repeat(MAX_SELECTOR_LENGTH));
        assert!(
            normalize_tool_guardrails(Some(&json!([{
                "id": "r",
                "tools": ["*"],
                "examples": { "deny": [{ "tool": too_long_tool, "input": {} }] },
                "message": "No."
            }])))
            .is_err()
        );
    }

    #[test]
    fn example_failures_match_node_checks_and_messages() {
        let direct_push =
            |examples: Value, extra_match: Option<Value>, enabled: bool, mode: &str| {
                let mut rule = json!({
                    "id": "no-direct-git-push",
                    "enabled": enabled,
                    "mode": mode,
                    "tools": ["native:shell"],
                    "match": extra_match.unwrap_or_else(|| json!({
                        "kind": "regex",
                        "patterns": ["(^|[;&|])\\s*[^;&|'\"]*\\bgit\\b[^;&|'\"]*\\spush\\b"]
                    })),
                    "examples": examples,
                    "message": "No."
                });
                if enabled {
                    rule.as_object_mut().unwrap().remove("enabled");
                }
                if mode == "enforce" {
                    rule.as_object_mut().unwrap().remove("mode");
                }
                json!([rule])
            };

        let ok = direct_push(
            json!({
                "deny": ["git push origin feat/x"],
                "allow": ["git stash list", "omb-push -u origin feat/x"]
            }),
            None,
            true,
            "enforce",
        );
        assert_eq!(tool_guardrail_example_failures(Some(&ok)).unwrap(), None);

        let bad = direct_push(
            json!({
                "deny": ["git pull"],
                "allow": ["git stash push -m wip"]
            }),
            None,
            true,
            "enforce",
        );
        assert_eq!(
            tool_guardrail_example_failures(Some(&bad))
                .unwrap()
                .as_deref(),
            Some(
                "Guardrail examples disagree with their rules: \"no-direct-git-push\" lets deny example \"git pull\" through; \"no-direct-git-push\" blocks allow example \"git stash push -m wip\". Fix the match or the example."
            )
        );

        let call_allow = direct_push(
            json!({
                "allow": [{
                    "tool": "Bash",
                    "input": { "command": "git log --oneline", "description": "Check commits before a push" }
                }]
            }),
            None,
            true,
            "enforce",
        );
        let msg = tool_guardrail_example_failures(Some(&call_allow))
            .unwrap()
            .unwrap();
        assert!(msg.contains(
            "blocks allow example Bash {\"command\":\"git log --oneline\",\"description\":\"Check commits before a push\"}"
        ));

        let on_command = json!({
            "kind": "regex",
            "patterns": ["\\bgit\\s+push\\b"],
            "fields": ["command"]
        });
        assert_eq!(
            tool_guardrail_example_failures(Some(&direct_push(
                json!({ "deny": [{ "tool": "Bash", "input": { "command": "git push" } }] }),
                Some(on_command.clone()),
                true,
                "enforce",
            )))
            .unwrap(),
            None
        );
        assert!(
            tool_guardrail_example_failures(Some(&direct_push(
                json!({ "deny": [{ "tool": "Read", "input": { "command": "git push" } }] }),
                Some(on_command),
                true,
                "enforce",
            )))
            .unwrap()
            .unwrap()
            .contains("lets deny example Read {\"command\":\"git push\"} through")
        );

        for (enabled, mode) in [(false, "enforce"), (true, "log")] {
            let disabled_or_log = direct_push(json!({ "deny": ["git pull"] }), None, enabled, mode);
            assert!(
                tool_guardrail_example_failures(Some(&disabled_or_log))
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn widens_matches_node_policy_and_fails_closed_on_corrupt_previous() {
        let base = json!({
            "id": "pr",
            "tools": ["native:shell"],
            "match": { "patterns": ["bitbucket.org"] },
            "message": "No."
        });
        let more = json!({ "id": "more", "tools": ["*"], "message": "No." });
        let disabled = json!({
            "id": "pr",
            "enabled": false,
            "tools": ["native:shell"],
            "match": { "patterns": ["bitbucket.org"] },
            "message": "No."
        });
        let log_copy = json!({
            "id": "pr",
            "mode": "log",
            "tools": ["native:shell"],
            "match": { "patterns": ["bitbucket.org"] },
            "message": "No."
        });

        assert!(!tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!([base, more]))
        ));
        assert!(!tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!([{
                "id": "pr",
                "tools": ["native:shell"],
                "match": { "patterns": ["bitbucket.org"] },
                "message": "Ask @PRCreator."
            }]))
        ));
        assert!(!tool_guardrails_widens(
            Some(&json!([disabled])),
            Some(&json!([base]))
        ));
        assert!(tool_guardrails_widens(
            Some(&json!([{ "id": "r" }])),
            Some(&json!([base]))
        ));
        assert!(tool_guardrails_widens(
            Some(&json!(null)),
            Some(&json!([base]))
        ));
        assert!(tool_guardrails_widens(Some(&json!(null)), None));
        assert!(tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!([]))
        ));
        assert!(tool_guardrails_widens(Some(&json!([base])), None));
        assert!(tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!([disabled]))
        ));
        assert!(tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!([log_copy]))
        ));
        assert!(!tool_guardrails_widens(
            Some(&json!([log_copy])),
            Some(&json!([base]))
        ));
        assert!(!tool_guardrails_widens(
            Some(&json!([log_copy])),
            Some(&json!([]))
        ));
        assert!(!tool_guardrails_widens(Some(&json!([log_copy])), None));
        assert!(!tool_guardrails_widens(
            Some(&json!([base])),
            Some(&json!({ "bad": true }))
        ));
    }
}
