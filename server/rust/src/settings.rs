//! Saving settings (`PUT /api/config` in server/routes/config.ts, `saveConfig` in server/config.ts and
//! server/config-backup.ts). Security: config.json holds every credential of the install. A file that cannot be read is
//! never replaced, a dated copy is written before each save, and only the members listed here are changed.

use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;
use omb_gate::json::{is_js_space, utf16_len};
use serde_json::{Map, Value, json};

use crate::bot_edit;
use crate::commands;
use crate::messages::Error;
use crate::pi_app;
use crate::sessions::now;
use crate::stored;

const COPIES: usize = 10;
const COPY: &str = "config.json.bak.";

#[derive(Clone, Copy)]
enum Kind {
    Switch,
    Whole(u64, u64),
    /// At most this many UTF-16 units, and at least the first number.
    Text(usize, usize),
    /// The same with the space around it taken off first.
    Trimmed(usize, usize),
    Hints,
    Currency,
    Prices,
    Effort,
    Picture,
    Pins,
}

/// The section, the member, what it takes, and whether null takes it out.
const MEMBERS: [(&str, &str, Kind, bool); 28] = [
    ("profile", "name", Kind::Text(0, usize::MAX), false),
    ("profile", "email", Kind::Text(0, usize::MAX), false),
    ("profile", "aboutMe", Kind::Text(0, 24_000), false),
    ("profile", "avatarUrl", Kind::Picture, false),
    ("onboarding", "completedAt", Kind::Trimmed(0, 40), false),
    ("onboarding", "version", Kind::Whole(0, 1_000), false),
    ("onboarding", "reelSeen", Kind::Switch, false),
    ("onboarding", "hintsSeen", Kind::Hints, false),
    ("onboarding", "firstTurnAt", Kind::Trimmed(0, 40), false),
    ("threads", "maxConcurrentPerBot", Kind::Whole(1, 16), false),
    (
        "threads",
        "eventLogMaxBytes",
        Kind::Whole(262_144, 4_294_967_296),
        true,
    ),
    (
        "threads",
        "eventLogRetentionDays",
        Kind::Whole(1, 3_650),
        true,
    ),
    ("threads", "autoArchive", Kind::Switch, true),
    ("threads", "autoArchiveDays", Kind::Whole(1, 3_650), true),
    ("threads", "questionNudge", Kind::Switch, true),
    (
        "threads",
        "questionNudgeMinutes",
        Kind::Whole(1, 1_440),
        true,
    ),
    ("features", "showToolCalls", Kind::Switch, false),
    ("features", "threadTabs", Kind::Switch, false),
    ("features", "suggestedReplies", Kind::Switch, false),
    ("features", "promotions", Kind::Switch, false),
    ("features", "pointAndAsk", Kind::Switch, false),
    ("features", "continueAfterLimit", Kind::Switch, false),
    ("privacy", "offTheGrid", Kind::Switch, false),
    ("privacy", "usageData", Kind::Switch, false),
    ("privacy", "dailyCheckin", Kind::Switch, false),
    ("billing", "currency", Kind::Currency, false),
    ("billing", "prices", Kind::Prices, false),
    ("newBots", "effort", Kind::Effort, true),
];

type Refusal = (StatusCode, String);

fn wrong(why: String) -> Refusal {
    (StatusCode::BAD_REQUEST, why)
}

