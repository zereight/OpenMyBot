//! Which turns this server may run. Security: it knows none of the limits a person can put on a bot, so it runs only
//! a bot and a folder that name nothing but what is listed here. Anything else is refused before anything is stored.

use std::path::{Path, PathBuf};

use omb_gate::json::is_js_space;
use serde_json::{Map, Value, json};

use crate::engine::{self, Launch};
use crate::held::Held;
use crate::{history, limits, pi_app, prompt, sessions, skill_tools, skills, team};

const CONFIG: [&str; 3] = ["instances", "language", "profile"];
/// Settings of other engines, of tools this server mounts none of, and of the app around a turn. None of them limits
/// what a Pi turn may do.
const UNUSED_CONFIG: [&str; 33] = [
    "anthropic",
    "automaticRecovery",
    "box",
    "browserEngine",
    "browserProfiles",
    "cacheKeepWarm",
    "cerebras",
    "composio",
    "decider",
    "deepseek",
    "defaultModelSelection",
    "features",
    "greenference",
    "groq",
    "imageGen",
    "live",
    "localVm",
    "mcpServers",
    "meta",
    "mistral",
    "modelgo",
    "newBotDefaults",
    "newBots",
    "onboarding",
    "openai",
    "openaiCompat",
    "opencodeGo",
    "openrouter",
    "pinnedSkills",
    "privacy",
    "threads",
    "tts",
    "worktrees",
];
const XAI: &str = "xai";
const INSTANCE: [&str; 4] = ["driver", "displayName", "config", "environment"];
const INSTANCE_CONFIG: [&str; 2] = ["cli", "fullAuto"];
/// `mcpServers` and `connectorTools` say which of the tools a turn may use that this server mounts none of.
const BOT: [&str; 56] = [
    "checkWork",
    "installedPackage",
    "playbooks",
    "mcpServers",
    "connectorTools",
    "browserProfile",
    "recordBrowserSteps",
    "id",
    "threadId",
    "name",
    "title",
    "description",
    "soul",
    "soulHash",
    "soulDrift",
    "notifications",
    "color",
    "mascotMaterial",
    "mascotBody",
    "avatarUrl",
    "unread",
    "modelSelection",
    "resumeCursors",
    "createdAt",
    "tasks",
    "autoApprove",
    "approvalMode",
    "mainThreadChoice",
    "mainThreadKept",
    "section",
    "toolScope",
    "toolGuardrails",
    "toolsOff",
    "pinned",
    "pinnedInSection",
    "lastProfileRequestId",
    "browser",
    "computer",
    "composio",
    "assignedSkills",
    "hidden",
    "sidebarHidden",
    "welcomed",
    "lastTeamSetupReceipt",
    "mascotExpression",
    "avatarCrop",
    "voice",
    "speakReplies",
    "voiceNoteEveryReply",
    "newThreadModel",
    "chiefOfStaff",
    "cwd",
    "defaultBot",
    "managedSections",
    "rewound",
    "memoryUpkeep",
];
const THREAD: [&str; 40] = [
    "answering",
    "origin",
    "outside",
    "contextFloor",
    "threadId",
    "title",
    "createdAt",
    "updatedAt",
    "lastThreadOrderAt",
    "resumeCursors",
    "unread",
    "titleFromFirstMessage",
    "titleMode",
    "askedAt",
    "cwd",
    "lastInstanceId",
    "usage",
    "lastReadMessageId",
    "heldUnread",
    "approvalMode",
    "modelSelection",
    "activity",
    "alwaysAllow",
    "autoApprove",
    "lastContextModel",
    "archivedAt",
    "archivedBy",
    "restoredAt",
    "routineRunId",
    "openedBy",
    "closedBy",
    "surface",
    "surfaceSource",
    "link",
    "linkAuto",
    "creationKey",
    "handedMessages",
    "appliedCompactionId",
    "rewound",
    "pinned",
];

pub struct Plan {
    pub instance: String,
    /// The conversation was rewound, which is forgotten once a turn has answered.
    pub rewound: bool,
    /// The bot has moved to a folder of its own since, so what was resumed is left behind.
    pub moved: bool,
    /// The summary this turn's session starts from, which it is then said to have read.
    pub summary: Option<String>,
    /// What the person's lines are called.
    pub person: String,
    /// Whether the library's skills are the bot's too.
    pub library: bool,
    /// When the message was sent, which leads what Pi is asked.
    pub clock: String,
    /// What Pi is told before the person's words.
    pub preamble: Option<String>,
    pub held: Held,
    pub launch: Launch,
}

