//! A skill the owner runs by typing its `/name` (shared/skill-command.ts). The conversation keeps the words as typed;
//! only what Pi reads names the skill's file.

use std::collections::HashMap;
use std::sync::LazyLock;

use omb_gate::json::is_js_space;
use regress::Regex;
use serde_json::Value;

use crate::skills::is_name;

const SETUP: &str = "\n\nYou cannot change your own profile in this app. When you know enough, write the name, title, description and standing instructions in your reply, each ready to paste into this bot's settings.";
const BUILT_IN: [&str; 6] = ["goal", "setup", "burst", "btw", "byb", "refine"];

fn regex(source: &str) -> Regex {
    Regex::new(source).expect("a fixed pattern compiles")
}

static LEADING: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^/([a-z0-9\-]+)(?:[.,;:!?)]+(?=\s|$))?(?:\s+|$)([\s\S]*)$"));
static FENCE: LazyLock<Regex> = LazyLock::new(|| regex(r"^ {0,3}(`{3,}|~{3,})([^\r]*)"));
static CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?:^|\s)/([a-z0-9\-]+)(?=$|\s|[.,;:!?)]+(?:$|\s))"));
static TICKS: LazyLock<Regex> = LazyLock::new(|| regex(r"`+|\n[ \t]*(?=\n)"));

fn hide(code: &str) -> String {
    let hidden = code.chars().map(|c| if c == '\n' { c } else { '\0' });
    hidden.collect()
}

/// A run of backticks closes at the next run as long in the same paragraph.
fn without_inline(text: &str) -> String {
    let runs: Vec<_> = TICKS.find_iter(text).map(|found| found.range()).collect();
    let mut closers: HashMap<usize, usize> = HashMap::new();
    let mut next: HashMap<usize, usize> = HashMap::new();
    for (at, run) in runs.iter().enumerate().rev() {
        if !text[run.clone()].starts_with('`') {
            next.clear();
            continue;
        }
        if let Some(closer) = next.insert(run.len(), at) {
            closers.insert(at, closer);
        }
    }
    let (mut out, mut from, mut at) = (String::new(), 0, 0);
    while at < runs.len() {
        if let Some(&closer) = closers.get(&at) {
            out.push_str(&text[from..runs[at].start]);
            out.push_str(&hide(&text[runs[at].start..runs[closer].end]));
            from = runs[closer].end;
            at = closer;
        }
        at += 1;
    }
    out + &text[from..]
}

fn without_code(text: &str) -> String {
    let mut fence = String::new();
    let lines = text.split('\n').map(|line| {
        let found = FENCE.find(line);
        let part = |n| {
            found
                .as_ref()
                .and_then(|found| found.group(n))
                .map_or("", |at| &line[at])
        };
        let (run, rest) = (part(1), part(2));
        if !fence.is_empty() {
            let closes = run.starts_with(&fence[..1]) && run.len() >= fence.len();
            if closes && rest.trim_matches(is_js_space).is_empty() {
                fence.clear();
            }
            return hide(line);
        }
        if run.is_empty() || (run.starts_with('`') && rest.contains('`')) {
            let indented = line.starts_with("    ") || line.starts_with('\t');
            return if indented {
                hide(line)
            } else {
                line.to_owned()
            };
        }
        fence = run.to_owned();
        hide(line)
    });
    let lines: Vec<String> = lines.collect();
    without_inline(&lines.join("\n"))
}

fn leading(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches(is_js_space);
    let found = LEADING.find(text)?;
    let part = |n| &text[found.group(n).expect("the pattern has two groups")];
    Some((part(1), part(2)))
}

/// Whether a skill can be called as `/name` (`offersSkillCommand` in shared/skill-command.ts).
pub fn is_offered(name: &str) -> bool {
    is_name(name) && !BUILT_IN.contains(&name)
}