fn checked(at: &str, kind: Kind, value: &Value) -> Result<Value, Refusal> {
    let expected = |what: &str| Err(wrong(format!("{at} must be {what}")));
    let sized = |text: &str, least: usize, most: usize| {
        let units = utf16_len(text);
        (least..=most).contains(&units)
    };
    match kind {
        Kind::Switch if value.is_boolean() => Ok(value.clone()),
        Kind::Switch => expected("true or false"),
        Kind::Whole(least, most) => match value.as_f64() {
            Some(number)
                if number.fract() == 0.0 && (least as f64..=most as f64).contains(&number) =>
            {
                Ok((number as u64).into())
            }
            _ => expected(&format!("a whole number from {least} to {most}")),
        },
        Kind::Text(least, most) => match value.as_str() {
            Some(text) if sized(text, least, most) => Ok(value.clone()),
            Some(_) => expected(&format!("{least} to {most} characters")),
            None => expected("text"),
        },
        Kind::Trimmed(least, most) => {
            let text = value.as_str().map(|text| text.trim_matches(is_js_space));
            match text {
                Some(text) if sized(text, least, most) => Ok(text.into()),
                Some(_) => expected(&format!("{least} to {most} characters")),
                None => expected("text"),
            }
        }
        Kind::Hints => match value.as_array() {
            Some(hints) if hints.len() <= 100 => {
                let hints = hints.iter();
                let hints = hints.map(|hint| checked(at, Kind::Trimmed(1, 60), hint));
                Ok(hints.collect::<Result<Vec<_>, _>>()?.into())
            }
            _ => expected("a list of at most 100"),
        },
        Kind::Currency => {
            let three =
                |code: &str| code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase());
            match value.as_str() {
                Some(code) if three(code) => Ok(value.clone()),
                _ => expected("a three-letter currency code"),
            }
        }
        Kind::Prices => {
            let Some(models) = value.as_object() else {
                return expected("prices by model");
            };
            let mut kept = Map::new();
            for (model, price) in models {
                if !sized(model, 1, 160) {
                    return expected("prices by model");
                }
                let mut each = Map::new();
                for name in [
                    "inputPerMillion",
                    "outputPerMillion",
                    "cachedInputPerMillion",
                ] {
                    let given = price.get(name);
                    let fits = |price: f64| (0.0..=1_000_000.0).contains(&price);
                    match given {
                        Some(given) if given.as_f64().is_some_and(fits) => {
                            each.insert(name.into(), given.clone());
                        }
                        None if name == "cachedInputPerMillion" => {}
                        _ => return expected("prices from 0 to 1000000 per million tokens"),
                    }
                }
                kept.insert(model.clone(), each.into());
            }
            Ok(kept.into())
        }
        Kind::Effort => match value.as_str() {
            Some(effort) if pi_app::is_effort(effort) => Ok(value.clone()),
            _ => expected("an effort level"),
        },
        Kind::Picture => match value.as_str() {
            Some(url) if url.is_empty() || bot_edit::is_picture(url) => Ok(value.clone()),
            _ => expected("a stored PNG, JPEG, GIF, or WebP attachment"),
        },
        Kind::Pins => {
            let offered = |name: &Value| name.as_str().is_some_and(commands::is_offered);
            match value.as_array() {
                Some(names) if names.iter().all(offered) => {
                    Ok(commands::pinned(&json!({ "pinnedSkills": names })).into())
                }
                _ => expected("a list of skill names that are not built-in commands"),
            }
        }
    }
}

/// What a request changes, or why it changes nothing.
fn patch(data: &Path, body: &Value) -> Result<Map<String, Value>, Refusal> {
    let asked = body
        .as_object()
        .ok_or(wrong("settings must be a JSON object".into()))?;
    let ported = |what: &str| {
        let why = format!("saving {what} is not ported to omb-server");
        (StatusCode::NOT_IMPLEMENTED, why)
    };
    let mut patch = Map::new();
    for (section, value) in asked {
        let section = section.as_str();
        let set = match section {
            "language" => checked(section, Kind::Text(0, usize::MAX), value)?,
            "computerName" => checked(section, Kind::Trimmed(0, 63), value)?,
            "pinnedSkills" => checked(section, Kind::Pins, value)?,
            "defaultModelSelection" => model(data, value)?,
            "automaticRecovery" => recovery(data, value)?,
            _ if MEMBERS.iter().any(|member| member.0 == section) => {
                let members = value
                    .as_object()
                    .ok_or(wrong(format!("{section} must be a JSON object")))?;
                let mut set = Map::new();
                for (name, value) in members {
                    let at = format!("{section}.{name}");
                    let known = |member: &&(&str, &str, Kind, bool)| {
                        member.0 == section && member.1 == name
                    };
                    let (_, _, kind, clears) =
                        MEMBERS.iter().find(known).ok_or_else(|| ported(&at))?;
                    let value = match value {
                        Value::Null if *clears => Value::Null,
                        value => checked(&at, *kind, value)?,
                    };
                    set.insert(name.clone(), value);
                }
                set.into()
            }
            _ => return Err(ported(section)),
        };
        patch.insert(section.into(), set);
    }
    if patch.is_empty() {
        return Err(wrong("nothing to save".into()));
    }
    Ok(patch)
}

fn model(data: &Path, value: &Value) -> Result<Value, Refusal> {
    let word = |name: &str, most: usize| {
        let at = format!("defaultModelSelection.{name}");
        checked(&at, Kind::Trimmed(1, most), &value[name])
    };
    let mut kept = Map::new();
    kept.insert("instanceId".into(), word("instanceId", 200)?);
    kept.insert("model".into(), word("model", 500)?);
    if let Some(effort) = value.get("effort") {
        let effort = checked("defaultModelSelection.effort", Kind::Effort, effort)?;
        kept.insert("effort".into(), effort);
    }
    let engine = kept["instanceId"].as_str().unwrap_or_default();
    if value.get("variant").is_some() || !pi_app::is_pi(data, engine) {
        let why = "a default model that is not Pi's is not ported to omb-server";
        return Err((StatusCode::NOT_IMPLEMENTED, why.into()));
    }
    Ok(kept.into())
}

