//! What a tool call leaves in the conversation (server/tool-summary.ts, redactSecrets in server/redact.ts and
//! narrateTool in server/tts/speech-text.ts). Security: everything is masked before it is cut, so half a key never
//! slips past the shapes redaction knows.

use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space, utf16_len};
use regress::Regex;
use serde_json::{Map, Value};

use crate::held::Held;

const SUMMARY_MAX: usize = 200;
const ERROR_MAX: usize = 500;
const PREVIEW_MAX: usize = 6_000;
const OMITTED: &str = "[additional data omitted]";

fn regex(source: &str) -> Regex {
    Regex::with_flags(source, "i").expect("a fixed pattern compiles")
}

static SECRET_KEY: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"token|secret|password|passwd|cookie|authorization|api.?key|(^|[_.-])keys?$")
});
static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^omb_gate_upstream$|^omb_gate_config_|token|secret|password|passwd|apikey|api_key|authorization|auth_token|(^|[_.-])keys?$",
    )
});
static BINARY_URL: LazyLock<Regex> = LazyLock::new(|| regex(r"^data:[^,\s]+;base64,"));
static BREAKS: LazyLock<Regex> = LazyLock::new(|| regex(r"\s*[\r\n]+\s*"));
static DIRECTORIES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?:[A-Za-z0-9_.@-]+/)+([A-Za-z0-9_.-]+\.[A-Za-z0-9_]{1,6})\b"));

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// JavaScript's `text.replace(pattern, ...)` for every match.
fn replace(text: &str, pattern: &Regex, with: impl Fn(&regress::Match) -> String) -> String {
    let (mut out, mut last) = (String::new(), 0);
    for found in pattern.find_iter(text) {
        out.push_str(&text[last..found.start()]);
        out.push_str(&with(&found));
        last = found.end();
    }
    out.push_str(&text[last..]);
    out
}

fn cut(held: &Held, text: &str, limit: usize) -> String {
    cut_at(trimmed(&held.redact(text)), limit).to_owned()
}

/// The one line a shell command is shown as.
pub fn command_summary(held: &Held, args: &Value) -> Option<String> {
    let command = args.get("command")?.as_str()?;
    Some(cut(
        held,
        &replace(command, &BREAKS, |_| " ".into()),
        SUMMARY_MAX,
    ))
}

fn structured(text: &str) -> Option<Value> {
    trimmed(text)
        .starts_with(['[', '{'])
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

fn is_error(key: &str, value: &Value) -> bool {
    key.get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case("error"))
        && matches!(value, Value::String(_) | Value::Array(_) | Value::Object(_))
}

