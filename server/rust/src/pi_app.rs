//! `GET /api/config` and `GET /api/instances` for an app that runs Pi alone (`configStatus` in server/index.ts and
//! `describe` in server/harness/registry.ts). Security: a feature this server does not have is told as off, whatever
//! `config.json` holds, and no key it holds is read out.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hyper::StatusCode;
use serde_json::{Map, Value, json};

use crate::browser::Browser;
use crate::pi_models;
use crate::programs;
use crate::reply::{self, Reply};
use crate::stored;

const DEFAULTS: &str = include_str!("pi_config.json");
const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const INSTALL: &str = "npm install -g @earendil-works/pi-coding-agent";
const VERSION_WAIT: Duration = Duration::from_secs(8);

pub fn config_file(data: &Path) -> Result<Value, String> {
    match stored::read(data, "config.json").map_err(|error| error.to_string())? {
        Some(text) => stored::lossy(&text).map_err(|error| error.to_string()),
        None => Ok(json!({})),
    }
}

fn managed(data: &Path) -> Option<&'static str> {
    if std::env::var_os("OMB_CLOUD_ROLE").is_some() {
        return Some("a cloud server's settings are not ported to omb-server");
    }
    data.join("managed-policy.json")
        .exists()
        .then_some("an organisation's settings are not ported to omb-server")
}

fn status(config: &Value, off_the_grid: bool, do_not_track: bool) -> Value {
    let mut out: Value = serde_json::from_str(DEFAULTS).expect("the defaults are JSON");
    for name in ["language", "computerName", "everyBotRules"] {
        if config[name].is_string() {
            out[name] = config[name].clone();
        }
    }
    out["pinnedSkills"] = crate::commands::pinned(config).into();
    let text = |value: &Value| value.as_str().map(str::to_owned);
    for name in ["name", "email", "aboutMe"] {
        if let Some(set) = text(&config["profile"][name]) {
            out["profile"][name] = set.into();
        }
    }
    if let Some(avatar) = text(&config["profile"]["avatarUrl"]).filter(|url| !url.is_empty()) {
        out["profile"]["avatarUrl"] = avatar.into();
    }
    let onboarding = &config["onboarding"];
    for name in ["completedAt", "version", "reelSeen", "hintsSeen"] {
        if !onboarding[name].is_null() {
            out["onboarding"][name] = onboarding[name].clone();
        }
    }
    if text(&onboarding["firstTurnAt"]).is_some_and(|at| !at.is_empty()) {
        out["onboarding"]["firstTurnAt"] = onboarding["firstTurnAt"].clone();
    }
    for name in ["monthlyUsd", "warnAtPercent"] {
        if config["budgets"][name].is_number() {
            out["budgets"][name] = config["budgets"][name].clone();
        }
    }
    for (group, name) in [
        ("billing", "currency"),
        ("billing", "prices"),
        ("decisions", "retentionDays"),
        ("safetyFloor", "enabled"),
        ("threads", "maxConcurrentPerBot"),
        ("threads", "autoArchive"),
        ("threads", "questionNudge"),
        ("features", "showToolCalls"),
        ("features", "threadTabs"),
        ("features", "suggestedReplies"),
        ("features", "promotions"),
        ("features", "pointAndAsk"),
        ("features", "continueAfterLimit"),
    ] {
        if !config[group][name].is_null() {
            out[group][name] = config[group][name].clone();
        }
    }
    if config["automaticRecovery"].is_object() {
        out["automaticRecovery"] = config["automaticRecovery"].clone();
    }
    for (switch, name) in [
        ("autoArchive", "autoArchiveDays"),
        ("questionNudge", "questionNudgeMinutes"),
    ] {
        if config["threads"][switch] != false && config["threads"][name].is_u64() {
            out["threads"][name] = config["threads"][name].clone();
        }
    }
    for name in ["eventLogMaxBytes", "eventLogRetentionDays"] {
        if config["threads"][name].is_u64() {
            out["threads"][name] = config["threads"][name].clone();
        }
    }
    if let Some(effort) = text(&config["newBots"]["effort"]) {
        out["newBots"] = json!({ "effort": effort });
    }
    let saved = &config["privacy"];
    let grid = off_the_grid || saved["offTheGrid"] == true;
    let usage = saved["usageData"] != false;
    let checkin = saved["dailyCheckin"] != false;
    out["privacy"] = json!({
        "offTheGrid": grid,
        "usageDataChoice": usage,
        "dailyCheckinChoice": checkin,
        "usageData": usage && !grid && !do_not_track,
        "dailyCheckin": checkin && !grid,
    });
    if off_the_grid {
        out["privacy"]["offTheGridForcedBy"] = "OMB_OFF_THE_GRID".into();
    }
    out
}

