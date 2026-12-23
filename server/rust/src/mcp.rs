//! The MCP servers the owner added, given to Pi for each turn (server/drivers/pi-mcp-servers.ts and
//! server/mcp-gate-config.ts) and listed in the settings (server/mcp-registry.ts, server/routes/mcp-servers.ts).
//! Security: what a server is reached with never leaves this file but in the private file Pi reads; the settings are told
//! the names of its keys alone. The tools a bot may use and its guardrails are held by the extension Pi loads.

use std::path::Path;

use hyper::StatusCode;
use omb_gate::remote::remote_spec;
use serde_json::{Map, Value, json};

use crate::pi_app;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::settings;

const RESERVED: [&str; 12] = [
    "ogb",
    "computer",
    "agents",
    "composio",
    "data",
    "browser",
    "email",
    "device",
    "phone",
    "dweb",
    "openmausbot_connectors",
    "openmausbot_phone",
];
const BUDGET: u64 = 8_000;

pub enum Edit {
    Change(String),
    Remove(String),
}

fn is_name(name: &str) -> bool {
    let kept = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
    name.len() <= 32
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name.bytes().all(kept)
        && !RESERVED.contains(&name)
}

/// The texts of a member that is an object of texts, or `None` when it is something else.
fn texts(server: &Value, member: &str) -> Option<Vec<(String, String)>> {
    match &server[member] {
        Value::Null => Some(Vec::new()),
        Value::Object(texts) => texts
            .iter()
            .map(|(name, text)| Some((name.clone(), text.as_str()?.to_owned())))
            .collect(),
        _ => None,
    }
}

enum How {
    Url {
        kind: &'static str,
        url: String,
        headers: Vec<(String, String)>,
    },
    Program {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
}

/// How a saved server is reached; `None` for an entry the Node server would not read either.
fn how(server: &Value) -> Option<How> {
    if server.get("url").is_some() {
        let kind = match server.get("type").map(|kind| kind.as_str()) {
            None | Some(Some("http")) => "http",
            Some(Some("sse")) => "sse",
            _ => return None,
        };
        let url = server["url"].as_str()?.trim().to_owned();
        let headers = texts(server, "headers")?;
        let headers = headers.into_iter();
        let headers: Vec<_> = headers
            .map(|(name, value)| (name, value.trim().to_owned()))
            .collect();
        let kept: Map<String, Value> = headers
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().into()))
            .collect();
        remote_spec(&json!({ "type": kind, "url": url, "headers": kept }))?;
        return Some(How::Url { kind, url, headers });
    }
    let command = server["command"].as_str()?.trim().to_owned();
    let args = match &server["args"] {
        Value::Null => Vec::new(),
        Value::Array(args) => {
            let args = args.iter().map(|arg| arg.as_str().map(str::to_owned));
            args.collect::<Option<_>>()?
        }
        _ => return None,
    };
    let env = texts(server, "env")?;
    let ours = |name: &str, value: &str| match name {
        "ELECTRON_RUN_AS_NODE" => value != "1",
        name => name.starts_with("OMB_") || name.starts_with("OGB_"),
    };
    let taken = env.iter().any(|(name, value)| ours(name, value));
    (!command.is_empty() && !taken).then_some(How::Program { command, args, env })
}

/// Why no bot here gets the server though it is on.
fn left_out(server: &Value, how: &How) -> Option<&'static str> {
    let secrets = match how {
        How::Url { headers, .. } => headers,
        How::Program { env, .. } => env,
    };
    if !server["runsOn"].is_null() {
        Some("it runs on another computer")
    } else if !server["oauth"].is_null() {
        Some("it needs a sign-in, which is not ported to omb-server")
    } else if secrets.iter().any(|(_, value)| value.contains("vault:")) {
        Some("its key is in the Vault, which is not ported to omb-server for servers")
    } else {
        None
    }
}

fn saved(config: &Value) -> impl Iterator<Item = (&String, &Value, How)> {
    let servers = config["mcpServers"].as_object().into_iter().flatten();
    servers
        .filter_map(|(name, server)| Some((name, server, how(server).filter(|_| is_name(name))?)))
}

