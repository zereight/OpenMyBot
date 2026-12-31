//! Carrying on with the backup model the person chose (`automaticRecovery` in config.json) while the one a conversation
//! runs on refuses work: its usage limit is reached or it is signed out. The conversation's own model is never changed;
//! each turn picks again as it starts, so the first one after the refusal is over is back on it.
//! Security: spends on a second account, so only with the setting on, and a refused turn is taken over once.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use crate::routes::{Refused, Server};
use crate::routines::text;
use crate::sessions::now;
use crate::turns::{Line, Turn, row};
use crate::{history, pi_app, usage_limit};

const MINUTE: i64 = 60_000;
/// How long a refusal that names no end holds a model.
const UNNAMED: i64 = 30 * MINUTE;
/// A model is asked again after this at the latest: credits may have been bought meanwhile.
const LONGEST: i64 = 6 * 60 * MINUTE;
pub(crate) const LIMITS: [&str; 3] = ["usage limit", "quota", "not included in your weekly usage"];
pub(crate) const SIGN_INS: [&str; 12] = [
    "authentication required",
    "could not authenticate",
    "not authenticated",
    "unauthorized",
    "sign in again",
    "signed out",
    "not signed in",
    "n't signed in",
    "sign-in has expired",
    "login required",
    "token expired",
    "invalid api key",
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Why {
    Limit,
    SignedOut,
}

/// An engine and one of its models, as `provider/model`.
type Model = (String, String);

struct Hold {
    why: Why,
    until: i64,
    /// The conversations that were told, and of which backup.
    told: HashSet<(String, Model)>,
}

/// The models that refuse work now. A restart forgets them, and the next refusal tells again.
#[derive(Default)]
pub struct Backups(Mutex<HashMap<Model, Hold>>);

pub(crate) struct Switch {
    from: Model,
    to: Model,
    why: Why,
    pub selection: Value,
}

/// Why the model refused and until when it is left alone; None when another model would not help or it passes at once.
fn refusal(said: &str, now: i64) -> Option<(Why, i64)> {
    let until = |at: i64| at.min(now + LONGEST);
    if let Some(resets) = usage_limit::resets_at(said, now) {
        return Some((Why::Limit, until(resets)));
    }
    let said = said.to_ascii_lowercase();
    let names = |words: &[&str]| words.iter().any(|word| said.contains(word));
    if names(&SIGN_INS) {
        return Some((Why::SignedOut, now + UNNAMED));
    }
    (names(&LIMITS) && !usage_limit::names_a_time(&said)).then_some((Why::Limit, now + UNNAMED))
}

fn model_of(selection: &Value) -> Option<Model> {
    let of = |name: &str| selection[name].as_str().map(str::to_owned);
    Some((of("instanceId")?, of("model")?))
}

impl Backups {
    fn held(&self) -> MutexGuard<'_, HashMap<Model, Hold>> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now() as i64;
        held.retain(|_, hold| hold.until > at);
        held
    }

    /// Keeps a refusal in mind, and says whether it was one.
    pub(crate) fn refused(&self, model: Model, said: &str) -> bool {
        let Some((why, until)) = refusal(said, now() as i64) else {
            return false;
        };
        let told = HashSet::new();
        self.held().insert(model, Hold { why, until, told });
        true
    }

    /// The person set backups up anew, so every model is asked again.
    pub(crate) fn forget(&self) {
        self.held().clear();
    }
}

impl Server {
    /// The backup a turn of this conversation runs on now, if its own model is held.
    pub(crate) fn backup_for(&self, record: &Value, thread: &str) -> Option<Switch> {
        let tasks = record["tasks"].as_array()?;
        let task = tasks.iter().find(|task| task["threadId"] == thread)?;
        let own = task
            .get("modelSelection")
            .unwrap_or(&record["modelSelection"]);
        let from = model_of(own)?;
        let why = {
            let held = self.backups.held();
            held.get(&from)?.why
        };
        let config = pi_app::config_file(&self.data).ok()?;
        let chosen = &config["automaticRecovery"];
        let to = model_of(&chosen["backup"]).filter(|_| chosen["enabled"] == true)?;
        if to == from || self.backups.held().contains_key(&to) || !pi_app::is_pi(&self.data, &to.0)
        {
            return None;
        }
        let mut selection = json!({ "instanceId": to.0, "model": to.1 });
        let takes = pi_app::offer(&self.data, &to.0, &to.1).efforts;
        if let Some(effort) = own["effort"].as_str()
            && takes.iter().any(|one| one == effort)
        {
            selection["effort"] = effort.into();
        }
        Some(Switch {
            from,
            to,
            why,
            selection,
        })
    }

