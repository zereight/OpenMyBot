//! The app's own tools for a bot, as the MCP server "agents" Pi starts for each turn (server/drivers/agents-mcp.ts and
//! server/drivers/agents-proxy.ts). `omb-server agents` speaks the protocol and passes each call to the server that
//! runs the turn. Security: the turn is told by a secret made for it alone, so a call acts as that bot in that
//! conversation, and the secret means nothing once the turn is over.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::browser;
use crate::missed_rules;
use crate::routes::Server;
use crate::routines::text;

pub const PORT: &str = "OMB_AGENTS_PORT";
pub const TOKEN: &str = "OMB_AGENTS_TOKEN";
pub const HEADER: &str = "x-omb-turn";
pub const PATH: &str = "/api/internal/tool";
/// Names, descriptions and shapes as the Node server lists them, written by server/agents-vectors.test.ts.
const TOOLS: &str = include_str!("agents.json");

/// Asks a program of this app on this computer.
pub fn ask(
    port: u16,
    path: &str,
    (header, secret): (&str, &str),
    call: &Value,
) -> Result<Value, String> {
    let gone = |error: std::io::Error| format!("OpenMyBot did not answer: {error}");
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(gone)?;
    let body = call.to_string();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\n{header}: {secret}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(gone)?;
    let mut answer = String::new();
    BufReader::new(stream)
        .read_to_string(&mut answer)
        .map_err(gone)?;
    let (head, body) = answer
        .split_once("\r\n\r\n")
        .ok_or("OpenMyBot's answer was cut short")?;
    let read: Value =
        serde_json::from_str(body).map_err(|_| "OpenMyBot's answer could not be read")?;
    match head.split(' ').nth(1) {
        Some("200") => Ok(read),
        _ => Err(text(&read, "error").to_owned()),
    }
}

/// Which of a turn's MCP servers this program is.
#[derive(Clone, Copy)]
pub enum Tools {
    App,
    Browser,
}

impl Tools {
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "agents" => Some(Self::App),
            "browser" => Some(Self::Browser),
            _ => None,
        }
    }

    fn list(self) -> Value {
        match self {
            Self::App => serde_json::from_str(TOOLS).expect("the list is part of this program"),
            Self::Browser => browser::TOLD["tools"].clone(),
        }
    }

    fn call(self, port: u16, token: &str, call: &Value) -> Value {
        let path = match self {
            Self::App => PATH,
            Self::Browser => browser::PATH,
        };
        let failed = |why| json!({ "content": [{ "type": "text", "text": why }], "isError": true });
        match (self, ask(port, path, (HEADER, token), call)) {
            (_, Err(why)) => failed(why),
            (Self::App, Ok(answer)) => json!({
                "content": [{ "type": "text", "text": text(&answer, "text") }],
                "isError": answer["isError"] == true,
            }),
            (Self::Browser, Ok(result)) => result,
        }
    }
}

/// Serves one Pi process until it closes standard input.
pub fn serve(tools: Tools) -> Result<(), String> {
    let set = |name: &str| std::env::var(name).map_err(|_| format!("{name} is not set"));
    let port = set(PORT)?
        .parse()
        .map_err(|_| format!("{PORT} is not a port"))?;
    let token = set(TOKEN)?;
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        let Ok(asked) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let answer = match text(&asked, "method") {
            "initialize" => json!({ "result": {
                "protocolVersion": asked["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "openmausbot-agents", "version": "0.1.0" },
            } }),
            "ping" => json!({ "result": {} }),
            "tools/list" => {
                json!({ "result": { "tools": tools.list() } })
            }
            "tools/call" => {
                json!({ "result": tools.call(port, &token, &asked["params"]) })
            }
            other => {
                json!({ "error": { "code": -32601, "message": format!("Method not found: {other}") } })
            }
        };
        if asked["id"].is_null() {
            continue;
        }
        let mut answer = answer;
        answer["jsonrpc"] = "2.0".into();
        answer["id"] = asked["id"].clone();
        writeln!(out, "{answer}")
            .and_then(|()| out.flush())
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

impl Server {
    /// One call of a turn's bot. `None` when the secret is no running turn's.
    pub(crate) fn tool(self: &Arc<Self>, token: &str, call: &Value) -> Option<Value> {
        let asker = self.turns.asker(token)?;
        let nothing = json!({});
        let asked = match &call["arguments"] {
            Value::Null => &nothing,
            asked => asked,
        };
        let done = match text(call, "name") {
            "list_bots" => self.list_bots(&asker),
            "coordinate_bots" => self.coordinate(&asker, asked),
            "assignment_status" => self.assignment_status(&asker, asked),
            "handoff" => self.handoff(&asker, asked),
            "attach_file" => self.attach_file(&asker, asked),
            "show_html" => self.show_html(&asker, asked),
            "show_widget" => self.show_widget(&asker, asked),
            "memory_update" => self.memory_update(&asker, asked),
            "memory_log" => self.memory_log(&asker, asked),
            "session_search" => self.session_search(&asker, asked),
            "trigger" => self.trigger(&asker, asked),
            "trigger_info" => self.trigger_info(&asker, asked),
            "delete_trigger" => self.delete_trigger(&asker, asked),
            "skills_list" => self.skills_list(&asker, asked),
            "skill_manage" => self.skill_manage(&asker, asked),
            "wait_until" => self.wait_until(&asker, asked),
            "list_waits" => self.list_waits(&asker),
            "cancel_wait" => self.cancel_wait(&asker, asked),
            "check_back" => self.check_back(&asker, asked),
            other => Err(format!("Unknown tool: {other}")),
        };
        if done.is_ok() {
            let name = text(call, "name");
            if missed_rules::saves(name, asked) {
                self.turns.rule_saved(&asker.thread);
            }
            if matches!(name, "show_widget" | "show_html" | "attach_file") {
                self.turns.mark_delivered(&asker.thread);
            }
            if matches!(name, "wait_until" | "check_back") {
                self.turns.mark_deferred(&asker.thread);
            }
        }
        Some(match done {
            Ok(said) => json!({ "text": said }),
            Err(why) => json!({ "text": why, "isError": true }),
        })
    }
}