/// The skills the owner pinned, as saved; a name nobody can call is left out.
pub fn pinned(config: &Value) -> Vec<&str> {
    let mut pinned = Vec::new();
    let names = config["pinnedSkills"].as_array().into_iter().flatten();
    for name in names.filter_map(Value::as_str) {
        if is_offered(name) && !pinned.contains(&name) {
            pinned.push(name);
        }
    }
    pinned
}

/// What Pi reads for a command of the app's own that asks for work (server/burst/command.ts and server/setup-mode.ts).
/// Pi has no tool here for either, so it is told how to do without.
pub fn built_in(text: &str) -> Option<String> {
    let (name, request) = leading(text)?;
    let request = request.trim_matches(is_js_space);
    let (asked, how) = match (name, request) {
        ("burst", "") => ("The person used /burst without a request. Ask them, in one short line, what they want done in parts.".to_owned(), ""),
        ("burst", _) => (
            format!("The person used /burst for this request: {request}"),
            "\n\nThis app cannot run the parts in threads of their own. Split it into one item per independent part yourself, do them one after another now, and end with one merged result.",
        ),
        ("setup", "") => ("Set yourself up. Ask me what you need to know, then propose your configuration.".to_owned(), SETUP),
        ("setup", _) => (format!("Set yourself up for this job: {request}"), SETUP),
        _ => return None,
    };
    Some(asked + how)
}

/// The names called, in order and once each, whether or not there is such a skill.
pub fn called(text: &str) -> Vec<String> {
    let blank = without_code(text);
    let first = leading(text).map(|(name, _)| name.to_owned());
    let others = CALL
        .find_iter(&blank)
        .filter_map(|found| Some(blank[found.group(1)?].to_owned()));
    let mut names: Vec<String> = Vec::new();
    for name in first.into_iter().chain(others) {
        if is_offered(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// What Pi reads for the message. `files` is the SKILL.md of each skill the bot has.
pub fn expand(text: &str, files: &HashMap<String, String>) -> String {
    let mut names = called(text);
    names.retain(|name| files.contains_key(name));
    let read = |name: &String| Value::from(files[name].as_str());
    let (lead, request) = match &names[..] {
        [] => return text.to_owned(),
        [name] => (
            format!(
                "The user ran your {name} skill with /{name}. Read {} with your file tools and follow it for this turn.",
                read(name)
            ),
            leading(text)
                .filter(|(first, _)| first == name)
                .map_or(text, |(_, request)| request),
        ),
        names => {
            let typed: Vec<String> = names.iter().map(|name| format!("/{name}")).collect();
            let each = names
                .iter()
                .map(|name| format!("{} for /{name}", read(name)));
            let each: Vec<String> = each.collect();
            (
                format!(
                    "The user ran {} of your skills with {}. Read {} with your file tools and follow each for this turn.",
                    names.len(),
                    typed.join(", "),
                    each.join(", ")
                ),
                text,
            )
        }
    };
    let request = request.trim_matches(is_js_space);
    if request.is_empty() {
        return format!("{lead} There is no further request, so run it as the skill describes.");
    }
    let which = if names.len() == 1 { "the" } else { "a" };
    format!("{lead} Where {which} skill says {{input}}, use the request.\n\nRequest: {request}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_as_the_node_server_writes_it() {
        let cases: Value = serde_json::from_str(include_str!("commands.vectors.json"))
            .expect("the vectors are JSON");
        let files: HashMap<String, String> =
            serde_json::from_value(cases["files"].clone()).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            assert_eq!(Value::from(called(text)), case["called"], "{text:?}");
            assert_eq!(
                expand(text, &files),
                case["read"].as_str().unwrap(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_apps_own_commands_ask_for_work() {
        let said = built_in("/burst  do it ").unwrap();
        assert!(said.starts_with("The person used /burst for this request: do it\n"));
        assert!(built_in("/setup").unwrap().starts_with("Set yourself up. "));
        for text in ["/deslop", "burst", "/Users/a/b", "a /burst"] {
            assert_eq!(built_in(text), None, "{text}");
        }
    }
}