    /// The line that tells the conversation, once for each time its model is held.
    pub(crate) fn tell_backup(
        &self,
        thread: &str,
        switch: &Switch,
    ) -> Result<(), crate::messages::Error> {
        let first = self
            .backups
            .held()
            .get_mut(&switch.from)
            .is_some_and(|hold| hold.told.insert((thread.to_owned(), switch.to.clone())));
        if !first {
            return Ok(());
        }
        let name = |(instance, model): &Model| {
            let list = pi_app::models(&self.data, instance);
            let options = list["options"].as_array();
            let option = options.and_then(|all| all.iter().find(|one| one["id"] == **model));
            let label = option.and_then(|option| option["label"].as_str());
            label.unwrap_or(model).to_owned()
        };
        let (from, to) = (name(&switch.from), name(&switch.to));
        let (code, what) = match switch.why {
            Why::Limit => ("failoverLimit", "reached its usage limit"),
            Why::SignedOut => ("failoverSignedOut", "is signed out"),
        };
        let mut message = row("bot", "activity", None);
        message.insert(
            "tool".into(),
            json!({
                "name": format!("notice: {from} {what}, so {to} took over."),
                "ok": true,
                "nameCode": format!("chat.notice.{code}"),
                "nameParams": { "from": from, "to": to },
            }),
        );
        self.tell_line(thread, message, None).map(drop)
    }

    /// Starts a turn its model refused again on the backup, unless the conversation went on. Called with no lock held.
    pub(crate) fn take_over(self: &Arc<Self>, turn: &Turn) -> Result<bool, Refused> {
        let (bot, thread) = (turn.bot.as_str(), turn.thread.as_str());
        let gate = self.turns.gate(thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        if roster.bot(bot).and_then(|bot| bot.has(thread)).is_none()
            || self.turns.is_running(thread)
            || self.turns.closing()
            || self.at_limit(bot)?
            || self.owner_waits(thread)?
        {
            return Ok(false);
        }
        let earlier = self.earlier(thread)?;
        let path = history::open_path(&earlier.messages, earlier.leaf.as_deref());
        let Some(refusal) = path.last().filter(|last| text(last, "turnId") == turn.id) else {
            return Ok(false);
        };
        let (refusal, mut tool) = (text(refusal, "id").to_owned(), refusal["tool"].clone());
        let words = format!(
            "[Another AI: the one you ran on refused the person's last message before anything was done, so you take it from here. Answer it now and do not mention this note. The message was:]\n\n{}",
            turn.words
        );
        let line = Line {
            unseen: true,
            refused: Some(turn),
            limited: turn.limited,
            ..Line::of(&words)
        };
        self.start(&mut roster, bot, thread, &line, earlier)?;
        let timed = tool.as_object_mut();
        if timed.is_some_and(|tool| tool.shift_remove("limitResetsAt").is_some()) {
            self.mark(thread, &refusal, &[("tool", tool)])?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_holds_a_model_only_when_another_would_help() {
        let of = |said: &str| refusal(said, 0).map(|(why, until)| (why, until / MINUTE));
        for (said, held) in [
            (
                "429 MiniMax Code (Global): Token Plan usage limit reached (HTTP 429)\nmagpie: (reset after 1h8m59s)",
                (Why::Limit, 68),
            ),
            (
                "429 agy bridge: Antigravity quota reached. Resets in 92h21m23s.",
                (Why::Limit, 360),
            ),
            (
                "429: Cursor: usage limit reached: Buy credits or switch to a Grok model",
                (Why::Limit, 30),
            ),
            (
                "Muse Ember is not included in your weekly usage Buy credits",
                (Why::Limit, 30),
            ),
            (
                "agy session/new failed: Authentication required (HTTP 502, api_error)",
                (Why::SignedOut, 30),
            ),
            (
                "502 Bad Gateway: Claude Code could not authenticate this account; sign in again in magpie",
                (Why::SignedOut, 30),
            ),
            ("agy-cli: agy isn't signed in", (Why::SignedOut, 30)),
            ("this account is signed out", (Why::SignedOut, 30)),
        ] {
            assert_eq!(of(said), Some(held), "{said}");
        }
        for said in [
            "Gemini Web: direct IP slot full: rph limit reached (HTTP 429, ip_slot_full)",
            "429 Rate limit reached for requests. Please try again in 2.5s.",
            "429 quota exceeded, retry in 12s",
            "400 Prompt is too long (it holds a conversation to its own limit for the account)",
            "getaddrinfo ENOTFOUND api.example.com",
            "500 internal error, request 140199",
            "pi turn failed",
            "",
        ] {
            assert_eq!(of(said), None, "{said}");
        }
    }

    #[test]
    fn a_hold_ends_when_it_is_forgotten() {
        let backups = Backups::default();
        let model = || ("pi".to_owned(), "a/m".to_owned());
        assert!(!backups.refused(model(), "timed out"));
        assert!(backups.refused(model(), "usage limit reached"));
        assert!(backups.held().contains_key(&model()));
        backups.forget();
        assert!(backups.held().is_empty());
    }
}
