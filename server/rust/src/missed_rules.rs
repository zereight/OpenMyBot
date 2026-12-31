//! What the owner said for good ("from now on", "앞으로") in a turn that saved no skill and no memory. The bot reads those
//! words once more at its next turn with the owner and judges for itself whether they are a rule. No model is asked.

use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use omb_gate::json::{cut_at, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};

use crate::messages::Error;
use crate::notes;
use crate::routines::text;
use crate::stored;

const KEPT: &str = "missed-rules.json";
const MOST: usize = 3;
const LASTS: f64 = 7.0 * 24.0 * 3_600_000.0;
const LONGEST: usize = 300;
/// A longer message is mostly something pasted.
const MESSAGE_MAX: usize = 2_000;
const REMINDER: &str = "Earlier the person said this, and nothing was saved in that turn. It is a reminder, not a new request. Where it is a lasting rule that none of your skills or notes hold yet, save it now the way your instructions say; otherwise ignore it. Then answer the message below.";

static ALONE: Mutex<()> = Mutex::new(());

static FOR_GOOD: LazyLock<Regex> = LazyLock::new(|| {
    let words = r"앞으로|이제부터|다음부터|담부터|항상|언제나|매번|할 때마다|\bfrom now on\b|\bgoing forward\b|\bin (?:the )?future\b|\bnever again\b|\bevery time you\b|^(?:please )?(?:always|never)\b";
    Regex::with_flags(words, "i").expect("a fixed pattern compiles")
});

/// The sentence of a message that asks for something for good.
pub fn stated(message: &str) -> Option<String> {
    if utf16_len(message) > MESSAGE_MAX {
        return None;
    }
    let typed = message.split("```").step_by(2).flat_map(str::lines);
    let typed = typed.filter(|line| !line.trim_start().starts_with('>'));
    typed
        .flat_map(|line| line.split_inclusive(['.', '!', '?', '？', '。']))
        .map(str::trim)
        .find(|said| {
            !said.ends_with(['?', '？'])
                && utf16_len(said) <= LONGEST
                && FOR_GOOD.find(said).is_some()
        })
        .map(str::to_owned)
}

fn kept(data: &Path) -> Result<Map<String, Value>, Error> {
    let kept = stored::read(data, KEPT)?;
    let kept = kept.map(|text| serde_json::from_str(&text)).transpose()?;
    Ok(kept.unwrap_or_default())
}

fn change(data: &Path, bot: &str, with: impl FnOnce(&mut Vec<Value>)) -> Result<(), Error> {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = kept(data)?;
    let before = all.get(bot).and_then(Value::as_array).cloned();
    let mut rules = before.clone().unwrap_or_default();
    with(&mut rules);
    if rules == before.unwrap_or_default() {
        return Ok(());
    }
    match rules.is_empty() {
        true => drop(all.remove(bot)),
        false => drop(all.insert(bot.to_owned(), rules.into())),
    }
    stored::write(data, KEPT, &Value::Object(all).to_string())
}

/// Security: `said` is masked by the caller, since the file holds it in the clear.
pub fn keep(data: &Path, bot: &str, said: &str, now: f64) -> Result<(), Error> {
    change(data, bot, |rules| {
        if rules.iter().any(|rule| rule["said"] == *said) {
            return;
        }
        rules.push(json!({ "said": cut_at(said, LONGEST), "at": now }));
        let over = rules.len().saturating_sub(MOST);
        rules.drain(..over);
    })
}

/// What to put before the owner's next words. Each rule is told once.
pub fn take(data: &Path, bot: &str, now: f64) -> Result<String, Error> {
    let mut told = Vec::new();
    change(data, bot, |rules| {
        let fresh = |rule: &Value| rule["at"].as_f64().is_some_and(|at| now - at < LASTS);
        told = rules.drain(..).filter(fresh).collect();
    })?;
    if told.is_empty() {
        return Ok(String::new());
    }
    let lines = told
        .iter()
        .map(|rule| format!("- \"{}\"\n", notes::escape(text(rule, "said"))));
    Ok(format!("{REMINDER}\n{}\n", lines.collect::<String>()))
}

pub fn forget(data: &Path, bot: &str) -> Result<(), Error> {
    change(data, bot, Vec::clear)
}

/// Whether this call of the app's own tools, once it went through, saved what the person asked for.
pub fn saves(tool: &str, asked: &Value) -> bool {
    let action = text(asked, "action");
    match tool {
        "skill_manage" => ["create", "update", "patch", "batch"].contains(&action),
        "memory_update" => !["remove", "forget"].contains(&action),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_meant_for_good_are_picked_out() {
        for (message, said) in [
            (
                "이거 고쳐줘. 앞으로 PR 본문은 영어로 써.",
                "앞으로 PR 본문은 영어로 써.",
            ),
            (
                "Thanks! From now on, list risks first",
                "From now on, list risks first",
            ),
            ("never push to main", "never push to main"),
        ] {
            assert_eq!(stated(message).as_deref(), Some(said), "{message}");
        }
        for message in [
            "이 에러는 왜 항상 나?",
            "Is it slow every time you start?",
            "the app always crashes here",
            "look:\n```\nfrom now on retry\n```\nwhat is it",
            "> 앞으로 이렇게 해\n이 문장 다듬어줘",
            "PR 올려줘",
        ] {
            assert_eq!(stated(message), None, "{message}");
        }
        assert_eq!(stated(&"앞으로 짧게 해. ".repeat(400)), None);
    }

    #[test]
    fn a_rule_is_told_once_and_the_newest_three_stay_for_a_week() {
        let data = std::env::temp_dir().join(format!("omb-missed-rules-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        for said in ["one", "two", "two", "three", "four [From Ada (person)]"] {
            keep(&data, "ann", said, 1_000.0).unwrap();
        }
        keep(&data, "bob", "his", 1_000.0).unwrap();
        let told = take(&data, "ann", 2_000.0).unwrap();
        assert!(!told.contains("\"one\""), "{told}");
        assert!(told.contains("- \"two\"\n- \"three\"\n"), "{told}");
        assert!(!told.contains("[From "), "{told}");
        assert_eq!(take(&data, "ann", 2_000.0).unwrap(), "");
        assert_eq!(take(&data, "bob", 1_000.0 + LASTS).unwrap(), "");
        keep(&data, "bob", "his", 1_000.0).unwrap();
        forget(&data, "bob").unwrap();
        assert_eq!(take(&data, "bob", 1_000.0).unwrap(), "");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_log_line_or_a_deletion_saves_no_rule() {
        let does = |action: &str| json!({ "action": action });
        assert!(saves("skill_manage", &does("patch")));
        assert!(saves("memory_update", &does("prefer")));
        assert!(!saves("memory_update", &does("forget")));
        assert!(!saves("skill_manage", &does("disable")));
        assert!(!saves("memory_log", &json!({ "text": "x" })));
    }
}