/// The backup model, which stays saved while it is switched off.
fn recovery(data: &Path, value: &Value) -> Result<Value, Refusal> {
    let at = "automaticRecovery";
    let enabled = checked(&format!("{at}.enabled"), Kind::Switch, &value["enabled"])?;
    let Some(backup) = value.get("backup") else {
        return match enabled == true {
            true => Err(wrong(format!("{at}.backup must name a model"))),
            false => Ok(json!({ "enabled": enabled })),
        };
    };
    let word = |name: &str, most: usize| {
        checked(
            &format!("{at}.backup.{name}"),
            Kind::Trimmed(1, most),
            &backup[name],
        )
    };
    let (engine, model) = (word("instanceId", 200)?, word("model", 500)?);
    if !model.as_str().is_some_and(|model| model.contains('/')) {
        return Err(wrong(format!("{at}.backup.model must be provider/model")));
    }
    if !pi_app::is_pi(data, engine.as_str().unwrap_or_default()) {
        let why = "a backup that is not Pi's is not ported to omb-server";
        return Err((StatusCode::NOT_IMPLEMENTED, why.into()));
    }
    Ok(json!({ "enabled": enabled, "backup": { "instanceId": engine, "model": model } }))
}

/// `defaultBotThreads`: one for each 2 GB of memory, from 3 to 16.
fn threads_here() -> u64 {
    // SAFETY: sysconf(3) takes no pointers and answers -1 for what it does not know.
    let (pages, page) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let bytes = pages.max(0) as f64 * page.max(0) as f64;
    ((bytes / 2_147_483_648.0).round() as u64).clamp(3, 16)
}

fn apply(config: &mut Map<String, Value>, patch: Map<String, Value>) {
    for (section, value) in patch {
        let Value::Object(members) = value else {
            config.insert(section, value);
            continue;
        };
        if section == "defaultModelSelection" {
            if let Some(defaults) = config
                .get_mut("newBotDefaults")
                .and_then(Value::as_object_mut)
            {
                let profile = defaults.entry("profile").or_insert_with(|| json!({}));
                profile["modelSelection"] = members.clone().into();
            }
            config.insert(section, members.into());
            continue;
        }
        let saved = config.get(&section).and_then(Value::as_object).cloned();
        let mut merged = saved.unwrap_or_else(|| {
            let mut fresh = Map::new();
            if section == "threads" {
                fresh.insert("maxConcurrentPerBot".into(), threads_here().into());
            }
            fresh
        });
        for (name, value) in members {
            if value.is_null() {
                merged.shift_remove(&name);
            } else {
                merged.insert(name, value);
            }
        }
        config.insert(section, merged.into());
    }
}

/// When a dated copy was made, and which it was within that second.
fn copy_order(name: &str) -> Option<(String, u64)> {
    let digits =
        |text: &str, count| text.len() == count && text.bytes().all(|b| b.is_ascii_digit());
    let mut parts = name.strip_prefix(COPY)?.split('-');
    let (day, time) = (parts.next()?, parts.next()?);
    let number = match parts.next() {
        Some(number) => number.parse().ok()?,
        None => 0,
    };
    let dated = digits(day, 8) && digits(time, 6) && parts.next().is_none();
    dated.then(|| (format!("{day}-{time}"), number))
}

fn copies(data: &Path) -> Vec<((String, u64), String)> {
    let entries = fs::read_dir(data).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let mut copies: Vec<_> = names
        .filter_map(|name| Some((copy_order(&name)?, name)))
        .collect();
    copies.sort();
    copies
}

/// Keeps the file as it is now beside it, and only the newest copies.
fn keep_copy(data: &Path, text: &str, at: f64) -> Result<(), Error> {
    let stamp: String = crate::turns::iso(at)
        .chars()
        .take(19)
        .filter(|c| !matches!(c, '-' | ':'))
        .map(|c| if c == 'T' { '-' } else { c })
        .collect();
    let same = copies(data);
    let same = same.iter().filter(|((made, _), _)| *made == stamp);
    let name = match same.map(|((_, number), _)| number + 1).max() {
        None => format!("{COPY}{stamp}"),
        Some(number) => format!("{COPY}{stamp}-{number}"),
    };
    stored::write(data, &name, text)?;
    let copies = copies(data);
    let over = copies.len().saturating_sub(COPIES);
    for (_, old) in copies.iter().filter(|(_, copy)| *copy != name).take(over) {
        let _ = fs::remove_file(data.join(old));
    }
    Ok(())
}

pub fn save(data: &Path, body: &Value) -> Result<(), Refusal> {
    let patch = patch(data, body)?;
    change(data, |config| {
        apply(config, patch);
        true
    })
    .map(drop)
}

