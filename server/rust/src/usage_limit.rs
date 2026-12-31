//! Carrying on after a usage limit: when an AI's refusal says its limit resets, and the later look (`check_back`) that
//! picks the conversation up then. Set up for the owner's own turns with Continue by itself on, or by their press.
//! Security: spends the owner's plan with nobody there, so it stops after `IN_A_ROW` refusals in a row.

use std::sync::Arc;

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::engine::uuid;
use crate::messages::Error;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;
use crate::sessions::now;
use crate::{history, pi_app};

const IN_A_ROW: u8 = 3;
const MINUTE: f64 = 60_000.0;
const DAY: f64 = 24.0 * 60.0 * MINUTE;
const LONGEST: f64 = 31.0 * DAY;
/// The engine's clock and this computer's may differ.
const MARGIN: i64 = 60_000;
const NAMES: [&str; 6] = [
    "429",
    "rate limit",
    "rate_limit",
    "ratelimit",
    "quota",
    "usage limit",
];
const LEADS: [&str; 7] = [
    "reset after",
    "resets after",
    "reset in",
    "resets in",
    "try again in",
    "retry after",
    "retry in",
];

/// How long "1h8m59s", "~123 min" or "2 hours and 10 minutes" at the start of the words is.
fn span(said: &str) -> f64 {
    let mut left = said.trim_start_matches([' ', ':', '~']);
    let mut whole = 0.0;
    loop {
        let digits = left.len()
            - left
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                .len();
        let Ok(count) = left[..digits].parse::<f64>() else {
            return whole;
        };
        let unit = left[digits..].trim_start();
        let letters = unit.len()
            - unit
                .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .len();
        whole += count
            * match &unit[..letters] {
                "d" | "day" | "days" => DAY,
                "h" | "hr" | "hrs" | "hour" | "hours" => 60.0 * MINUTE,
                "m" | "min" | "mins" | "minute" | "minutes" => MINUTE,
                "s" | "sec" | "secs" | "second" | "seconds" => 1_000.0,
                _ => return whole,
            };
        left = unit[letters..].trim_start_matches([' ', ',']);
        left = left.strip_prefix("and ").unwrap_or(left);
    }
}

/// The longest wait the words, in lower case, ask for.
fn longest(why: &str) -> f64 {
    let spans = LEADS.iter().flat_map(|lead| {
        why.match_indices(lead)
            .map(|(at, lead)| span(&why[at + lead.len()..]))
    });
    spans.fold(0.0, f64::max)
}

pub(crate) fn names_a_time(why: &str) -> bool {
    longest(why) > 0.0
}

/// When the limit that refused a turn resets, if its words tell. One that is over within a minute is no usage limit.
pub fn resets_at(why: &str, now: i64) -> Option<i64> {
    let why = why.to_ascii_lowercase();
    if !NAMES.iter().any(|name| why.contains(name)) {
        return None;
    }
    let longest = longest(&why);
    (MINUTE..=LONGEST)
        .contains(&longest)
        .then_some(now + longest as i64)
}

/// The refusal the conversation ends with and when its limit resets: nothing was said or cleared since.
fn stands(path: &[&Value]) -> Option<(String, i64)> {
    let over = |one: &&&Value| {
        one["role"] == "user" || one["kind"] == "text" || one["kind"] == "compaction"
    };
    let since = path.iter().rev().take_while(|one| !over(one));
    let refused = since.filter_map(|one| {
        let resets = one["tool"]["limitResetsAt"].as_i64()?;
        Some((text(one, "id").to_owned(), resets))
    });
    refused.into_iter().next()
}

impl Server {
    fn refusal(&self, thread: &str) -> Result<Option<(String, i64)>, Error> {
        let earlier = self.earlier(thread)?;
        let path = history::open_path(&earlier.messages, earlier.leaf.as_deref());
        Ok(stands(&path))
    }

    fn continues_by_itself(&self) -> bool {
        pi_app::config_file(&self.data)
            .is_ok_and(|config| config["features"]["continueAfterLimit"] == true)
    }

    /// Whether a later look that waited for a limit still has something to pick up.
    pub(crate) fn still_limited(&self, record: &Value) -> Result<bool, Error> {
        let limit = &record["limit"];
        if limit["asked"] != true && !self.continues_by_itself() {
            return Ok(false);
        }
        let refused = self.refusal(text(record, "threadId"))?;
        Ok(refused.is_some_and(|(id, _)| limit["refused"] == *id))
    }

    pub(crate) fn limit_words(record: &Value) -> String {
        let cut = crate::turns::iso(record["createdAt"].as_f64().unwrap_or(0.0));
        format!(
            "[Usage limit: at {cut} your last turn here was cut off because your AI's usage limit was reached. The limit has reset now. Pick up exactly where that turn stopped and finish what the person asked. Do not redo what is already done: check first how far a step that was cut off got. Then tell the person in a sentence or two what you finished.]"
        )
    }

