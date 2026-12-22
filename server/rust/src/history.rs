//! What Pi is told of a conversation it has no session for (`directContext` and `latestCompaction` in server/index.ts,
//! `selectReplay` in server/context-rebuild.ts, `digestPromptLine` in server/digest.ts and server/turn-context.ts).
//! Security: a line that carries a note on the Node server saying it is not the person's instruction is not ported, so
//! a conversation holding one is refused rather than replayed without the note.

use std::collections::HashMap;
use std::sync::LazyLock;

use omb_gate::json::is_js_space;
use regress::Regex;
use serde_json::{Map, Value};

use crate::notes;

const BUDGET: usize = 24_000 - 128;
const MESSAGES: usize = 40;
const DIGEST_BYTES: usize = 1_500;
const SHORTENED: &str =
    "\n[Text shortened for context; the original remains in this conversation.]";

const PERSON: [&str; 13] = [
    "id",
    "at",
    "parentId",
    "role",
    "kind",
    "text",
    "requestPending",
    "sendId",
    "requestCancelled",
    "queueId",
    "steered",
    "channelMode",
    "automated",
];
const ANSWER: [&str; 23] = [
    "id",
    "at",
    "parentId",
    "role",
    "kind",
    "text",
    "turnId",
    "itemId",
    "requestMessageId",
    "turnTerminal",
    "turnCompletedAt",
    "turnSucceeded",
    "sentInTurn",
    "attachments",
    "textCode",
    "textParams",
    "wait",
    "inbox",
    "setupOffer",
    "setupChoices",
    "setupChoicesUpdating",
    "media",
    "digest",
];

static CITATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<!--omb-citation-v1:[A-Za-z0-9_-]+-->\n?").expect("a fixed pattern compiles")
});

struct Line {
    person: bool,
    text: String,
}

fn uncited(text: &str) -> String {
    let (mut out, mut last) = (String::new(), 0);
    for found in CITATION.find_iter(text) {
        out.push_str(&text[last..found.start()]);
        last = found.end();
    }
    out.push_str(&text[last..]);
    out
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `contextText` in server/delta-context.ts.
fn said(message: &Value) -> String {
    let text = uncited(message["text"].as_str().unwrap_or_default());
    let spoken: Vec<&str> = message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|attachment| attachment["kind"] == "audio")
        .filter_map(|attachment| attachment["text"].as_str())
        .map(trimmed)
        .filter(|text| !text.is_empty())
        .collect();
    if spoken.is_empty() {
        return text;
    }
    let parts = [trimmed(&text)].into_iter().chain(spoken);
    parts
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn fit(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let marker = " […]";
    let mut bytes = marker.len();
    let mut out: String = text
        .chars()
        .take_while(|c| {
            bytes += c.len_utf8();
            bytes <= max
        })
        .collect();
    out.push_str(marker);
    out
}

/// `renderDigest` without its tag, on one line.
fn digest_line(digest: &Value, bot: &str) -> String {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let number = |value: &Value| value.as_u64().unwrap_or(0);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut parts = Vec::new();
    if !text(&digest["error"]).is_empty() {
        parts.push(format!("turn failed: {}", text(&digest["error"])));
    }
    let tools = list(&digest["tools"]);
    if !tools.is_empty() {
        let named: Vec<String> = tools
            .iter()
            .map(|tool| {
                let failed = number(&tool["failed"]);
                let failed = if failed > 0 {
                    format!(" ({failed} failed)")
                } else {
                    String::new()
                };
                format!(
                    "{} ×{}{failed}",
                    text(&tool["name"]),
                    number(&tool["count"])
                )
            })
            .collect();
        let mut line = format!("tools: {}", named.join(", "));
        let dropped = number(&digest["toolsDropped"]);
        if dropped > 0 {
            line.push_str(&format!(" +{dropped} more"));
        }
        if digest["hookCoverage"] == "preview" {
            line.push_str(" (from tool previews)");
        }
        parts.push(line);
    } else if digest["hookCoverage"] == "none" {
        parts.push("no tool activity observed in this turn".into());
    } else {
        parts.push("no tool calls".into());
    }
    if let Some(files) = digest.get("files").filter(|files| files.is_object()) {
        let mut named = Vec::new();
        for kind in ["changed", "added", "deleted"] {
            let paths: Vec<String> = list(&files[kind]).iter().map(text).collect();
            if !paths.is_empty() {
                named.push(format!("{kind} {}", paths.join(", ")));
            }
        }
        if number(&files["truncated"]) > 0 {
            named.push(format!("+{} more paths", number(&files["truncated"])));
        }
        parts.push(if named.is_empty() {
            "files: none changed".into()
        } else {
            format!("files: {}", named.join("; "))
        });
    }
    let memory = list(&digest["memory"]);
    if !memory.is_empty() {
        let named: Vec<String> = memory
            .iter()
            .map(|change| format!("{} {}", text(&change["kind"]), text(&change["path"])))
            .collect();
        parts.push(format!("memory: {}", named.join(", ")));
    }
    if number(&digest["memoryDropped"]) > 0 {
        parts.push(format!(
            "+{} more memory changes",
            number(&digest["memoryDropped"])
        ));
    }
    if !text(&digest["reply"]).is_empty() {
        parts.push(format!("reply: {}", text(&digest["reply"])));
    }
    let rendered = fit(format!("[digest] · {}", parts.join(" · ")), DIGEST_BYTES);
    let body = rendered.strip_prefix("[digest]").unwrap_or(&rendered);
    let words: Vec<&str> = body
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect();
    format!("[What {bot} did in an earlier turn: {}]", words.join(" "))
}

const TEAMMATE: [&str; 3] = ["from", "roomRequest", "peerAsk"];

/// The line of a message another bot had a hand in, with its note; `None` when no provider reads it.
fn teammate(message: &Value) -> Result<Option<Line>, String> {
    let request = &message["roomRequest"];
    let person = message["role"] == "user" || request["phase"] == "request";
    let line = |text: String| Ok(Some(Line { person, text }));
    if message["kind"] == "compaction" || message.get("automation").is_some() {
        return Err("an earlier message is one omb-server does not replay yet".into());
    }
    // The result itself is in the Node server's runtime records, which this server does not read.
    if request["phase"] == "result" {
        return line("[Teammate result withheld or no longer retained]".into());
    }
    if message["kind"] != "text" || said(message).is_empty() {
        return match message["kind"].as_str() {
            Some("widget" | "app" | "digest") => Err(
                "an earlier message from a teammate is one omb-server does not replay yet".into(),
            ),
            _ => Ok(None),
        };
    }
    if message.get("replyToId").is_some() {
        return Err(
            "an earlier message carries replyToId, which omb-server does not replay yet".into(),
        );
    }
    let text = said(message);
    let sender = |from: &str| message[from]["name"].as_str();
    if let Some(name) = sender("peerAsk") {
        return line(notes::delivered(name, &text));
    }
    let name = sender("from").unwrap_or("unknown teammate");
    if request["phase"] == "request" {
        line(notes::assigned(name, &text))
    } else if person {
        Err("an earlier message is one omb-server does not replay yet".into())
    } else {
        line(notes::report(name, &text))
    }
}

fn only(message: &Map<String, Value>, known: &[&str]) -> Result<(), String> {
    match message.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(format!(
            "an earlier message carries {key}, which omb-server does not replay yet"
        )),
        None => Ok(()),
    }
}

