//! A new bot (server/routes/bots-create.ts, server/names.ts, server/bot-look.ts and server/initial-greeting.ts).
//! Security: saved New bot defaults may hold a bot back, so ones that set anything but a model make no bot here rather
//! than one without them.

use std::path::Path;
use std::sync::LazyLock;

use hyper::StatusCode;
use omb_gate::json::{is_js_space, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};

use crate::bot_edit::{one_line, text};
use crate::pi_app;
use crate::reply::{self, Reply};
use crate::roster::{Bot, Selection};

pub const MOST: usize = 100;
const NAMES: [&str; 64] = [
    "Scout", "Pixel", "Atlas", "Nova", "Juno", "Koda", "Miso", "Mochi", "Biscuit", "Pepper",
    "Clover", "Ember", "Willow", "Comet", "Orbit", "Echo", "Indigo", "Sage", "Zephyr", "Poppy",
    "Maple", "Cosmo", "Luna", "Otto", "Ivy", "Finch", "Wren", "Basil", "Hazel", "Nimbus", "Onyx",
    "Pearl", "Quill", "Rocket", "Sunny", "Tango", "Vega", "Waffle", "Ziggy", "Noodle", "Pickle",
    "Churro", "Panko", "Dumpling", "Pesto", "Olive", "Cocoa", "Taffy", "Bramble", "Fig", "Juniper",
    "Moss", "Pebble", "Rio", "Skye", "Tuli", "Ursa", "Yuki", "Zuko", "Momo", "Kiwi", "Plum",
    "Sprout", "Turnip",
];
const COLORS: [&str; 10] = [
    "green", "blue", "red", "orange", "purple", "cyan", "pink", "yellow", "teal", "coral",
];
const KNOWN: [&str; 7] = [
    "name",
    "title",
    "description",
    "section",
    "modelSelection",
    "requireAvailableModel",
    "useDefaults",
];

static LATIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::with_flags(r"^[\p{Script=Latin}'’.\-]+$", "u").expect("a fixed pattern compiles")
});

pub struct Profile {
    pub name: Option<String>,
    pub title: String,
    pub description: String,
    pub section: Option<String>,
}

pub fn full() -> String {
    format!(
        "This workspace already has {MOST} bots, the most one workspace holds (bots in the archive count too). To add another, delete a bot you no longer need, or create the new bots in another workspace."
    )
}

pub fn read(
    sections: &[String],
    asked: &Map<String, Value>,
) -> Result<Profile, (StatusCode, String)> {
    let wrong = |why: String| (StatusCode::BAD_REQUEST, why);
    let ported = |why: String| (StatusCode::NOT_IMPLEMENTED, why);
    if let Some(other) = asked.keys().find(|name| !KNOWN.contains(&name.as_str())) {
        let why = format!("making a bot with {other} is not ported to omb-server");
        return Err(ported(why));
    }
    let word = |name: &str, max| {
        let value = text(asked, name, max).map_err(wrong)?.unwrap_or_default();
        if name != "description" && !one_line(value) {
            return Err(wrong(format!("{name} must fit on one line")));
        }
        Ok(value.to_owned())
    };
    let name = word("name", 100)?.trim_matches(is_js_space).to_owned();
    let section = match asked.get("section") {
        None | Some(Value::Null) => "",
        Some(Value::String(section)) => section.trim_matches(is_js_space),
        Some(_) => return Err(wrong("section must be a string".into())),
    };
    if utf16_len(section) > 60 {
        return Err(wrong("section must be at most 60 characters".into()));
    }
    if !section.is_empty() && !sections.iter().any(|known| known == section) {
        return Err(ported(
            "making a department is not ported to omb-server".into(),
        ));
    }
    Ok(Profile {
        name: Some(name).filter(|name| !name.is_empty()),
        title: word("title", 200)?,
        description: word("description", 4_000)?,
        section: Some(section.to_owned()).filter(|section| !section.is_empty()),
    })
}

fn random(below: usize) -> usize {
    let mut bytes = [0_u8; 8];
    // SAFETY: getentropy(2) fills exactly the buffer it is given, which is under its 256-byte limit.
    let filled = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) };
    assert_eq!(filled, 0, "the system gives random bytes");
    (u64::from_le_bytes(bytes) % below as u64) as usize
}