fn secret_keys_out(item: &Value, depth: usize) -> Value {
    match item {
        Value::Array(items) if depth <= 12 => items
            .iter()
            .map(|child| secret_keys_out(child, depth + 1))
            .collect(),
        Value::Object(members) if depth <= 12 => members
            .iter()
            .map(|(key, child)| {
                let child = if SECRET_KEY.find(key).is_some() {
                    "[redacted]".into()
                } else {
                    secret_keys_out(child, depth + 1)
                };
                (key.clone(), child)
            })
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

/// A failed call's error is the cause the model must read, so it is kept where the rest is left out.
fn error_text(held: &Held, value: &Value) -> String {
    let parsed = value.as_str().and_then(structured);
    let text = match parsed.as_ref().unwrap_or(value) {
        Value::String(text) => text.clone(),
        other => pretty(&redact_values(held, &secret_keys_out(other, 0), 0), None),
    };
    cut(held, &text, ERROR_MAX)
}

fn find_error(members: &Map<String, Value>, depth: usize) -> Option<&Value> {
    if depth > 12 {
        return None;
    }
    let shown = || {
        members
            .iter()
            .take(40)
            .filter(|(key, _)| SECRET_KEY.find(key).is_none())
    };
    if let Some((_, child)) = shown().find(|(key, child)| is_error(key, child)) {
        return Some(child);
    }
    shown().find_map(|(_, child)| find_error(child.as_object()?, depth + 1))
}

struct Budget<'a> {
    held: &'a Held,
    items: i32,
    text: usize,
}

impl Budget<'_> {
    fn bounded(&mut self, item: &Value, depth: usize) -> Value {
        self.items -= 1;
        if self.items < 0 || depth > 6 {
            return match item.as_object().and_then(|members| find_error(members, 0)) {
                Some(error) => {
                    let mut left = Map::new();
                    left.insert("error".into(), error_text(self.held, error).into());
                    left.insert("…".into(), OMITTED.into());
                    left.into()
                }
                None => OMITTED.into(),
            };
        }
        match item {
            Value::String(text) => {
                let length = utf16_len(text);
                if length > self.text {
                    return "[large content omitted]".into();
                }
                if BINARY_URL.find(text).is_some() {
                    return "[binary content omitted]".into();
                }
                if let Some(parsed) = structured(text) {
                    return self.bounded(&parsed, depth + 1);
                }
                self.text -= length;
                item.clone()
            }
            Value::Array(items) => {
                let mut kept: Vec<Value> = items
                    .iter()
                    .take(40)
                    .map(|child| self.bounded(child, depth + 1))
                    .collect();
                if items.len() > 40 {
                    kept.push("[additional items omitted]".into());
                }
                kept.into()
            }
            Value::Object(members) => {
                let mut kept = Map::new();
                for (key, child) in members.iter().take(40) {
                    let binary = ["data", "base64", "blob"]
                        .iter()
                        .any(|name| key.eq_ignore_ascii_case(name));
                    let child = if SECRET_KEY.find(key).is_some() {
                        "[redacted]".into()
                    } else if is_error(key, child) {
                        error_text(self.held, child).into()
                    } else if binary && child.is_string() {
                        "[binary content omitted]".into()
                    } else {
                        self.bounded(child, depth + 1)
                    };
                    kept.insert(key.clone(), child);
                }
                if members.len() > 40 {
                    kept.insert("…".into(), "[additional fields omitted]".into());
                }
                kept.into()
            }
            other => other.clone(),
        }
    }
}

pub fn is_secret_name(name: &str) -> bool {
    SECRET_NAME.find(name).is_some()
}

fn masked_if_secret(held: &Held, name: &str, value: &str) -> String {
    if is_secret_name(name) {
        omb_gate::redact::mask(value)
    } else {
        held.redact(value)
    }
}

