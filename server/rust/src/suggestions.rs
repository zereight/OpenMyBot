//! The one short line the owner might send next, offered in the empty message box (server/routes/suggested-reply.ts and
//! shared/suggested-reply.ts). Written by a small model of the bot's own provider or not at all, and never stored.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use hyper::StatusCode;
use omb_gate::json::{cut_at, is_js_space, utf16_len};
use regress::Regex;
use serde_json::{Value, json};

use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;
use crate::{admission, asides, history, pi_app};

const WAIT: Duration = Duration::from_secs(20);
const WORDS: usize = 12;
const CHARS: usize = 120;
/// What small models are called, the first the most wanted.
const SMALL: [&str; 6] = ["cheap", "haiku", "flash", "mini", "nano", "lite"];
/// What makes a line something the owner answers in place.
const IN_PLACE: [&str; 26] = [
    "card",
    "widget",
    "app",
    "connector",
    "secret",
    "signIn",
    "routineRun",
    "goalRun",
    "burst",
    "call",
    "setupOffer",
    "setupChoices",
    "setupChoicesPending",
    "setupRequest",
    "settingsCard",
    "setupSuggestion",
    "helperIntro",
    "helperFollowup",
    "savedSteps",
    "waitId",
    "waitRequest",
    "checkBack",
    "handoff",
    "bugReport",
    "serverCard",
    "webhookPost",
];

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn count(text: &str) -> usize {
    text.split(is_js_space)
        .filter(|word| !word.is_empty())
        .count()
}

#[derive(Debug, PartialEq)]
struct Exchange {
    asked: String,
    said: String,
    id: String,
}

/// The owner's last message and the finished, plain answer to it (`lastExchange`).
fn exchange(path: &[&Value]) -> Option<Exchange> {
    let set = |row: &Value, name: &str| !row[name].is_null() && row[name] != false;
    let own = |row: &&Value| row["role"] == "user" && row["kind"] == "text" && !set(row, "aside");
    let at = path.iter().rposition(own)?;
    let ask = path[at];
    let asked = trimmed(text(ask, "text"));
    if ["automated", "peerAsk", "from"]
        .iter()
        .any(|name| set(ask, name))
        || asked.is_empty()
    {
        return None;
    }
    let after = &path[at + 1..];
    let plain = |row: &&Value| {
        let quiet = ["text", "activity", "digest", "screen"].contains(&text(row, "kind"));
        let placed = IN_PLACE.iter().any(|name| set(row, name));
        row["role"] == "bot" && quiet && !placed
    };
    if !after.iter().all(plain) {
        return None;
    }
    let last = after.iter().rfind(|row| row["kind"] == "text")?;
    let said = trimmed(text(last, "text"));
    if set(last, "stoppedBy") || utf16_len(said) < 20 || count(said) < 4 {
        return None;
    }
    let long = utf16_len(said).checked_sub(3_000).filter(|over| *over > 0);
    let said = match long {
        Some(over) => format!("…{}", &said[cut_at(said, over).len()..]),
        None => said.to_owned(),
    };
    let (asked, id) = (cut_at(asked, 1_500).to_owned(), text(last, "id").to_owned());
    Some(Exchange { asked, said, id })
}

/// The model's answer as one line, when it gave one that fits (`cleanSuggestion`).
fn cleaned(raw: &str) -> Option<String> {
    static LEAD: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
            r"^(?:[-*•>]\s*|\d+[.)]\s*)",
            r"^(?:suggestion|reply|next)\s*:\s*",
        ]
        .map(|lead| Regex::with_flags(lead, "i").expect("a fixed pattern compiles"))
    });
    let line = raw.split('\n').map(trimmed).find(|line| !line.is_empty())?;
    let line = LEAD[1].replace(&LEAD[0].replace(line, ""), "");
    let quotes = |c: char| "\"'“”‘’«»「」『』".contains(c);
    let line = line.trim_start_matches(|c| quotes(c) && !"」』".contains(c));
    let line = line.trim_end_matches(|c| quotes(c) && !"「『".contains(c));
    let line = crate::replies::one_line(line);
    let none = ["none", "none."].contains(&&*line.to_lowercase());
    let fits = utf16_len(&line) <= CHARS && count(&line) <= WORDS + 2;
    (!line.is_empty() && !none && !line.ends_with([':', '：']) && fits).then_some(line)
}