pub fn pick_name(taken: &[String]) -> String {
    let taken: Vec<String> = taken
        .iter()
        .map(|name| name.trim().to_lowercase())
        .collect();
    let free = |name: &str| !taken.contains(&name.to_lowercase());
    let left: Vec<&str> = NAMES.into_iter().filter(|name| free(name)).collect();
    if !left.is_empty() {
        return left[random(left.len())].to_owned();
    }
    let base = NAMES[random(NAMES.len())];
    (2..)
        .map(|number| format!("{base} {number}"))
        .find(|name| free(name))
        .expect("there is always a next number")
}

/// A colour no bot wears yet, when one is left.
pub fn pick_color(worn: &[String]) -> &'static str {
    let left: Vec<&str> = COLORS
        .into_iter()
        .filter(|color| !worn.iter().any(|worn| worn == color))
        .collect();
    let pool = if left.is_empty() { &COLORS[..] } else { &left };
    pool[random(pool.len())]
}

/// `greetingName` in packages/phone-protocol/src/greeting-name.ts.
fn called(person: &str) -> &str {
    let whole = person.trim_matches(is_js_space);
    let words: Vec<&str> = whole
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() > 1 && LATIN.find(&words.concat()).is_some() {
        return words[0];
    }
    whole
}

fn greeting_in(language: &str, name: &str, person: &str) -> String {
    let person = called(person);
    let to = |before: &str, after: &str| match person {
        "" => String::new(),
        person => format!("{before}{person}{after}"),
    };
    let mut language = language.trim().to_lowercase();
    loop {
        let told = match language.as_str() {
            "es" => format!(
                "Hola{}, soy {name}. ¿Qué te gustaría que hiciera?",
                to(" ", "")
            ),
            "pt" | "pt-br" => format!(
                "Oi{}, eu sou {name}. O que você gostaria que eu fizesse?",
                to(" ", "")
            ),
            "ko" => format!(
                "안녕하세요{}. 저는 {name}입니다. 무엇을 도와드릴까요?",
                to(", ", "님")
            ),
            "zh-tw" | "zh-hant" | "zh-hk" | "zh-mo" => {
                format!("嗨{}，我是 {name}。你想要我幫你做什麼？", to(" ", ""))
            }
            "zh" => format!("你好{}，我是 {name}。你希望我帮你做什么？", to(" ", "")),
            "it" => format!(
                "Ciao{}, sono {name}. Cosa vorresti che facessi?",
                to(" ", "")
            ),
            _ => match language.rfind('-') {
                Some(at) => {
                    language.truncate(at);
                    continue;
                }
                None => format!(
                    "Hi{}, I'm {name}. What would you like me to do?",
                    to(" ", "")
                ),
            },
        };
        return told;
    }
}

pub fn greeting(data: &Path, name: &str) -> String {
    let config = pi_app::config_file(data).unwrap_or_default();
    let set = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let language = Some(set(&config["language"])).filter(|set| !set.trim().is_empty());
    let language = language
        .or_else(|| std::env::var("OMB_HOST_LOCALE").ok())
        .unwrap_or_default();
    greeting_in(&language, name, &set(&config["profile"]["name"]))
}

fn pi_selection(data: &Path, saved: &Value) -> Option<Selection> {
    let selection: Selection = serde_json::from_value(saved.clone()).ok()?;
    let listed = pi_app::is_pi(data, &selection.instance_id)
        && pi_app::offer(data, &selection.instance_id, &selection.model).listed;
    listed.then_some(selection)
}

/// The model saved for new bots, when it is one Pi runs; an error where more than a model is saved.
pub fn saved_model(data: &Path) -> Result<Option<Selection>, String> {
    let config = pi_app::config_file(data)?;
    let Some(saved) = config.get("newBotDefaults") else {
        return Ok(None);
    };
    let empty = |value: &Value| match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(members) => members.is_empty(),
        _ => false,
    };
    let parts = saved.as_object().into_iter().flatten();
    let more = parts
        .filter(|(name, _)| *name != "profile")
        .any(|(_, value)| !empty(value));
    let profile = saved["profile"].as_object().into_iter().flatten();
    if more
        || profile
            .into_iter()
            .any(|(name, _)| name != "modelSelection")
    {
        return Err(
            "New bot defaults that set more than a model are not ported to omb-server".into(),
        );
    }
    Ok(pi_selection(data, &saved["profile"]["modelSelection"]))
}