/// Saves what `edit` makes of the settings, when it says it changed them, and answers with the settings as they are.
pub fn change(
    data: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> bool,
) -> Result<Value, Refusal> {
    static CHANGING: Mutex<()> = Mutex::new(());
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    let file = data.join("config.json");
    let kept = |why: &str| {
        let why = format!(
            "The settings file {} was left as it is because {why}, so nothing was saved.",
            file.display()
        );
        (StatusCode::SERVICE_UNAVAILABLE, why)
    };
    let text = match fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(kept("it could not be read")),
    };
    // A JSON error can quote the file, and the file holds credentials.
    let config = text
        .as_deref()
        .map(serde_json::from_str::<Map<String, Value>>);
    let mut config = config
        .transpose()
        .map_err(|_| kept("it is not a settings file"))?
        .unwrap_or_default();
    if !edit(&mut config) {
        return Ok(config.into());
    }
    if let Some(text) = &text {
        keep_copy(data, text, now()).map_err(|_| kept("its dated copy could not be written"))?;
    }
    let text = serde_json::to_string_pretty(&config).expect("settings are plain JSON");
    stored::write(data, "config.json", &text).map_err(|_| kept("it could not be written"))?;
    Ok(config.into())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn folder(config: &str) -> PathBuf {
        let data = std::env::temp_dir().join(format!("omb-settings-{}", crate::engine::uuid()));
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("config.json"), config).unwrap();
        data
    }

    #[test]
    fn a_save_leaves_every_other_setting_and_a_copy_of_the_old_file() {
        let before = r#"{"openai":{"key":"sk-held"},"future":{"n":1.5},"threads":{"maxConcurrentPerBot":2,"autoArchiveDays":9}}"#;
        let data = folder(before);
        let body = json!({ "language": "ko", "threads": { "autoArchiveDays": null, "autoArchive": false } });
        save(&data, &body).unwrap();
        let after: Value =
            serde_json::from_str(&fs::read_to_string(data.join("config.json")).unwrap()).unwrap();
        assert_eq!(
            after,
            json!({
                "openai": { "key": "sk-held" },
                "future": { "n": 1.5 },
                "threads": { "maxConcurrentPerBot": 2, "autoArchive": false },
                "language": "ko",
            })
        );
        let copies = copies(&data);
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read_to_string(data.join(&copies[0].1)).unwrap(), before);
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn pinning_one_more_skill_keeps_those_pinned_before() {
        let data = folder(r#"{"pinnedSkills":["ui-diff","goal","ui-diff"]}"#);
        let told = || json!(commands::pinned(&pi_app::config_file(&data).unwrap()));
        assert_eq!(told(), json!(["ui-diff"]));
        let mut names = told();
        names.as_array_mut().unwrap().push("n-whys".into());
        save(&data, &json!({ "pinnedSkills": names })).unwrap();
        assert_eq!(told(), json!(["ui-diff", "n-whys"]));
        for wrong in [
            json!(["goal"]),
            json!(["Bad_Name"]),
            json!([3]),
            json!("n-whys"),
            json!(null),
        ] {
            let refused = save(&data, &json!({ "pinnedSkills": wrong })).unwrap_err();
            assert_eq!(refused.0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(told(), json!(["ui-diff", "n-whys"]));
        save(&data, &json!({ "pinnedSkills": [] })).unwrap();
        assert_eq!(told(), json!([]));
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_file_that_is_not_settings_is_never_replaced() {
        for text in ["{ \"openai\": ", "[]", ""] {
            let data = folder(text);
            let refused = save(&data, &json!({ "language": "ko" })).unwrap_err();
            assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(fs::read_to_string(data.join("config.json")).unwrap(), text);
            fs::remove_dir_all(data).unwrap();
        }
    }

    #[test]
    fn a_setting_that_is_not_listed_saves_nothing_at_all() {
        let data = folder("{}");
        for body in [
            json!({ "language": "ko", "openai": { "key": "k" } }),
            json!({ "budgets": {} }),
            json!({ "safetyFloor": { "enabled": false } }),
            json!({ "everyBotRules": "" }),
            json!({ "features": { "showToolCalls": true, "sharedComputers": true } }),
            json!({ "instances": {} }),
        ] {
            assert_eq!(
                save(&data, &body).unwrap_err().0,
                StatusCode::NOT_IMPLEMENTED,
                "{body}"
            );
        }
        assert_eq!(fs::read_to_string(data.join("config.json")).unwrap(), "{}");
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_newest_copies_are_kept_in_the_order_they_were_made() {
        let data = folder("{}");
        for number in 0..12 {
            keep_copy(&data, &number.to_string(), 0.0).unwrap();
        }
        let copies = copies(&data);
        assert_eq!(copies.len(), COPIES);
        assert_eq!(
            copies.last().unwrap().1,
            "config.json.bak.19700101-000000-11"
        );
        fs::remove_dir_all(data).unwrap();
    }
}