/// A small model of the same provider, as its list calls it.
pub(crate) fn small(list: &Value, provider: &str) -> Option<String> {
    let ids = list["options"]
        .as_array()?
        .iter()
        .filter_map(|one| one["id"].as_str());
    let ids = ids.filter_map(|id| id.strip_prefix(provider)?.strip_prefix('/'));
    let ids: Vec<&str> = ids.collect();
    let named = |word: &&str, id: &str| {
        let mut parts = id.split(|c: char| !c.is_ascii_alphanumeric());
        parts.any(|part| part.eq_ignore_ascii_case(word))
    };
    let mut found = SMALL
        .iter()
        .filter_map(|word| ids.iter().find(|id| named(word, id)));
    found.next().map(|id| (*id).to_owned())
}

fn question(exchange: &Exchange) -> String {
    format!(
        "Suggest the next message the person might send in this chat with their assistant.\nWrite one short line in the person's own voice and language, at most {WORDS} words: no quotes, no explanation, no emoji.\nIf no natural next message fits, answer NONE.\n\n<person>\n{}\n</person>\n<assistant>\n{}\n</assistant>",
        exchange.asked, exchange.said
    )
}

impl Server {
    pub(crate) fn suggest_reply(&self, body: &Value) -> Result<Reply, Refused> {
        /// The conversations one is being written for.
        static WRITING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
        let (bot, thread, after) = (
            text(body, "botId"),
            text(body, "threadId"),
            text(body, "after"),
        );
        if [bot, thread, after]
            .iter()
            .any(|word| word.is_empty() || word.len() > 200)
        {
            let why = "Send botId, threadId and after.";
            return Err(Refused::Asked(StatusCode::BAD_REQUEST, why.into()));
        }
        let record = {
            let roster = self.roster();
            let bot = roster.bot(bot).filter(|bot| bot.has(thread).is_some());
            bot.ok_or(missing("No such conversation."))?.record()?
        };
        let told = |text: Option<String>| Ok(reply::json(StatusCode::OK, &json!({ "text": text })));
        let config = pi_app::config_file(&self.data)
            .map_err(|why| Refused::Asked(StatusCode::INTERNAL_SERVER_ERROR, why))?;
        if config["features"]["suggestedReplies"] == false {
            return told(None);
        }
        let current = || -> Result<_, Refused> {
            let earlier = self.earlier(thread)?;
            let path = history::open_path(&earlier.messages, earlier.leaf.as_deref());
            let last =
                exchange(&path).filter(|last| last.id == after && !self.turns.is_running(thread));
            Ok(last.map(|last| (last, earlier)))
        };
        let Some((last, earlier)) = current()? else {
            return told(None);
        };
        let plan = admission::plan(
            &self.data,
            self.pi_extension.as_deref(),
            &record,
            thread,
            &earlier.messages,
            earlier.leaf.as_deref(),
        );
        let Ok(mut plan) = plan else {
            return told(None);
        };
        let models = pi_app::models(&self.data, &plan.instance);
        let Some(model) = small(&models, &plan.launch.provider) else {
            return told(None);
        };
        plan.launch.model = model;
        plan.launch.thinking = Some("off");
        let writing = || WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        if !writing().get_or_insert_default().insert(thread.to_owned()) {
            return told(None);
        }
        let answer = asides::ask(plan, &question(&last), WAIT, || !self.turns.closing());
        writing().get_or_insert_default().remove(thread);
        let answer = answer.inspect_err(|why| {
            eprintln!("omb-server: no reply was suggested: {why}");
        });
        let line = answer.ok().and_then(|answer| cleaned(&answer));
        told(line.filter(|_| current().is_ok_and(|still| still.is_some())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_offered_where_the_node_server_offers_one() {
        let cases: Value = serde_json::from_str(include_str!("suggestions.vectors.json")).unwrap();
        for case in cases["rows"].as_array().unwrap() {
            let rows: Vec<&Value> = case["rows"].as_array().unwrap().iter().collect();
            let read = exchange(&rows)
                .map(|last| json!({ "ask": last.asked, "reply": last.said, "replyId": last.id }));
            assert_eq!(json!(read), case["read"], "{case}");
        }
        for case in cases["lines"].as_array().unwrap() {
            assert_eq!(
                cleaned(text(case, "raw")).as_deref(),
                case["read"].as_str(),
                "{case}"
            );
        }
        let asked = Exchange {
            asked: "A".into(),
            said: "B".into(),
            id: String::new(),
        };
        assert_eq!(question(&asked), text(&cases, "prompt"));
    }

    #[test]
    fn only_a_small_model_of_the_same_provider_writes_it() {
        let list = |ids: &[&str]| json!({ "options": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() });
        let found = small(
            &list(&[
                "m/group/think",
                "m/auto/claude-haiku-5",
                "m/group/cheap-first",
            ]),
            "m",
        );
        assert_eq!(found.as_deref(), Some("group/cheap-first"));
        assert_eq!(
            small(&list(&["m/minimax-pro", "other/cheap", "mm/cheap"]), "m"),
            None
        );
    }
}