/// The person's default model when it is Pi's, else the first a Pi engine offers.
pub fn first_model(data: &Path) -> Option<Selection> {
    let config = pi_app::config_file(data).ok()?;
    if let Some(chosen) = pi_selection(data, &config["defaultModelSelection"]) {
        return Some(chosen);
    }
    let engines = config["instances"].as_object().into_iter().flatten();
    let engines = engines.filter(|(_, entry)| entry["hidden"] != true && entry["enabled"] != false);
    let mut engines: Vec<&str> = engines.map(|(name, _)| name.as_str()).collect();
    if config["instances"].get("pi").is_none() {
        engines.push("pi");
    }
    engines
        .into_iter()
        .filter(|engine| pi_app::is_pi(data, engine))
        .find_map(|engine| {
            let list = pi_app::models(data, engine);
            let named = |value: &Value| {
                value
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_owned)
            };
            let options = list["options"].as_array().into_iter().flatten();
            let model = named(&list["default"])
                .or_else(|| options.into_iter().find_map(|option| named(&option["id"])))?;
            Some(Selection {
                instance_id: engine.to_owned(),
                model,
                effort: None,
                variant: None,
            })
        })
}

/// The effort set for new bots, where the model takes it and none was picked.
pub fn with_effort(data: &Path, mut selection: Selection) -> Selection {
    let config = pi_app::config_file(data).unwrap_or_default();
    if let Some(effort) = config["newBots"]["effort"].as_str()
        && selection.effort.is_none()
    {
        let offer = pi_app::offer(data, &selection.instance_id, &selection.model);
        selection.effort = Some(effort.to_owned()).filter(|effort| offer.efforts.contains(effort));
    }
    selection
}

/// `GET /api/bot-defaults`.
pub fn defaults(data: &Path, bots: &[Bot]) -> Reply {
    let saved = match saved_model(data) {
        Ok(saved) => saved,
        Err(why) => return reply::error(StatusCode::NOT_IMPLEMENTED, &why),
    };
    let taken: Vec<String> = bots.iter().map(Bot::name).collect();
    let profile = saved.map_or_else(|| json!({}), |saved| json!({ "modelSelection": saved }));
    let none = json!({ "instanceId": "", "model": "" });
    reply::json(
        StatusCode::OK,
        &json!({
            "defaults": { "profile": profile, "memory": {}, "skills": [], "routines": [] },
            "modelSelection": first_model(data).map_or(none, |first| json!(first)),
            "suggestedName": pick_name(&taken),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_bot_greets_in_the_persons_language_by_their_first_name() {
        for (language, person, told) in [
            ("", "", "Hi, I'm B. What would you like me to do?"),
            (
                "en-US",
                "Ada Lovelace",
                "Hi Ada, I'm B. What would you like me to do?",
            ),
            (
                "ko-KR",
                "김 철수",
                "안녕하세요, 김 철수님. 저는 B입니다. 무엇을 도와드릴까요?",
            ),
            ("zh-Hant-TW", "", "嗨，我是 B。你想要我幫你做什麼？"),
            (
                "pt-PT",
                " Zoë ",
                "Oi Zoë, eu sou B. O que você gostaria que eu fizesse?",
            ),
        ] {
            assert_eq!(greeting_in(language, "B", person), told, "{language}");
        }
    }

    #[test]
    fn a_picked_name_and_colour_are_free_while_one_is_left() {
        let taken: Vec<String> = NAMES[1..].iter().map(|name| name.to_uppercase()).collect();
        assert_eq!(pick_name(&taken), NAMES[0]);
        let all: Vec<String> = NAMES.iter().map(|name| (*name).to_owned()).collect();
        assert!(pick_name(&all).ends_with(" 2"));
        let worn: Vec<String> = COLORS[1..].iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(pick_color(&worn), COLORS[0]);
    }

    #[test]
    fn a_bot_is_not_made_without_what_was_asked_to_hold_it_back() {
        for name in [
            "settings",
            "preset",
            "approvalMode",
            "toolScope",
            "visibility",
            "somethingNew",
        ] {
            let asked = json!({ "name": "B", name: {} });
            let refused = read(&[], asked.as_object().unwrap()).err().unwrap();
            assert_eq!(refused.0, StatusCode::NOT_IMPLEMENTED, "{name}");
        }
    }
}