/// The servers the bot's turn starts, as Pi's extension reads them. Each goes through the gate, which speaks to a URL
/// for Pi and keeps a large answer out of the conversation.
pub fn given(config: &Value, bot: &Value, gate: &Path, results: &Path) -> Map<String, Value> {
    let mut given = Map::new();
    for (name, server, how) in saved(config) {
        let chosen = bot["mcpServers"].as_array();
        let chosen = chosen.is_none_or(|chosen| chosen.iter().any(|one| *one == **name));
        let owner = &server["bot"];
        if server["enabled"] == false || !chosen || !(owner.is_null() || *owner == bot["id"]) {
            continue;
        }
        if let Some(why) = left_out(server, &how) {
            eprintln!("omb-server: bots go without the MCP server {name}: {why}");
            continue;
        }
        let limit = server["resultBudget"].as_u64();
        let (upstream, budget, by_url) = match how {
            How::Url { kind, url, headers } => {
                let headers: Map<String, Value> = headers
                    .into_iter()
                    .map(|(name, value)| (name, value.into()))
                    .collect();
                let remote = json!({ "type": kind, "url": url, "headers": headers });
                (json!({ "remote": remote }), limit.unwrap_or(0), true)
            }
            How::Program { command, args, env } => {
                let env: Map<String, Value> = env
                    .into_iter()
                    .map(|(name, value)| (name, value.into()))
                    .collect();
                let program = json!({ "command": command, "args": args, "env": env });
                (program, limit.unwrap_or(BUDGET), false)
            }
        };
        let mut env = json!({
            "OMB_GATE_NAME": name, "OMB_GATE_UPSTREAM": upstream.to_string(),
            "OMB_GATE_BUDGET": budget.to_string(), "OMB_GATE_SPILL_DIR": results.to_string_lossy(),
        });
        if !bot["toolScope"].is_null() {
            env["OMB_GATE_TOOL_SCOPE"] = bot["toolScope"].to_string().into();
        }
        let mut mount = json!({ "command": gate, "args": [], "scope": "custom" });
        if by_url {
            env["OMB_GATE_SEARCH"] = "auto".into();
            mount["directory"] = true.into();
        }
        mount["env"] = env;
        given.insert(name.clone(), mount);
    }
    given
}

fn listing(config: &Value) -> Value {
    let servers = saved(config).map(|(name, server, how)| {
        let names = |secrets: Vec<(String, String)>| {
            let mut names: Vec<String> = secrets.into_iter().map(|(name, _)| name).collect();
            names.sort();
            names
        };
        let mut shown = match how {
            How::Url { kind, url, headers } => {
                json!({ "name": name, "type": kind, "url": url, "headerKeys": names(headers) })
            }
            How::Program { command, args, env } => {
                json!({ "name": name, "command": command, "args": args, "envKeys": names(env) })
            }
        };
        shown["enabled"] = (server["enabled"] != false).into();
        shown["apps"] = (server["apps"] != false).into();
        shown["scope"] = "team".into();
        for member in ["resultBudget", "runsOn", "bot"] {
            if !server[member].is_null() {
                shown[member] = server[member].clone();
            }
        }
        let client = &server["oauth"];
        if client.is_object() {
            let scopes = client["scopes"].as_array().cloned().unwrap_or_default();
            let secret = client["clientSecret"].is_string();
            let mut told = json!({ "scopes": scopes, "clientSecretConfigured": secret });
            for member in ["clientId", "redirectUri"] {
                if client[member].is_string() {
                    told[member] = client[member].clone();
                }
            }
            shown["oauth"] = told;
        }
        shown
    });
    json!({ "servers": servers.collect::<Vec<_>>() })
}

impl Server {
    pub(crate) fn mcp_servers(&self) -> Result<Reply, Refused> {
        let failed = |why| Refused::Asked(StatusCode::INTERNAL_SERVER_ERROR, why);
        let config = pi_app::config_file(&self.data).map_err(failed)?;
        Ok(reply::json(StatusCode::OK, &listing(&config)))
    }