/// The lines of the open branch a provider reads.
fn lines(messages: &[Value], leaf: Option<&str>, bot: &str) -> Result<Vec<Line>, String> {
    let by_id: HashMap<&str, &Value> = messages
        .iter()
        .filter_map(|message| Some((message["id"].as_str()?, message)))
        .collect();
    let mut path = Vec::new();
    let mut at = leaf.and_then(|id| by_id.get(id));
    while let Some(message) = at
        && path.len() <= messages.len()
    {
        path.push(*message);
        at = message["parentId"].as_str().and_then(|id| by_id.get(id));
    }
    // The path runs newest first. Nothing before the newest "start fresh" divider is read (server/fresh-start.ts).
    let divider = |message: &&Value| {
        message["kind"] == "compaction" && message["compaction"]["fresh"] == true
    };
    if let Some(end) = path.iter().position(divider) {
        path.truncate(end);
    }
    let mut lines = Vec::new();
    for message in path.into_iter().rev() {
        let record = message.as_object().ok_or("a message is not an object")?;
        if TEAMMATE.iter().any(|key| record.contains_key(*key)) {
            lines.extend(teammate(message)?);
            continue;
        }
        let person = message["role"] == "user";
        let text = match message["kind"].as_str() {
            Some("text") => {
                only(record, if person { &PERSON } else { &ANSWER })?;
                said(message)
            }
            Some("digest") => {
                only(
                    record,
                    &[
                        "id",
                        "at",
                        "parentId",
                        "role",
                        "kind",
                        "text",
                        "digest",
                        "turnId",
                        "turnSucceeded",
                        "requestMessageId",
                    ],
                )?;
                digest_line(&message["digest"], bot)
            }
            Some("compaction") if message.get("engineCompaction").is_none() => {
                return Err(
                    "the conversation was compacted or started afresh, which is not ported".into(),
                );
            }
            Some("widget" | "app") if !said(message).is_empty() => {
                return Err(
                    "an earlier message is a card, which omb-server does not replay yet".into(),
                );
            }
            _ => continue,
        };
        if !text.is_empty() {
            lines.push(Line { person, text });
        }
    }
    Ok(lines)
}