fn redact_values(held: &Held, input: &Value, depth: usize) -> Value {
    match input {
        Value::String(text) => held.redact(text).into(),
        Value::Array(items) if depth <= 12 => items
            .iter()
            .map(|item| {
                let named = item.get("name").and_then(Value::as_str);
                match (named, item.get("value").and_then(Value::as_str)) {
                    (Some(name), Some(value)) => {
                        let mut entry = item.clone();
                        entry["value"] = masked_if_secret(held, name, value).into();
                        entry
                    }
                    _ => redact_values(held, item, depth + 1),
                }
            })
            .collect(),
        Value::Object(members) if depth <= 12 => members
            .iter()
            .map(|(key, value)| {
                let value = match value.as_str() {
                    Some(text) if is_secret_name(key) => omb_gate::redact::mask(text).into(),
                    _ => redact_values(held, value, depth + 1),
                };
                (key.clone(), value)
            })
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

/// `JSON.stringify(value)`, or with `Some("")` as `JSON.stringify(value, null, 2)`.
fn pretty(value: &Value, indent: Option<&str>) -> String {
    let inner = indent.map(|indent| format!("{indent}  "));
    let around = |open: char, close: char, parts: Vec<String>| match (indent, &inner) {
        (Some(outer), Some(inner)) if !parts.is_empty() => format!(
            "{open}\n{inner}{}\n{outer}{close}",
            parts.join(&format!(",\n{inner}"))
        ),
        _ => format!("{open}{}{close}", parts.join(",")),
    };
    let gap = if indent.is_some() { " " } else { "" };
    match value {
        Value::Number(number) => ryu_js::Buffer::new()
            .format(number.as_f64().unwrap_or_default())
            .to_owned(),
        Value::Array(items) => around(
            '[',
            ']',
            items
                .iter()
                .map(|item| pretty(item, inner.as_deref()))
                .collect(),
        ),
        Value::Object(members) => around(
            '{',
            '}',
            members
                .iter()
                .map(|(key, item)| {
                    let item = pretty(item, inner.as_deref());
                    format!("{}:{gap}{item}", Value::from(key.as_str()))
                })
                .collect(),
        ),
        other => other.to_string(),
    }
}

/// The arguments or the result of a call, as the conversation keeps them.
pub fn preview(held: &Held, value: &Value) -> Option<String> {
    let mut budget = Budget {
        held,
        items: 200,
        text: 256_000,
    };
    let safe = redact_values(held, &budget.bounded(value, 0), 0);
    let text = match safe {
        Value::String(text) => text,
        other => pretty(&other, Some("")),
    };
    if trimmed(&text).is_empty() || text == "{}" || text == "[]" {
        return None;
    }
    if utf16_len(&text) > PREVIEW_MAX {
        return Some(format!(
            "{}\n[… preview shortened]",
            cut_at(&text, PREVIEW_MAX)
        ));
    }
    Some(text)
}

/// What a voice says while the tool runs.
pub fn spoken(tool: &str) -> Option<String> {
    let name = tool
        .strip_prefix("mcp__")
        .and_then(|rest| {
            let (server, name) = rest.split_once('_')?;
            let name = name.strip_prefix('_')?;
            (!server.is_empty()).then_some(name)
        })
        .unwrap_or(tool);
    let name = trimmed(name);
    let bare = name.to_lowercase();
    if name.is_empty() || bare.starts_with("auto-approved:") || bare.starts_with("error:") {
        return None;
    }
    let phrase = match bare.as_str() {
        "bash" | "shell" | "terminal" | "run_command" | "execute" | "computer_exec" => {
            "running a command"
        }
        "read" | "read_file" | "view" => "reading a file",
        "write" | "create_file" => "writing a file",
        "edit" | "apply_patch" | "str_replace" | "multiedit" => "editing a file",
        "grep" | "search" | "glob" | "find" => "searching",
        "web_search" | "websearch" => "searching the web",
        "web_fetch" | "webfetch" | "fetch" => "reading a page",
        "screenshot" => "looking at the screen",
        "click" | "type_text" | "press_key" | "scroll" | "computer_batch" => "using the computer",
        "open_url" => "opening a page",
        "list_bots" => "checking who's around",
        "trigger" => "working on an automation",
        "trigger_info" => "checking automations",
        "delete_trigger" => "deleting an automation",
        "ask_bot" => "asking a teammate",
        _ => {
            let short = replace(name, &DIRECTORIES, |found| {
                name[found.group(1).expect("the pattern has one group")].to_owned()
            });
            let short = cut_at(&short, 40);
            let plain = |c: char| c.is_ascii_alphanumeric() || "_ .:/-".contains(c);
            return (!short.is_empty() && short.chars().all(plain))
                .then(|| format!("running {short}"));
        }
    };
    Some(phrase.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_past_the_budget_is_left_out() {
        let input = serde_json::json!({ "big": "z".repeat(256_001), "next": "kept" });
        let kept = preview(&Held::default(), &input).unwrap();
        assert!(kept.contains("[large content omitted]") && kept.contains("kept"));
    }

    #[test]
    fn reads_as_the_node_server_writes_it() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("tool_text.vectors.json"))
            .expect("the vectors are JSON");
        for case in cases {
            let input = &case["input"];
            assert_eq!(
                preview(&Held::default(), input).as_deref(),
                case["preview"].as_str(),
                "{input}"
            );
            assert_eq!(
                command_summary(&Held::default(), input).as_deref(),
                case["summary"].as_str(),
                "{input}"
            );
        }
    }
}