    /// Called with no lock held once a turn is over: drops the waits the conversation went on without, and with
    /// `again` waits for the limit that refused the turn, `again` being how many turns in a row that makes.
    pub(crate) fn limit_after_turn(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        again: Option<u8>,
    ) -> Result<(), Error> {
        let again = again.filter(|again| *again <= IN_A_ROW && self.continues_by_itself());
        let next = match again {
            Some(_) if self.owner_waits(thread)? => None,
            again => again,
        };
        self.wait_for_limit(bot, thread, next, false).map(drop)
    }

    /// Whether the conversation now waits for its limit.
    fn wait_for_limit(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        again: Option<u8>,
        asked: bool,
    ) -> Result<bool, Error> {
        let _alone = self.runner.later();
        let kept = self.check_backs()?;
        let ours = |record: &Value| {
            record["threadId"] == *thread
                && !record["limit"].is_null()
                && record["startingAt"].is_null()
        };
        if again.is_none() && !kept.iter().any(ours) {
            return Ok(false);
        }
        let refused = self.refusal(thread)?;
        let is_for = |record: &Value| {
            refused
                .as_ref()
                .is_some_and(|(id, _)| record["limit"]["refused"] == **id)
        };
        let (gone, mut left): (Vec<Value>, Vec<Value>) = kept
            .into_iter()
            .partition(|record| ours(record) && !is_for(record));
        let mut waits = left.iter().any(|record| ours(record) && is_for(record));
        if !gone.is_empty() {
            self.keep_check_backs(&left)?;
        }
        for record in &gone {
            self.show_check_back(record, "cancelled", &[])?;
        }
        let at = now() as i64;
        if let (Some(again), Some((id, resets)), false) = (again, &refused, waits)
            && *resets > at
        {
            let mut record = json!({
                "id": uuid(),
                "botId": bot,
                "threadId": thread,
                "note": "Continue what the usage limit cut off",
                "dueAt": resets + MARGIN,
                "createdAt": at,
                "limit": { "refused": id, "again": again, "asked": asked },
            });
            if let Some(line) = self.show_check_back(&record, "pending", &[])? {
                record["lineMessageId"] = line.into();
            }
            left.push(record);
            self.keep_check_backs(&left)?;
            self.runner.look();
            waits = true;
        }
        Ok(waits)
    }

    /// The owner presses Continue when the limit resets.
    pub(crate) fn continue_after_limit(self: &Arc<Self>, body: &Value) -> Result<Reply, Refused> {
        let (bot, thread) = (text(body, "botId"), text(body, "threadId"));
        if self
            .roster()
            .bot(bot)
            .and_then(|bot| bot.has(thread))
            .is_none()
        {
            return Err(missing("no such conversation"));
        }
        if !self.wait_for_limit(bot, thread, Some(1), true)? {
            let why = "This conversation is not waiting for a usage limit any more.";
            return Err(Refused::Asked(StatusCode::CONFLICT, why.into()));
        }
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_tells_when_its_limit_resets() {
        let after = |why: &str| resets_at(why, 0).map(|at| at / 1_000);
        for (why, seconds) in [
            (
                r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"MiniMax Code (Global): Token Plan usage limit reached: Upgrade. (HTTP 429)\nmagpie: (reset after 1h8m59s)"}}"#,
                4_139,
            ),
            (
                r#"429 {"error":{"message":"Antigravity quota reached: Third-party quota reached. Resets in 92h21m23s. (out of its allowance: not asked again before Dec 29 10:50 UTC+9)"#,
                332_483,
            ),
            (
                "You have hit your ChatGPT usage limit (plus plan). Try again in ~123 min.",
                7_380,
            ),
            ("Quota exceeded, try again in 2 hours and 10 minutes", 7_800),
            ("Usage limit reached. Resets in 1d 2h", 93_600),
            ("429 (reset after 5m0s) then (reset after 2h)", 7_200),
        ] {
            assert_eq!(after(why), Some(seconds), "{why}");
        }
        for why in [
            r#"429: {"message":"Cursor: usage limit reached: Buy credits or switch to a Grok model to continue. (HTTP 429)"}"#,
            "Gemini Web: direct IP slot full: rph limit reached (HTTP 429, ip_slot_full)",
            "400 Prompt is too long (it holds a conversation to its own limit for the account)",
            "429 Rate limit reached for requests. Please try again in 2.5s.",
            "429 try again in a while",
            "429 resets in 900 days",
            "overloaded, try again in 5 minutes",
            "",
        ] {
            assert_eq!(after(why), None, "{why}");
        }
    }

    #[test]
    fn a_refusal_stands_until_the_conversation_goes_on() {
        let refused = json!({ "id": "r", "role": "bot", "kind": "activity", "tool": { "name": "error", "limitResetsAt": 5 } });
        let line = json!({ "id": "l", "role": "bot", "kind": "activity", "checkBack": {} });
        let asked = json!({ "id": "a", "role": "user", "kind": "text" });
        let said = json!({ "id": "s", "role": "bot", "kind": "text" });
        let fresh = json!({ "id": "f", "role": "bot", "kind": "compaction" });
        assert_eq!(
            stands(&[&asked, &said, &refused, &line]),
            Some(("r".into(), 5))
        );
        for later in [&asked, &said, &fresh] {
            assert_eq!(stands(&[&asked, &refused, &line, later]), None);
        }
        assert_eq!(stands(&[&asked]), None);
    }
}