fn prefix_bytes(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `boundedContextText`.
fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let notice = prefix_bytes(SHORTENED, limit);
    let remaining = limit.saturating_sub(notice.len());
    let head = prefix_bytes(text, remaining / 2);
    let mut start = text.len() - (remaining - head.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{head}{notice}{}", &text[start..])
}

/// The newest lines that fit, after a count of those that do not.
fn newest(lines: &[Line]) -> Vec<Line> {
    let mut available = BUDGET;
    let mut kept = Vec::new();
    for line in lines.iter().rev() {
        if kept.len() >= MESSAGES || available <= 16 {
            break;
        }
        let size = line.text.len() + 16;
        if size > available && !kept.is_empty() {
            break;
        }
        let text = if size > available {
            bounded(&line.text, available - 16)
        } else {
            line.text.clone()
        };
        available = available.saturating_sub(text.len() + 16);
        kept.push(Line {
            person: line.person,
            text,
        });
    }
    let dropped = lines.len() - kept.len();
    if dropped > 0 {
        kept.push(Line {
            person: false,
            text: format!("[{dropped} earlier messages omitted from this context; full history remains in the app.]"),
        });
    }
    kept.reverse();
    kept
}

/// Why Pi starts a session in a conversation that already has lines.
#[derive(Clone, Copy)]
pub enum Why {
    /// The person went back to another version of the conversation.
    Rewound,
    /// No session to resume. `had`: this engine left one here; `same`: it answered last.
    NoSession { had: bool, same: bool },
}

/// What goes before the person's words then; `None` when they go alone.
pub fn preamble(
    messages: &[Value],
    leaf: Option<&str>,
    bot: &str,
    why: Why,
) -> Result<Option<String>, String> {
    let lines = lines(messages, leaf, bot)?;
    let spoken = lines.iter().any(|line| line.person);
    let why = match why {
        Why::Rewound => {
            "[The user rewound this conversation (edited a message or switched to another version). Everything before this point was replaced by the following history:]"
        }
        Why::NoSession { had, same } if had && (same || !spoken) => {
            "[Your previous session for this conversation could not be resumed, so this is a new session. The conversation so far:]"
        }
        Why::NoSession { .. } if spoken => {
            "[You are joining this conversation mid-thread (the user switched this bot over to you). The conversation so far:]"
        }
        Why::NoSession { .. } => return Ok(None),
    };
    if lines.is_empty() {
        return Ok(None);
    }
    let mut out = format!("{why}\n\n");
    for line in newest(&lines) {
        let who = if line.person { "User" } else { "Assistant" };
        out.push_str(&format!("{who}: {}\n", line.text));
    }
    out.push_str("\n[Now reply to the user's latest message:]\n\n");
    Ok(Some(out))
}

/// The person's words as they follow a preamble.
pub fn after(preamble: &str, words: &str) -> String {
    format!("{preamble}{}", uncited(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_as_the_node_server_writes_it() {
        let cases: Value = serde_json::from_str(include_str!("history.vectors.json"))
            .expect("the vectors are JSON");
        for case in cases.as_array().unwrap() {
            let messages = case["messages"].as_array().unwrap();
            let leaf = messages.last().and_then(|message| message["id"].as_str());
            for (why, name) in [
                (
                    Why::NoSession {
                        had: false,
                        same: false,
                    },
                    "joined",
                ),
                (
                    Why::NoSession {
                        had: true,
                        same: true,
                    },
                    "lost",
                ),
                (Why::Rewound, "rewound"),
            ] {
                let before = preamble(messages, leaf, "Bot", why).unwrap();
                let told = before.map_or_else(|| "now".to_owned(), |before| after(&before, "now"));
                assert_eq!(
                    told,
                    case[name].as_str().unwrap(),
                    "{name} {}",
                    case["name"]
                );
            }
        }
    }

    #[test]
    fn a_teammates_line_is_never_replayed_as_the_persons_own() {
        for message in [
            serde_json::json!({ "role": "user", "kind": "text", "text": "do it", "peerAsk": { "name": "Ada" } }),
            serde_json::json!({ "role": "bot", "kind": "text", "text": "do it", "from": { "name": "Ada" } }),
            serde_json::json!({ "role": "bot", "kind": "text", "text": "do it", "from": { "name": "Ada" }, "roomRequest": { "phase": "request" } }),
        ] {
            let line = teammate(&message).unwrap().unwrap();
            assert!(
                line.text.starts_with("[From @Ada (bot) · "),
                "{}",
                line.text
            );
            assert!(line.text.contains("· information only — "), "{}", line.text);
        }
    }

    #[test]
    fn a_line_that_is_not_the_persons_own_stops_the_replay() {
        for (kind, role, member) in [
            ("text", "user", "aside"),
            ("text", "user", "relayed"),
            ("text", "user", "via"),
            ("text", "bot", "automation"),
            ("text", "bot", "somethingNew"),
            ("compaction", "bot", "compaction"),
        ] {
            let mut message =
                serde_json::json!({ "id": "a", "role": role, "kind": kind, "text": "x" });
            message[member] = serde_json::json!({});
            assert!(
                preamble(&[message], Some("a"), "Bot", Why::Rewound).is_err(),
                "{member}"
            );
        }
    }
}
