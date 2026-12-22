//! A question a bot asks the owner while it answers (`extension_ui_request` in server/drivers/pi.ts and
//! packages/phone-protocol/src/ask-question.ts), and how an answer reads.

use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space};
use regress::Regex;
use serde_json::{Value, json};

use crate::held::Held;

const TEXT_MAX: usize = 8_000;
const LABEL_MAX: usize = 120;
const OPTIONS_MAX: usize = 12;
const PREAMBLE: &str = "The user answered your questions.";
const AS_JSON: &str = "The user answered your questions.\n\nAnswers (JSON):\n";

static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\n\n)Q: ([\s\S]+?)\nA: ([\s\S]*?)(?=\n\nQ: |$)")
        .expect("a fixed pattern compiles")
});

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn label(text: &str) -> &str {
    trimmed(cut_at(trimmed(text), LABEL_MAX))
}

pub struct Question {
    pub text: String,
    /// What each choice reads as on the card, and what pi called it.
    choices: Vec<(String, String)>,
    given: Vec<String>,
    /// Pi offered choices, so the card lists them.
    listed: bool,
}

impl Question {
    /// `None` for a request that is not a question.
    pub fn of(frame: &Value, held: &Held) -> Option<Self> {
        let listed = match frame["method"].as_str()? {
            "select" => true,
            "input" => false,
            _ => return None,
        };
        let text = frame["title"].as_str().unwrap_or("pi has a question");
        let text = held.redact(cut_at(text, TEXT_MAX));
        let given = frame["options"].as_array().filter(|_| listed);
        let given = given.into_iter().flatten().filter_map(Value::as_str);
        let given: Vec<String> = given.map(str::to_owned).collect();
        let mut choices: Vec<(String, String)> = Vec::new();
        for option in &given {
            let shown = held.redact(label(option));
            let known = choices.iter().any(|(known, _)| *known == shown);
            if !shown.is_empty() && !known && choices.len() < OPTIONS_MAX {
                choices.push((shown, option.clone()));
            }
        }
        Some(Self {
            listed: listed && !trimmed(&text).is_empty(),
            text,
            choices,
            given,
        })
    }

    pub fn labels(&self) -> Vec<&str> {
        self.choices.iter().map(|(shown, _)| &**shown).collect()
    }

    /// The questions as a card carries them.
    pub fn questions(&self) -> Option<Value> {
        let options = self.choices.iter();
        let options: Vec<Value> = options
            .map(|(shown, _)| json!({ "label": shown }))
            .collect();
        self.listed
            .then(|| json!([{ "question": trimmed(&self.text), "options": options }]))
    }

    /// What pi is told for the owner's answer; `None` where two of its choices read the same, so it is never guessed.
    pub fn told(&self, answer: &str) -> Option<String> {
        let picked = self.listed.then(|| picked(answer, trimmed(&self.text)));
        let picked = picked.flatten().unwrap_or_else(|| answer.to_owned());
        let shown = self.choices.iter().find(|(shown, _)| *shown == picked);
        let Some((_, first)) = shown else {
            return Some(picked);
        };
        let same = self.given.iter().filter(|one| label(one) == label(first));
        (same.count() == 1).then(|| first.clone())
    }
}

/// The answer to `question` in what the card sent (`questionAnswersByQuestion`).
fn picked(message: &str, question: &str) -> Option<String> {
    let mut found = None;
    let mut keep = |asked: &str, answer: &str| {
        if asked == question && !trimmed(answer).is_empty() {
            found = Some(answer.to_owned());
        }
    };
    if let Some(pairs) = message.strip_prefix(AS_JSON) {
        let pairs: Vec<(String, String)> = serde_json::from_str(pairs).ok()?;
        for (asked, answer) in &pairs {
            keep(asked, answer);
        }
        return found;
    }
    let mut asked = false;
    for pair in PAIR.find_iter(message) {
        let part = |n| trimmed(&message[pair.group(n).expect("the pattern has two groups")]);
        keep(part(1), part(2));
        asked = true;
    }
    let flat = Some(trimmed(message)).filter(|flat| !asked && !flat.is_empty());
    found.or(flat.map(str::to_owned))
}

/// The owner's words as the card would send them (`typedAnswer` in server/host/ask-cards.ts).
pub fn typed(card: &Value, words: &str) -> String {
    let Some(question) = card["questionRequest"]["questions"][0]["question"].as_str() else {
        return words.to_owned();
    };
    let words = trimmed(words);
    if question.contains(['\r', '\n']) || words.contains(['\r', '\n']) {
        return format!("{AS_JSON}{}", json!([[question, words]]));
    }
    format!("{PREAMBLE}\n\nQ: {question}\nA: {words}")
}

/// What a card is for besides a question of the bot's own.
const PROPOSALS: [&str; 8] = [
    "routineRequest",
    "skillRequest",
    "skillBatch",
    "profileRequest",
    "modelRequest",
    "teamSetupRequest",
    "mcpRequest",
    "teamMemoryRequest",
];

/// Whether the card asks the owner to review something, which takes the Node server.
pub fn is_proposal(card: &Value) -> bool {
    let others = [
        "quotaSwitch",
        "lendingLift",
        "outsideWrite",
        "accessRequest",
    ];
    let mut kinds = PROPOSALS.iter().chain(&others);
    kinds.any(|kind| !card[*kind].is_null())
}

/// Whether the question outlives the turn that asked it (`isPersistentQuestionCard`).
pub fn stays_open(card: &Value) -> bool {
    card["requestType"] == "question"
        || !card["questionRequest"].is_null()
        || (card["requestType"].is_null() && card["tool"].is_null() && !is_proposal(card))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reads_as_the_node_server_reads_it() {
        let cases: Value = serde_json::from_str(include_str!("questions.vectors.json"))
            .expect("the vectors are JSON");
        for case in cases["answers"].as_array().unwrap() {
            let get = |name: &str| case[name].as_str().unwrap();
            let read = picked(get("message"), get("question"));
            assert_eq!(read.as_deref(), case["read"].as_str(), "{case}");
        }
        for case in cases["typed"].as_array().unwrap() {
            let card =
                json!({ "questionRequest": { "questions": [{ "question": case["question"] }] } });
            let sent = typed(&card, case["words"].as_str().unwrap());
            assert_eq!(sent, case["sent"].as_str().unwrap());
        }
    }

    #[test]
    fn a_choice_goes_back_as_pi_called_it() {
        let held = Held::default();
        let long = format!(" {}", "x".repeat(200));
        let asked = json!({ "method": "select", "title": " Which? ", "options": [" a ", long, "b", "b ", 3] });
        let question = Question::of(&asked, &held).unwrap();
        assert_eq!(question.labels(), ["a", &"x".repeat(120), "b"]);
        let told = |answer: &str| question.told(answer);
        assert_eq!(
            told("The user answered your questions.\n\nQ: Which?\nA: a").as_deref(),
            Some(" a ")
        );
        assert_eq!(told(&"x".repeat(120)).as_deref(), Some(&*long));
        assert_eq!(told("my own words").as_deref(), Some("my own words"));
        assert_eq!(told("b"), None);
        assert!(Question::of(&json!({ "method": "confirm" }), &held).is_none());
    }
}
