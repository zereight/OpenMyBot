//! What a running tool call works on, in the status line's words (packages/phone-protocol/src/turn-progress.ts).
//! Security: everything is redacted before it is cut, and an environment assignment keeps its name, never its value.

use std::sync::LazyLock;

use omb_gate::json::{cut_at, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};

use crate::held::Held;

const TARGET_MAX: usize = 60;
const DETAIL_MAX: usize = 200;
const TAIL_LINES: usize = 2;
const TAIL_LINE_MAX: usize = 160;
const OUTPUT_READ: usize = 8 * 1024;
const PATH_WITHIN: usize = 4 * 1024;

fn regex(source: &str) -> Regex {
    Regex::new(source).expect("a fixed pattern compiles")
}

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(^|[\s;&|(`])([A-Za-z_][A-Za-z0-9_]*)=(?:"(?:[^"\\]|\\.)*"|'[^']*'|[^\s;&|)`]*)"#)
});
static ENV_LINE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^((?:export |declare -x |set )?[A-Za-z_][A-Za-z0-9_]*=).+$"));
static TERMINAL_CODE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])"));
static PATH: LazyLock<Regex> = LazyLock::new(|| regex(r#""path"\s*:\s*("(?:[^"\\]|\\.)*")"#));

fn activity(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "bash" => "command",
        "read" => "read",
        "write" => "write",
        "edit" => "edit",
        "grep" | "find" | "ls" => "search",
        _ => return None,
    })
}

fn shortened(text: &str, limit: usize) -> String {
    if utf16_len(text) <= limit {
        return text.to_owned();
    }
    format!("{}…", cut_at(text, limit - 1).trim_end())
}

fn one_line(text: &str) -> String {
    let spaced = text.replace(char::is_control, " ");
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn file_name(held: &Held, path: &str) -> Option<String> {
    let name = path.trim_end_matches('/').rsplit('/').next()?;
    let name = shortened(&one_line(&held.redact(name)), TARGET_MAX);
    (!name.is_empty()).then_some(name)
}

pub fn step(held: &Held, tool: &str, args: &Value) -> Option<Map<String, Value>> {
    let activity = activity(tool)?;
    let mut step = Map::new();
    step.insert("activity".into(), activity.into());
    let target = match activity {
        "command" => {
            let command = held.redact(args["command"].as_str()?);
            let command = one_line(&ASSIGNMENT.replace_all(&command, "$1$2=…"));
            let target = shortened(&command, TARGET_MAX);
            if target != command {
                step.insert("detail".into(), shortened(&command, DETAIL_MAX).into());
            }
            target
        }
        "search" => String::new(),
        _ => file_name(held, args["path"].as_str()?)?,
    };
    step.insert("target".into(), target.into());
    Some(step)
}

pub fn tail(held: &Held, output: &str) -> Vec<String> {
    let from = output.len().saturating_sub(OUTPUT_READ);
    let from = output.ceil_char_boundary(from);
    let recent = match from {
        0 => output,
        _ => output[from..]
            .split_once('\n')
            .map_or("", |(_, whole_lines)| whole_lines),
    };
    let recent = held.redact(&TERMINAL_CODE.replace_all(recent, ""));
    let mut lines: Vec<String> = recent
        .lines()
        .rev()
        .filter_map(|line| line.split('\r').rfind(|part| !part.trim().is_empty()))
        .map(|line| line.replace(char::is_control, ""))
        .filter(|line| !line.trim().is_empty())
        .take(TAIL_LINES)
        .map(|line| shortened(&ENV_LINE.replace(line.trim(), "$1…"), TAIL_LINE_MAX))
        .collect();
    lines.reverse();
    lines
}

#[derive(Default)]
pub struct Draft {
    call: String,
    tool: String,
    head: String,
    bytes: usize,
    file: Option<String>,
}

impl Draft {
    pub fn of(call: &str, tool: &str) -> Self {
        Self {
            call: call.to_owned(),
            tool: tool.to_owned(),
            ..Self::default()
        }
    }

    pub fn progress(&self) -> Option<Value> {
        let activity = activity(&self.tool)?;
        let mut told = json!({ "activity": activity, "itemId": self.call, "bytes": self.bytes });
        if let Some(file) = &self.file {
            told["file"] = file.as_str().into();
        }
        Some(told)
    }

    pub fn grew(&mut self, held: &Held, delta: &str) -> bool {
        let before = self.bytes / 1024;
        self.bytes += delta.len();
        if self.file.is_none() && self.head.len() < PATH_WITHIN {
            self.head.push_str(delta);
            self.file = PATH
                .find(&self.head)
                .and_then(|found| serde_json::from_str(&self.head[found.group(1)?]).ok())
                .and_then(|path: String| file_name(held, &path));
            if self.file.is_some() {
                return true;
            }
        }
        self.bytes / 1024 != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(tool: &str, args: Value) -> Value {
        step(&Held::default(), tool, &args).unwrap()["target"].clone()
    }

    #[test]
    fn a_command_never_shows_what_it_assigns() {
        let args = json!({ "command": "DB_URL='postgres://a b' X=1 cargo test\n --all" });
        assert_eq!(target("bash", args), "DB_URL=… X=… cargo test --all");
        assert_eq!(
            tail(&Held::default(), "ok\nexport DB_URL=postgres://a\n"),
            ["ok", "export DB_URL=…"]
        );
    }

    #[test]
    fn a_file_is_named_without_its_folder() {
        assert_eq!(
            target("edit", json!({ "path": "/Users/me/src/a.rs" })),
            "a.rs"
        );
        assert!(step(&Held::default(), "read", &json!({})).is_none());
    }

    #[test]
    fn output_reads_as_the_terminal_shows_it() {
        let held = Held::default();
        assert_eq!(
            tail(&held, "one\n\x1b[32mtwo\x1b[0m\n10%\r50%\r\n\n"),
            ["two", "50%"]
        );
        assert_eq!(tail(&held, &format!("{}\n끝", "가".repeat(9_000))), ["끝"]);
        assert!(tail(&held, "").is_empty());
    }

    #[test]
    fn a_draft_tells_its_file_once_and_then_each_kilobyte() {
        let held = Held::default();
        let mut draft = Draft::of("c", "write");
        assert!(!draft.grew(&held, r#"{"path":"/a/b"#));
        assert!(draft.grew(&held, r#".html","content":""#));
        assert!(!draft.grew(&held, "x"));
        assert!(draft.grew(&held, &"x".repeat(1024)));
        assert_eq!(draft.progress().unwrap()["file"], "b.html");
    }
}
