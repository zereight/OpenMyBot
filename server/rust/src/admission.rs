//! Which turns this server may run. Security: it knows none of the limits a person can put on a bot, so it runs only
//! a bot and a folder that name nothing but what is listed here. Anything else is refused before anything is stored.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::engine::{self, Launch};
use crate::held::Held;
use crate::{limits, prompt, sessions, stored};

const CONFIG: [&str; 3] = ["instances", "language", "profile"];
const INSTANCE: [&str; 4] = ["driver", "displayName", "config", "environment"];
const INSTANCE_CONFIG: [&str; 2] = ["cli", "fullAuto"];
const BOT: [&str; 29] = [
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
];
const THREAD: [&str; 18] = [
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
];

pub struct Plan {
    pub instance: String,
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

fn json(data: &Path, name: &str) -> Result<Value, String> {
    let text = stored::read(data, name).map_err(|error| format!("{name}: {error}"))?;
    let text = text.ok_or_else(|| format!("{name} is missing"))?;
    serde_json::from_str(&text).map_err(|error| format!("{name}: {error}"))
}

fn full(value: &Value, what: &str) -> Result<(), String> {
    match value.get("approvalMode") {
        Some(mode) if mode != "full" => {
            Err(format!("{what} asks before acting, which is not ported"))
        }
        _ => Ok(()),
    }
}

/// What the Node server masks by value, which this server cannot open.
const HELD: [&str; 3] = [
    "member-secrets.json.enc",
    "email.json.enc",
    "boat-sign-in.json",
];

/// `bot` as bots.json has it; `spoken` whether someone already wrote in the conversation.
pub fn plan(
    data: &Path,
    extension: Option<&Path>,
    bot: &Value,
    thread: &str,
    spoken: bool,
) -> Result<Plan, String> {
    only(bot, &BOT, "the bot")?;
    let id = bot["id"].as_str().ok_or("the bot has no id")?;
    let task = bot["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == thread))
        .ok_or("no such task")?;
    only(task, &THREAD, "the conversation")?;
    full(bot, "the bot")?;
    full(task, "the conversation")?;
    if bot.get("approvalMode").is_none() && bot["autoApprove"] == true {
        return Err("the bot's approval mode is not ported".into());
    }

    let selection = task.get("modelSelection").unwrap_or(&bot["modelSelection"]);
    let selection = only(selection, &["instanceId", "model"], "the model choice")?;
    let text = |name: &str| selection.get(name).and_then(Value::as_str);
    let instance = text("instanceId").ok_or("the bot has no engine")?;
    let (provider, model) = text("model")
        .and_then(|model| model.split_once('/'))
        .ok_or("the bot's model names no provider")?;

    let config = json(data, "config.json")?;
    only(&config, &CONFIG, "config.json")?;
    if let Some(held) = HELD.iter().find(|name| data.join(name).exists()) {
        return Err(format!(
            "{held} holds secrets to keep out of conversations, and omb-server cannot read it yet"
        ));
    }
    if std::env::var_os("OMB_BOAT_SIGN_IN").is_some() {
        return Err("a Boat sign-in is held, which omb-server does not mask yet".into());
    }
    let entry = &config["instances"][instance];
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
    let switches = data.join("skill-state").join(id);
    if ["native-skills.json", "imported-skills-removed.json"]
        .iter()
        .any(|name| switches.join(name).exists())
    {
        return Err("the bot has skills switched off, which omb-server does not apply yet".into());
    }
    let limits = limits::of(data, bot)?;
    let workspace = data.join("task-workspaces").join(id).join(thread);
    if task
        .get("cwd")
        .is_some_and(|cwd| cwd.as_str().map(Path::new) != Some(workspace.as_path()))
    {
        return Err("the conversation works in a folder of its own, which is not ported".into());
    }
    let session_dir = engine::session_dir(data, instance, id, thread);
    let resume = (task["lastInstanceId"] == instance)
        .then(|| task["resumeCursors"][instance].as_str())
        .flatten()
        .map(PathBuf::from)
        .filter(|session| session.parent() == Some(session_dir.as_path()) && session.is_file());
    if spoken && resume.is_none() {
        return Err(
            "pi has no session to go on from, and rebuilding one from the history is not ported"
                .into(),
        );
    }
    let folder = data.join("workspaces").join(id);
    if folder
        .join("memory/threads")
        .join(format!("{thread}.md"))
        .exists()
    {
        return Err(
            "this conversation has notes of its own, which omb-server does not read".into(),
        );
    }
    let mut system = prompt::persona(bot);
    system.push_str(&prompt::soul(bot["soul"].as_str().unwrap_or_default()));
    let about = config["profile"]["aboutMe"].as_str().unwrap_or_default();
    system.push_str(&prompt::about_the_user(about));
    system.push_str(&prompt::tools_off(&bot["toolsOff"]));
    system.push_str(&prompt::notes(&folder, &sessions::today())?);
    Ok(Plan {
        instance: instance.to_owned(),
        held: Held::read(data)?,
        launch: Launch {
            cli: entry["config"]["cli"].as_str().unwrap_or("pi").to_owned(),
            agent_dir: engine::agent_dir(data, instance, &environment)?,
            environment,
            session_dir,
            resume,
            provider: provider.to_owned(),
            model: model.to_owned(),
            system,
            extension: extension.to_owned(),
            limits,
            cwd: workspace,
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

    fn refusal(config: &Value, bot: &Value, spoken: bool) -> Option<String> {
        let data = folder(config);
        let refused = plan(&data, Some(Path::new(file!())), bot, "t", spoken).err();
        std::fs::remove_dir_all(data).unwrap();
        refused
    }

    #[test]
    fn a_plain_pi_bot_runs() {
        assert_eq!(refusal(&config(), &bot(), false), None);
    }

    #[test]
    fn a_limit_this_server_does_not_apply_stops_the_turn() {
        for (member, value) in [
            ("guardrails", json!([])),
            ("approvalGrant", json!({})),
            ("approvalMode", json!("ask")),
            ("autoApprove", json!(true)),
            ("cwd", json!("/")),
        ] {
            let mut limited = bot();
            limited[member] = value;
            assert!(refusal(&config(), &limited, false).is_some(), "{member}");
        }
        let mut limited = bot();
        limited["tasks"][0]["approvalMode"] = json!("ask");
        assert!(refusal(&config(), &limited, false).is_some());
        for member in ["budgets", "mcpServers", "box"] {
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
    fn a_folder_holding_secrets_runs_no_turn() {
        for name in HELD {
            let data = folder(&config());
            std::fs::write(data.join(name), "x").unwrap();
            let extension = Some(Path::new(file!()));
            assert!(
                plan(&data, extension, &bot(), "t", false).is_err(),
                "{name}"
            );
            std::fs::remove_dir_all(data).unwrap();
        }
    }
}
