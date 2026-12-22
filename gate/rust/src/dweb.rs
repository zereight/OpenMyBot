use std::io::{self, BufRead, Read};
use std::process::exit;
use std::sync::{Arc, LazyLock};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::http::Client;
use crate::json::{is_js_space, parse, stringify};
use crate::phone::{js_string, ok, rpc_error};
use crate::remote::Address;

type Json = Map<String, Value>;

const DEFAULT_URL: &str = "http://127.0.0.1:49737";
const MAX_ANSWER_BYTES: u64 = 20 * 1024 * 1024;
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
const RUN_WITHIN: Duration = Duration::from_secs(300);

pub static TOOLS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("dweb_tools.json")).expect("the tool list is JSON")
});

struct Daemon {
    base: String,
    display: String,
    client: Client,
}

fn text(value: Option<&Value>, otherwise: &str) -> String {
    match value {
        None | Some(Value::Null) => otherwise.to_owned(),
        value => js_string(value),
    }
}

impl Daemon {
    fn new(url: Option<String>) -> Self {
        let base = url
            .unwrap_or_else(|| DEFAULT_URL.into())
            .trim_end_matches('/')
            .to_owned();
        let display = Address::parse(&base).map_or("(invalid DWEB_URL)".into(), |address| {
            address.href().trim_end_matches('/').to_owned()
        });
        Daemon {
            base,
            display,
            client: Client::new(None, None),
        }
    }

    fn api(&self, path: &str, body: Option<&str>, within: Duration) -> Result<Json, String> {
        let target = Address::parse(&format!("{}{path}", self.base)).ok_or("Invalid URL")?;
        let headers = [("content-type".to_owned(), b"application/json".to_vec())];
        let verb = if body.is_some() { "POST" } else { "GET" };
        let answer = self
            .client
            .send(verb, &target, &headers, body, Some(within))
            .map_err(|_| "fetch failed")?;
        let (status, answered) = (answer.status, answer.ok());
        let mut read = Vec::new();
        let _ = answer.body.take(MAX_ANSWER_BYTES).read_to_end(&mut read);
        let said = match serde_json::from_slice(&read) {
            Ok(Value::Object(said)) => said,
            _ => Json::new(),
        };
        if !answered {
            return Err(text(said.get("error"), &format!("HTTP {status}")));
        }
        Ok(said)
    }

    fn call_tool(&self, name: &str, args: &Json) -> Result<(String, bool), String> {
        let listed = |title: &str, answer: &Json, fields: &[&str]| {
            let lines: Vec<String> = fields
                .iter()
                .map(|field| format!("{field}: {}", text(answer.get(*field), "unknown")))
                .collect();
            (format!("{title}:\n{}", lines.join("\n")), false)
        };
        match name {
            "dweb_status" => Ok(listed(
                "dweb status",
                &self.api("/ping", None, ANSWER_WITHIN)?,
                &[
                    "status", "server", "id", "hostname", "platform", "version", "uptime", "peers",
                    "services",
                ],
            )),
            "dweb_repo_status" => Ok(listed(
                "dweb repo status",
                &self.api("/api/repo/status", None, ANSWER_WITHIN)?,
                &["repo", "branch", "commit", "files", "path"],
            )),
            "dweb_opencode_models" => {
                let answer = self.api("/api/opencode/models", None, ANSWER_WITHIN)?;
                let models = answer.get("models").and_then(Value::as_array);
                let Some(models) = models.filter(|models| !models.is_empty()) else {
                    return Ok((
                        "No models available on dweb's opencode integration.".into(),
                        false,
                    ));
                };
                let lines: Vec<String> = models
                    .iter()
                    .map(|model| match model.as_object() {
                        Some(named) if named.contains_key("id") => {
                            format!("- {}", js_string(named.get("id")))
                        }
                        _ => format!("- {}", js_string(Some(model))),
                    })
                    .collect();
                Ok((
                    format!(
                        "Models available on dweb's opencode integration:\n{}",
                        lines.join("\n")
                    ),
                    false,
                ))
            }
            "dweb_opencode_run" => {
                let command = args
                    .get("command")
                    .and_then(Value::as_str)
                    .map(|command| command.trim_matches(is_js_space));
                let Some(command) = command.filter(|command| !command.is_empty()) else {
                    return Ok(("dweb_opencode_run needs a string command.".into(), true));
                };
                let model = match args.get("model") {
                    None => None,
                    Some(Value::String(model)) => {
                        Some(model.trim_matches(is_js_space)).filter(|model| !model.is_empty())
                    }
                    Some(_) => {
                        return Ok(("dweb_opencode_run model must be a string.".into(), true));
                    }
                };
                let mut asked = json!({ "command": command });
                if let Some(model) = model {
                    asked["model"] = json!(model);
                }
                let answer = self.api("/api/opencode/run", Some(&stringify(&asked)), RUN_WITHIN)?;
                if answer.get("status").and_then(Value::as_str) == Some("error") {
                    let why = match answer.get("error") {
                        None | Some(Value::Null) => {
                            text(answer.get("output"), "opencode run failed")
                        }
                        error => js_string(error),
                    };
                    return Ok((
                        format!("dweb request failed at {}: {why}", self.display),
                        true,
                    ));
                }
                Ok((text(answer.get("output"), "(no output)"), false))
            }
            _ => Ok((format!("Unknown tool: {name}"), true)),
        }
    }
}

fn handle(message: Json, daemon: &Arc<Daemon>) {
    let id = message.get("id").cloned();
    let Some(method) = message
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
    else {
        return;
    };
    let empty = Json::new();
    let params = message
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    match method {
        "initialize" => ok(
            id.as_ref(),
            json!({
                "protocolVersion": match params.get("protocolVersion") {
                    None | Some(Value::Null) => json!("2024-11-05"),
                    Some(version) => version.clone(),
                },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "dweb-proxy", "version": "0.1.0" },
            }),
        ),
        "notifications/initialized" | "notifications/cancelled" => {}
        "ping" => ok(id.as_ref(), json!({})),
        "tools/list" => ok(id.as_ref(), json!({ "tools": *TOOLS })),
        "tools/call" => {
            let name = js_string(params.get("name"));
            let known = TOOLS
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name));
            if !known {
                return rpc_error(id.as_ref(), -32602, format!("Unknown tool: {name}"));
            }
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let daemon = Arc::clone(daemon);
            thread::spawn(move || {
                let (said, is_error) = daemon.call_tool(&name, &args).unwrap_or_else(|why| {
                    (
                        format!("dweb request failed at {}: {why}", daemon.display),
                        true,
                    )
                });
                ok(
                    id.as_ref(),
                    json!({ "content": [{ "type": "text", "text": said }], "isError": is_error }),
                );
            });
        }
        _ if id.is_some() => rpc_error(id.as_ref(), -32601, format!("Method not found: {method}")),
        _ => {}
    }
}

/// dweb's HTTP API (the local OpenMaus network daemon at DWEB_URL) as MCP tools on stdio.
pub fn run() -> ! {
    let daemon = Arc::new(Daemon::new(std::env::var("DWEB_URL").ok()));
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    while input
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let framed = String::from_utf8_lossy(&line);
        if let Some(Value::Object(message)) = parse(framed.trim_matches(is_js_space)) {
            handle(message, &daemon);
        }
        line.clear();
    }
    exit(0)
}