    /// Switches a server on or off, or whether its apps show in the chat, or takes it out.
    pub(crate) fn edit_mcp(&self, edit: &Edit, body: &Value) -> Result<Reply, Refused> {
        let wrong = |why: &str| Refused::Asked(StatusCode::BAD_REQUEST, why.into());
        let (Edit::Change(name) | Edit::Remove(name)) = edit;
        let change = match edit {
            Edit::Remove(_) => None,
            Edit::Change(_) => {
                let asked = body.as_object().filter(|asked| asked.len() == 1);
                let asked = asked.and_then(|asked| asked.iter().next());
                match asked {
                    Some((member, Value::Bool(on))) if ["enabled", "apps"].contains(&&**member) => {
                        Some((member.clone(), *on))
                    }
                    _ => {
                        return Err(wrong(
                            "Only an enabled or apps boolean can be changed here.",
                        ));
                    }
                }
            }
        };
        let gone = format!(
            "MCP server \"{name}\" not found. It may have been removed: check Apps → MCP servers."
        );
        let mut found = false;
        let config = settings::change(&self.data, |config| {
            let servers = config.get_mut("mcpServers").and_then(Value::as_object_mut);
            let Some(servers) = servers.filter(|servers| servers.contains_key(name)) else {
                return false;
            };
            found = true;
            match &change {
                None => drop(servers.shift_remove(name)),
                Some((member, true)) if member == "apps" => {
                    let server = servers[name].as_object_mut();
                    server.map(|server| server.shift_remove("apps"));
                }
                Some((member, on)) => servers[name][member] = (*on).into(),
            }
            true
        });
        let config = config.map_err(|(status, why)| Refused::Asked(status, why))?;
        if !found {
            return Err(missing(&gone));
        }
        self.events.tell(&json!({ "kind": "mcp.changed" }));
        Ok(reply::json(StatusCode::OK, &listing(&config)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Value {
        json!({ "mcpServers": {
            "notes": { "command": "notes-mcp", "args": ["-x"], "env": { "KEY": "k-secret" } },
            "web": { "type": "http", "url": "http://127.0.0.1:1/mcp", "headers": { "Authorization": "h-secret" } },
            "off": { "command": "x", "enabled": false },
            "other": { "command": "x", "bot": "c" },
            "vaulted": { "command": "x", "env": { "K": "vault:abc" } },
            "signed": { "url": "https://a.test/mcp", "oauth": { "clientId": "i", "clientSecret": "o-secret" } },
            "far": { "command": "x", "runsOn": { "environmentId": "e", "label": "L" } },
            "agents": { "command": "x" },
            "steals": { "command": "x", "env": { "OMB_GATE_NAME": "agents" } },
        } })
    }

    #[test]
    fn a_bot_gets_only_the_servers_that_are_on_and_its_own() {
        let names = |bot: Value| {
            let given = given(&config(), &bot, Path::new("/gate"), Path::new("/r"));
            given.keys().cloned().collect::<Vec<_>>()
        };
        assert_eq!(names(json!({ "id": "b" })), ["notes", "web"]);
        assert_eq!(names(json!({ "id": "c" })), ["notes", "web", "other"]);
        assert_eq!(names(json!({ "id": "b", "mcpServers": ["web"] })), ["web"]);
        assert!(names(json!({ "id": "b", "mcpServers": [] })).is_empty());
    }

    #[test]
    fn the_settings_are_told_no_secret() {
        let told = listing(&config());
        assert!(!told.to_string().contains("secret\""), "{told}");
        assert_eq!(told["servers"][0]["envKeys"], json!(["KEY"]));
        assert_eq!(told["servers"][1]["headerKeys"], json!(["Authorization"]));
    }

    #[test]
    fn a_tool_selection_reaches_the_gate() {
        let scope = json!({ "deny": ["mcp:web:*"] });
        let bot = json!({ "id": "b", "toolScope": scope });
        let given = given(&config(), &bot, Path::new("/gate"), Path::new("/r"));
        assert_eq!(
            given["web"]["env"]["OMB_GATE_TOOL_SCOPE"],
            scope.to_string()
        );
    }
}