/// The settings as the app is told them, or why it is not.
pub fn told(data: &Path, browser: &Browser) -> Result<Value, (StatusCode, String)> {
    if let Some(why) = managed(data) {
        return Err((StatusCode::NOT_IMPLEMENTED, why.into()));
    }
    let set = |name: &str| std::env::var(name).is_ok_and(|value| value == "1");
    config_file(data)
        .map(|config| {
            let mut out = status(&config, set("OMB_OFF_THE_GRID"), set("DO_NOT_TRACK"));
            browser.tell(data, &config, &mut out);
            out
        })
        .map_err(|why| {
            let why = format!("config.json: {why}");
            (StatusCode::INTERNAL_SERVER_ERROR, why)
        })
}

pub fn config(data: &Path, browser: &Browser) -> Reply {
    match told(data, browser) {
        Ok(told) => reply::json(StatusCode::OK, &told),
        Err((status, why)) => reply::error(status, &why),
    }
}

fn on_path(name: &str) -> Vec<String> {
    std::env::split_paths(&programs::path())
        .map(|folder| folder.join(name))
        .filter(|file| file.exists())
        .map(|file| file.to_string_lossy().into_owned())
        .collect()
}

fn version(cli: &str, environment: Option<&Map<String, Value>>) -> Option<String> {
    let mut command = Command::new(cli);
    command
        .arg("--version")
        .env("PATH", programs::path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (name, value) in environment.into_iter().flatten() {
        if let Some(value) = value.as_str() {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > VERSION_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut said = String::new();
    child.stdout.take()?.read_to_string(&mut said).ok()?;
    Some(said.trim().to_owned()).filter(|said| !said.is_empty())
}

/// Where an engine's list is kept, unless its name cannot name a file.
pub fn models_file(instance: &str) -> Option<String> {
    let plain = !instance.is_empty()
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    plain.then(|| format!("providers/engine-models/{instance}.json"))
}

pub fn models(data: &Path, instance: &str) -> Value {
    let read = models_file(instance)
        .and_then(|file| std::fs::read_to_string(data.join(file)).ok())
        .and_then(|text| stored::lossy::<Value>(&text).ok());
    match read {
        Some(list) if list["default"].is_string() && list["options"].is_array() => {
            json!({ "default": list["default"], "options": list["options"] })
        }
        _ => json!({ "default": "", "options": [] }),
    }
}

pub fn model_label(data: &Path, instance: &str, model: &str) -> String {
    let list = models(data, instance);
    let mut options = list["options"].as_array().into_iter().flatten();
    let option = options.find(|one| one["id"] == *model);
    let label = option.and_then(|option| option["label"].as_str());
    label.unwrap_or(model).to_owned()
}

pub fn is_pi(data: &Path, instance: &str) -> bool {
    config_file(data).is_ok_and(|config| match config["instances"].get(instance) {
        Some(entry) => entry["driver"] == "piAgent",
        None => instance == "pi",
    })
}

pub fn is_effort(effort: &str) -> bool {
    effort == "ultra" || EFFORTS.contains(&effort)
}

/// What a Pi engine says of a model: whether its saved list has it, and the efforts it takes.
pub struct Offer {
    pub listed: bool,
    pub efforts: Vec<String>,
}

pub fn offer(data: &Path, instance: &str, model: &str) -> Offer {
    let list = models(data, instance);
    let mut options = list["options"].as_array().into_iter().flatten();
    let option = options.find(|option| option["id"] == model);
    let efforts = option
        .and_then(|option| option["effortLevels"].as_array())
        .map(|levels| {
            let levels = levels.iter().filter_map(Value::as_str);
            levels.map(str::to_owned).collect()
        });
    Offer {
        listed: option.is_some() || list["default"] == model,
        efforts: efforts.unwrap_or_else(|| EFFORTS.map(str::to_owned).to_vec()),
    }
}

pub fn cli(entry: &Value) -> &str {
    let named = entry["config"]["cli"].as_str().map(str::trim);
    named.filter(|cli| !cli.is_empty()).unwrap_or("pi")
}

fn instance(data: &Path, browser: bool, id: &str, entry: &Value) -> Value {
    let run = cli(entry);
    let snapshot = match version(run, entry["environment"].as_object()) {
        Some(version) => json!({ "state": "available", "version": version, "authenticated": true }),
        None => json!({
            "state": "unavailable",
            "reason": format!("`{run}` CLI not found"),
            "reasonCode": { "code": "cli-not-found", "params": { "cli": run } },
        }),
    };
    let mut out = json!({
        "instanceId": id,
        "driverKind": "piAgent",
        "displayName": entry["displayName"].as_str().unwrap_or("pi"),
        "snapshot": snapshot,
        "models": models(data, id),
        "capabilities": {
            "computerMcp": false,
            "agentsMcp": true,
            "composioMcp": false,
            "phoneMcp": false,
            "deviceMcp": false,
            "dataMcp": false,
            "emailMcp": false,
            "browserMcp": browser,
            "images": true,
            "nativeImageInput": true,
            "effortLevels": EFFORTS,
            "modelVariants": false,
            "queueing": true,
            "steerImages": false,
            "localComputerMcp": false,
            "approvalReview": false,
            "backgroundText": false,
        },
        "access": entry["access"].as_str().unwrap_or("custom"),
        "install": {
            "command": { "darwin": INSTALL, "linux": INSTALL, "win32": INSTALL },
            "needsNode": true,
            "docsUrl": "https://pi.dev",
            "platform": if cfg!(target_os = "macos") { "darwin" } else { "linux" },
        },
        "cliDefault": "pi",
        "cliCandidates": on_path("pi"),
    });
    if let Some(cli) = entry["config"]["cli"].as_str() {
        out["cli"] = cli.into();
    }
    if entry["enabled"].is_boolean() {
        out["enabled"] = entry["enabled"].clone();
    }
    out
}

pub fn refresh_models(data: &Path, id: &str) -> Result<(), String> {
    let config = config_file(data)?;
    pi_models::refresh(data, id, &config["instances"][id])
}

/// `own`: this server may keep the lists it reads.
pub fn instances(data: &Path, browser: &Browser, own: bool) -> Reply {
    if let Some(why) = managed(data) {
        return reply::error(StatusCode::NOT_IMPLEMENTED, why);
    }
    let config = match config_file(data) {
        Ok(config) => config,
        Err(why) => {
            return reply::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("config.json: {why}"),
            );
        }
    };
    let mut entries = config["instances"].as_object().cloned().unwrap_or_default();
    entries
        .entry("pi")
        .or_insert_with(|| json!({ "driver": "piAgent" }));
    let browser = browser.is_ready(data);
    let shown: Vec<Value> = entries
        .iter()
        .filter(|(_, entry)| entry["driver"] == "piAgent" && entry["hidden"] != true)
        .map(|(id, entry)| {
            if own && entry["enabled"] != false {
                pi_models::keep(data, id, entry);
            }
            instance(data, browser, id, entry)
        })
        .collect();
    reply::json(
        StatusCode::OK,
        &json!({ "instances": shown, "claudeSignIn": "in-app" }),
    )
}

pub fn published_apps() -> Reply {
    reply::json(StatusCode::OK, &json!({ "apps": [] }))
}

pub fn connected_apps() -> Reply {
    reply::json(
        StatusCode::OK,
        &json!({ "configured": false, "credentialStore": "ok", "services": {} }),
    )
}

/// No app can be connected here, so none is offered.
pub fn app_catalog() -> Reply {
    let body = json!({
        "configured": false, "mode": "unavailable", "setup": "service-unavailable", "source": "curated", "cards": [],
    });
    reply::json(StatusCode::OK, &body)
}

pub fn email() -> Reply {
    let why = "Mailboxes are not in this app yet.";
    let body = json!({ "state": "unavailable", "accounts": [], "reason": why });
    reply::json(StatusCode::OK, &body)
}

/// Events of connected apps start nothing here, and no plan's usage is read.
pub fn app_triggers() -> Reply {
    let service = json!({ "available": false, "reason": "self-hosted" });
    let body = json!({ "triggers": [], "attempts": [], "service": service });
    reply::json(StatusCode::OK, &body)
}

pub fn limit_resets() -> Reply {
    reply::json(StatusCode::OK, &json!({ "checkedAt": 0, "engines": [] }))
}

pub fn announcements() -> Reply {
    reply::json(StatusCode::OK, &json!({ "cards": [], "disabled": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_person_set_reads_as_the_node_server_tells_it() {
        let case: Value = serde_json::from_str(include_str!("pi_config.vectors.json"))
            .expect("the vectors are JSON");
        let ours = status(&case["config"], false, false);
        for name in ["workflows", "skillFinder", "teamMap"] {
            assert_eq!(
                ours["features"][name], false,
                "{name} has no routes here, so no menu may open it"
            );
        }
        for name in [
            "language",
            "computerName",
            "everyBotRules",
            "pinnedSkills",
            "profile",
            "onboarding",
            "billing",
            "budgets",
            "decisions",
            "safetyFloor",
            "privacy",
            "threads",
            "newBots",
        ] {
            assert_eq!(ours[name], case["node"][name], "{name}");
        }
        for name in [
            "showToolCalls",
            "threadTabs",
            "suggestedReplies",
            "promotions",
            "pointAndAsk",
            "continueAfterLimit",
        ] {
            assert_eq!(
                ours["features"][name], case["node"]["features"][name],
                "{name}"
            );
        }
    }

    #[test]
    fn pictures_go_to_pi_with_a_message_of_their_own() {
        let told = instance(Path::new("/nonexistent"), false, "pi", &json!({}));
        let told = &told["capabilities"];
        assert_eq!(told["images"], true);
        assert_eq!(told["nativeImageInput"], true);
        assert_eq!(told["steerImages"], false);
    }

    #[test]
    fn a_saved_key_or_a_dropped_feature_is_never_told_as_on() {
        let config = json!({
            "openai": { "key": "sk-held-secret" },
            "features": { "browser": true, "sharedComputers": true },
        });
        let ours = status(&config, false, false);
        assert!(!ours.to_string().contains("sk-held-secret"));
        assert_eq!(ours["openai"], json!({ "configured": false }));
        assert_eq!(ours["features"]["browser"], false);
        assert_eq!(ours["features"]["sharedComputers"], false);
    }
}