fn only<'a>(
    value: &'a Value,
    known: &[&str],
    what: &str,
) -> Result<&'a Map<String, Value>, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))?;
    match object.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(format!(
            "{what} sets {key}, which omb-server does not apply yet"
        )),
        None => Ok(object),
    }
}

/// The level the conversation runs at, as `threadApproval` and `approvalModeFor` in
/// packages/phone-protocol/src/approval-mode.ts read it on a computer of one's own.
fn full_access(bot: &Value, task: &Value) -> bool {
    let auto = task.get("autoApprove").or_else(|| bot.get("autoApprove"));
    let mode = task.get("approvalMode").or_else(|| {
        task.get("autoApprove")
            .is_none()
            .then(|| bot.get("approvalMode"))
            .flatten()
    });
    match mode.and_then(Value::as_str) {
        Some("full") => true,
        Some("ask" | "edits" | "auto" | "custom") => false,
        _ => auto != Some(&Value::Bool(true)) && mode.is_none(),
    }
}

/// `piThinkingLevel` in server/drivers/pi-models.ts.
fn thinking(effort: &str) -> Result<&'static str, String> {
    Ok(match effort {
        "none" => "off",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" | "ultra" => "max",
        _ => return Err("the model choice names an effort omb-server does not know".into()),
    })
}

/// What the Node server masks by value, which this server cannot open.
const HELD: [&str; 3] = [
    "member-secrets.json.enc",
    "email.json.enc",
    "boat-sign-in.json",
];

/// `object` without what is left out on purpose, so that anything new is still refused.
fn known(config: &Value) -> Value {
    let mut config = config.clone();
    if let Some(members) = config.as_object_mut() {
        members.retain(|key, _| !UNUSED_CONFIG.contains(&key.as_str()) && key != XAI);
    }
    config
}

/// Where pi runs, and whether that is a move to the bot's folder (`folderToFollow` in server/bot-cwd.ts and the
/// pinned folder of server/index.ts). A folder outside the server's own is never made: a turn
/// in one that is gone fails in the conversation.
fn folder_of(bot: &Value, task: &Value, private: &Path) -> Result<(PathBuf, bool), String> {
    let path = |value: &Value| match value.get("cwd") {
        None => Ok(None),
        Some(Value::String(cwd)) => Ok(Some(PathBuf::from(cwd))),
        Some(_) => Err("the working folder is not a path, which is not ported".to_owned()),
    };
    let (own, pinned) = (path(bot)?, path(task)?);
    let followed = own.clone().filter(|own| {
        pinned
            .as_ref()
            .is_some_and(|pinned| pinned == private || (!pinned.exists() && own.exists()))
    });
    let moved = followed.is_some();
    let cwd = followed.or(pinned).or(own);
    let cwd = cwd.unwrap_or_else(|| private.to_owned());
    if !cwd.is_absolute() {
        return Err("the conversation's working folder is not a whole path".into());
    }
    Ok((cwd, moved))
}

/// Where the conversation's next turn would run.
pub fn working_folder(data: &Path, bot: &Value, thread: &str) -> Result<PathBuf, String> {
    let id = bot["id"].as_str().unwrap_or_default();
    let mut tasks = bot["tasks"].as_array().into_iter().flatten();
    let task = tasks.find(|task| task["threadId"] == *thread);
    let private = data.join("task-workspaces").join(id).join(thread);
    folder_of(bot, task.unwrap_or(&Value::Null), &private).map(|(folder, _)| folder)
}

/// The model a conversation runs on: its own choice, else the bot's.
pub fn selection<'a>(bot: &'a Value, thread: &str) -> &'a Value {
    let mut tasks = bot["tasks"].as_array().into_iter().flatten();
    let task = tasks.find(|task| task["threadId"] == *thread);
    let own = task.and_then(|task| task.get("modelSelection"));
    own.unwrap_or(&bot["modelSelection"])
}

fn sandboxed(env: impl Fn(&str) -> Option<String>) -> bool {
    let is = |name: &str, values: &[&str]| env(name).is_some_and(|set| values.contains(&&*set));
    env("OMB_BOT_BOX").is_some()
        || is("OMB_SERVER_IMAGE", &["1"])
        || is("OMB_IMAGE", &["server"])
        || is("OMB_CLOUD_ROLE", &["home", "team"])
}

/// What the person's lines are called (`userNameFor` in server/index.ts).
pub fn person_of(config: &Value) -> String {
    let name = config["profile"]["name"].as_str().unwrap_or_default();
    let name = name.trim_matches(is_js_space);
    if name.is_empty() { "User" } else { name }.to_owned()
}

/// `bot` as bots.json has it; `spoken` whether someone already wrote in the conversation.
pub fn plan(
    data: &Path,
    extension: Option<&Path>,
    bot: &Value,
    thread: &str,
    messages: &[Value],
    leaf: Option<&str>,
) -> Result<Plan, String> {
    only(bot, &BOT, "the bot")?;
    let id = bot["id"].as_str().ok_or("the bot has no id")?;
    let task = bot["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread))
        .ok_or("no such task")?;
    only(task, &THREAD, "the conversation")?;
    if !full_access(bot, task) {
        return Err("the conversation asks before acting, which is not ported".into());
    }
    if let Some(computer) = bot.get("computer")
        && !["off", "browser", "local"]
            .iter()
            .any(|place| computer == place)
    {
        return Err("the bot works on another computer, which is not ported".into());
    }
    let rewound = task["rewound"] == true;
    if sandboxed(|name| std::env::var(name).ok()) {
        return Err("the bots' sandbox is not ported".into());
    }

    let selection = only(
        selection(bot, thread),
        &["instanceId", "model", "effort"],
        "the model choice",
    )?;
    let text = |name: &str| selection.get(name).and_then(Value::as_str);
    let instance = text("instanceId").ok_or("the bot has no engine")?;
    let (provider, model) = text("model")
        .and_then(|model| model.split_once('/'))
        .ok_or("the bot's model names no provider")?;

    let config = pi_app::config_file(data).map_err(|why| format!("config.json: {why}"))?;
    only(&known(&config), &CONFIG, "config.json")?;
    if let Some(held) = HELD.iter().find(|name| data.join(name).exists()) {
        return Err(format!(
            "{held} holds secrets to keep out of conversations, and omb-server cannot read it yet"
        ));
    }
    if std::env::var_os("OMB_BOAT_SIGN_IN").is_some() {
        return Err("a Boat sign-in is held, which omb-server does not mask yet".into());
    }
    let unnamed = json!({ "driver": "piAgent" });
    let entry = match config["instances"].get(instance) {
        None if instance == "pi" => &unnamed,
        entry => entry.unwrap_or(&Value::Null),
    };
    only(entry, &INSTANCE, "the engine")?;
    if entry["driver"] != "piAgent" {
        return Err("only a Pi engine runs on omb-server".into());
    }
    if let Some(settings) = entry.get("config") {
        only(settings, &INSTANCE_CONFIG, "the engine's settings")?;
        if settings["fullAuto"] == true {
            return Err("fullAuto is not ported".into());
        }
    }
    let environment = match entry.get("environment") {
        None => Vec::new(),
        Some(set) => set
            .as_object()
            .ok_or("the engine's environment is not an object")?
            .iter()
            .map(|(name, value)| {
                let value = value
                    .as_str()
                    .ok_or("the engine's environment holds a non-text value")?;
                Ok((name.clone(), value.to_owned()))
            })
            .collect::<Result<_, String>>()?,
    };

    let extension = extension
        .filter(|extension| extension.is_file())
        .ok_or("omb-server was not given the extension Pi turns load (--pi-extension)")?;
    let mut limits = limits::of(data, bot)?;
    let workspace = data.join("task-workspaces").join(id).join(thread);
    let (cwd, moved) = folder_of(bot, task, &workspace)?;
    if let Some(default) = bot.get("defaultBot")
        && default
            .as_object()
            .is_none_or(|default| default.contains_key("person"))
    {
        return Err("a person's own MausBot is not ported".into());
    }
    let person = person_of(&config);
    let session_dir = engine::session_dir(data, instance, id, thread);
    let summary = history::summarized(messages, leaf)
        .filter(|summary| task["appliedCompactionId"] != summary.as_str());
    let resume = (!moved && !rewound && summary.is_none() && task["lastInstanceId"] == instance)
        .then(|| task["resumeCursors"][instance].as_str())
        .flatten()
        .map(PathBuf::from)
        .filter(|session| session.parent() == Some(session_dir.as_path()) && session.is_file());
    let preamble = match resume {
        Some(_) => None,
        None => {
            let cursors = task["resumeCursors"].as_object().filter(|_| !moved);
            let had = cursors.is_some_and(|cursors| cursors.contains_key(instance));
            let same = match task.get("lastInstanceId") {
                Some(last) => last == instance,
                None => cursors.is_some_and(|cursors| cursors.len() == 1),
            };
            let name = bot["name"].as_str().unwrap_or_default();
            let why = if rewound {
                history::Why::Rewound
            } else if summary.is_some() {
                history::Why::Folded
            } else {
                history::Why::NoSession { had, same }
            };
            history::preamble(messages, leaf, (name, &person), why)?
        }
    };
    let folder = data.join("workspaces").join(id);
    let mut system = prompt::persona(bot);
    system.push_str(&prompt::soul(bot["soul"].as_str().unwrap_or_default()));
    let about = config["profile"]["aboutMe"].as_str().unwrap_or_default();
    system.push_str(&prompt::about_the_user(about));
    system.push_str(prompt::WHO_IS_SPEAKING);
    system.push_str(&prompt::tools_off(&bot["toolsOff"]));
    system.push_str(prompt::JUST_DO_IT);
    system.push_str(&prompt::keeping_memory(&folder));
    system.push_str(prompt::REPLY_HABITS);
    let section = bot["section"].as_str().unwrap_or_default();
    system.push_str(&team::told(data, section));
    system.push_str(&prompt::locations(
        &cwd,
        &folder,
        &data.join("task-workspaces").join(id),
        bot["cwd"].as_str(),
    ));
    let now = sessions::local_time(sessions::now());
    system.push_str(&prompt::notes(&folder, &now.date)?);
    system.push_str(&prompt::thread_notes(&folder, thread, &now.date)?);
    let library = config["features"]["skillsLibrary"] == true;
    let started = messages.first().and_then(|first| first["at"].as_f64());
    system.push_str(&skills::index(data, bot, library, started));
    system.push_str(skill_tools::RULES);
    let agent_dir = engine::agent_dir(data, instance, &environment)?;
    let set = |name: &str| {
        let set = environment.iter().find(|(known, _)| known == name);
        let set = set.map(|(_, value)| PathBuf::from(value));
        set.or_else(|| std::env::var_os(name).map(PathBuf::from))
    };
    let home = set("HOME");
    let own = home.as_ref().map(|home| home.join(".pi/agent"));
    let agent = agent_dir
        .clone()
        .or_else(|| set("PI_CODING_AGENT_DIR"))
        .or(own);
    let kept_off = crate::skills_page::pi_arguments(data, id, agent.as_deref(), home.as_deref());
    limits.args.extend(kept_off);
    Ok(Plan {
        instance: instance.to_owned(),
        clock: prompt::clock(&now, sessions::time_zone().as_deref()),
        preamble,
        moved,
        person,
        library,
        summary,
        rewound,
        held: Held::read(data)?,
        launch: Launch {
            cli: entry["config"]["cli"].as_str().unwrap_or("pi").to_owned(),
            agent_dir,
            environment,
            session_dir,
            resume,
            provider: provider.to_owned(),
            model: model.to_owned(),
            thinking: text("effort").map(thinking).transpose()?,
            system,
            extension: extension.to_owned(),
            limits,
            own_folder: cwd == workspace,
            cwd,
            agents: (0, String::new()),
            browser: false,
            servers: Map::new(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(config: &Value) -> PathBuf {
        let data = std::env::temp_dir().join(format!("omb-gate-{}", engine::uuid()));
        engine::private_dir(&data).unwrap();
        std::fs::write(data.join("config.json"), config.to_string()).unwrap();
        data
    }

    fn config() -> Value {
        json!({ "instances": { "pi": { "driver": "piAgent", "environment": { "PI_CODING_AGENT_DIR": "/nowhere" } } } })
    }

    fn bot() -> Value {
        json!({ "id": "b", "name": "B", "modelSelection": { "instanceId": "pi", "model": "a/m" }, "tasks": [{ "threadId": "t" }] })
    }

    fn said(spoken: bool) -> Vec<Value> {
        let line =
            json!({ "id": "a", "role": "user", "kind": "text", "text": "hi", "relayed": true });
        spoken.then_some(line).into_iter().collect()
    }

    fn refusal(config: &Value, bot: &Value, spoken: bool) -> Option<String> {
        let data = folder(config);
        let refused = plan(
            &data,
            Some(Path::new(file!())),
            bot,
            "t",
            &said(spoken),
            Some("a"),
        )
        .err();
        std::fs::remove_dir_all(data).unwrap();
        refused
    }

    #[test]
    fn a_server_that_boxes_its_bots_on_the_node_side_stops_the_turn() {
        for (name, value) in [
            ("OMB_BOT_BOX", "1"),
            ("OMB_SERVER_IMAGE", "1"),
            ("OMB_IMAGE", "server"),
            ("OMB_CLOUD_ROLE", "home"),
            ("OMB_CLOUD_ROLE", "team"),
        ] {
            assert!(
                sandboxed(|asked| (asked == name).then(|| value.into())),
                "{name}"
            );
        }
        assert!(!sandboxed(|_| None));
    }

    #[test]
    fn a_plain_pi_bot_runs() {
        assert_eq!(refusal(&config(), &bot(), false), None);
        assert_eq!(refusal(&json!({}), &bot(), false), None);
    }

    #[test]
    fn a_limit_this_server_does_not_apply_stops_the_turn() {
        for (member, value) in [
            ("guardrails", json!([])),
            ("approvalGrant", json!({})),
            ("approvalMode", json!("ask")),
            ("autoApprove", json!(true)),
            ("cwd", json!("not/whole")),
        ] {
            let mut limited = bot();
            limited[member] = value;
            assert!(refusal(&config(), &limited, false).is_some(), "{member}");
        }
        let mut limited = bot();
        limited["tasks"][0]["approvalMode"] = json!("ask");
        assert!(refusal(&config(), &limited, false).is_some());
        for member in ["budgets", "everyBotRules", "safetyFloor", "somethingNew"] {
            let mut limited = config();
            limited[member] = json!({});
            assert!(refusal(&limited, &bot(), false).is_some(), "{member}");
        }
        let mut limited = config();
        limited["instances"]["pi"]["config"] = json!({ "fullAuto": true });
        assert!(refusal(&limited, &bot(), false).is_some());
        assert!(refusal(&config(), &bot(), true).is_some());
    }

    #[test]
    fn the_approval_level_is_read_as_the_node_server_reads_it() {
        for (bot, task, full) in [
            (json!({}), json!({}), true),
            (
                json!({ "approvalMode": "ask" }),
                json!({ "approvalMode": "full" }),
                true,
            ),
            (json!({ "approvalMode": "ask" }), json!({}), false),
            (
                json!({ "approvalMode": "ask" }),
                json!({ "autoApprove": false }),
                true,
            ),
            (json!({ "autoApprove": true }), json!({}), false),
            (
                json!({ "autoApprove": true }),
                json!({ "autoApprove": false }),
                true,
            ),
            (json!({}), json!({ "autoApprove": true }), false),
            (
                json!({ "approvalMode": "full" }),
                json!({ "autoApprove": true }),
                false,
            ),
            (json!({ "approvalMode": "later" }), json!({}), false),
        ] {
            assert_eq!(full_access(&bot, &task), full, "{bot} {task}");
        }
    }

    #[test]
    fn what_a_turn_never_uses_does_not_stop_it() {
        let mut settings = config();
        for member in UNUSED_CONFIG.iter().chain([&XAI]) {
            settings[*member] = json!({});
        }
        let mut used = bot();
        used["computer"] = json!("browser");
        used["tasks"][0]["archivedAt"] = json!(1);
        used["modelSelection"]["effort"] = json!("high");
        assert_eq!(refusal(&settings, &used, false), None);
        let mut elsewhere = bot();
        elsewhere["computer"] = json!("box");
        assert!(refusal(&config(), &elsewhere, false).is_some());
        for member in ["quiet", "somethingNew"] {
            let mut stopped = bot();
            stopped["tasks"][0][member] = json!(true);
            assert!(refusal(&config(), &stopped, false).is_some(), "{member}");
        }
    }

    #[test]
    fn a_turn_runs_where_the_node_server_would_run_it() {
        let root = std::env::temp_dir().join(format!("omb-cwd-{}", engine::uuid()));
        let (project, other, private) =
            (root.join("project"), root.join("other"), root.join("own"));
        for dir in [&project, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let at = |cwd: &Path| json!({ "cwd": cwd });
        let gone = root.join("gone");
        for (bot, task, run) in [
            (json!({}), json!({}), Some((&private, false))),
            (at(&project), json!({}), Some((&project, false))),
            (at(&project), at(&private), Some((&project, true))),
            (at(&project), at(&gone), Some((&project, true))),
            (at(&project), at(&other), Some((&other, false))),
            (json!({}), at(&other), Some((&other, false))),
            (json!({}), at(&gone), Some((&gone, false))),
            (at(&gone), json!({}), Some((&gone, false))),
            (json!({}), json!({ "cwd": null }), None),
        ] {
            let got = folder_of(&bot, &task, &private).ok();
            assert_eq!(
                got,
                run.map(|(cwd, moved)| (cwd.clone(), moved)),
                "{bot} {task}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_holding_secrets_runs_no_turn() {
        for name in HELD {
            let data = folder(&config());
            std::fs::write(data.join(name), "x").unwrap();
            let extension = Some(Path::new(file!()));
            assert!(
                plan(&data, extension, &bot(), "t", &[], None).is_err(),
                "{name}"
            );
            std::fs::remove_dir_all(data).unwrap();
        }
    }
}
