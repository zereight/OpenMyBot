use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::json::{cut_at, stringify, utf16_len};

type Json = Map<String, Value>;

pub const APP_ONLY_REFUSAL: &str = "This tool belongs to an app view.";
pub const APP_REPORT_MAX_BYTES: usize = 900 * 1024;
const APP_REPORT_TIMEOUT: Duration = Duration::from_secs(10);
const APP_EXTENSION_KEY: &str = "io.modelcontextprotocol/ui";
const APP_MIME: &str = "text/html;profile=mcp-app";
const REPORT_PATH: &str = "/api/internal/options-card";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppMount {
    pub server: String,
    pub authority: String,
    pub token: String,
    pub extension: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MountError {
    Invalid,
    Https,
}

fn http_authority(url: &str) -> Result<String, MountError> {
    let (scheme, rest) = url.split_once("://").ok_or(MountError::Invalid)?;
    if scheme.eq_ignore_ascii_case("https") {
        return Err(MountError::Https);
    }
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(MountError::Invalid);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let port = authority.rsplit_once(':').map(|(_, port)| port);
    if authority.is_empty()
        || authority.contains(['@', ' '])
        || authority.starts_with(':')
        || port.is_some_and(|port| {
            !authority.ends_with(']') && port.parse::<u16>().is_err() && !port.is_empty()
        })
    {
        return Err(MountError::Invalid);
    }
    Ok(authority.to_owned())
}

fn is_server_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
        })
}

pub fn parse_app_mount(raw: &str) -> Result<AppMount, MountError> {
    let value: Value = serde_json::from_str(raw).map_err(|_| MountError::Invalid)?;
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let (Some(server), Some(url), Some(token), Some(extension)) = (
        text("server").filter(|server| is_server_name(server)),
        text("harnessUrl"),
        text("token").filter(|token| !token.is_empty()),
        value.get("extension").and_then(Value::as_bool),
    ) else {
        return Err(MountError::Invalid);
    };
    Ok(AppMount {
        server: server.to_owned(),
        authority: http_authority(url)?,
        token: token.to_owned(),
        extension,
    })
}

fn child<'a>(value: &'a Value, key: &str) -> Option<&'a Json> {
    value.get(key)?.as_object()
}

pub fn tool_ui_resource(tool: &Value) -> Option<&str> {
    let meta = child(tool, "_meta")?;
    let uri = match meta
        .get("ui")
        .and_then(Value::as_object)
        .map(|ui| ui.get("resourceUri"))
    {
        Some(Some(Value::String(uri))) => uri.as_str(),
        _ => meta.get("ui/resourceUri")?.as_str()?,
    };
    (uri.starts_with("ui://") && utf16_len(uri) <= 2_048).then_some(uri)
}

/// What a client that shows MCP Apps offers in its handshake.
pub fn ui_extensions() -> Json {
    Json::from_iter([(
        APP_EXTENSION_KEY.to_owned(),
        json!({ "mimeTypes": [APP_MIME] }),
    )])
}

pub fn with_ui_extension(params: Option<&Value>) -> Value {
    let mut base = params
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut capabilities = base
        .get("capabilities")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut extensions = capabilities
        .get("extensions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    extensions.insert(APP_EXTENSION_KEY.into(), json!({ "mimeTypes": [APP_MIME] }));
    capabilities.insert("extensions".into(), Value::Object(extensions));
    base.insert("capabilities".into(), Value::Object(capabilities));
    Value::Object(base)
}

fn text_blocks(content: &[Value]) -> Vec<&Value> {
    content
        .iter()
        .filter(|block| {
            block.is_object()
                && block.get("type").is_some_and(|kind| kind == "text")
                && block.get("text").is_some_and(Value::is_string)
        })
        .collect()
}

pub fn app_report_body(report: &Json, max_bytes: usize) -> Option<String> {
    let body = stringify(report);
    if body.len() <= max_bytes {
        return Some(body);
    }
    let mut result = report
        .get("result")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    result.shift_remove("structuredContent");
    let mut smaller = report.clone();
    smaller.insert("result".into(), Value::Object(result.clone()));
    smaller.insert("oversized".into(), Value::Bool(true));
    let body = stringify(&smaller);
    if body.len() <= max_bytes {
        return Some(body);
    }
    let content = match result.get("content") {
        Some(Value::Array(content)) => content.clone(),
        _ => Vec::new(),
    };
    let texts: Vec<&str> = text_blocks(&content)
        .into_iter()
        .filter_map(|block| block.get("text")?.as_str())
        .collect();
    result.insert(
        "content".into(),
        Value::Array(text_blocks(&content).into_iter().cloned().collect()),
    );
    smaller.insert("result".into(), Value::Object(result.clone()));
    let body = stringify(&smaller);
    if body.len() <= max_bytes {
        return Some(body);
    }
    let over = body.len() - max_bytes;
    let total: usize = texts.iter().map(|text| text.len()).sum();
    if total <= over {
        return None;
    }
    let mut keep = (total - over) as f64 / total as f64;
    while keep > 0.01 {
        let clipped: Vec<Value> = texts
            .iter()
            .map(|text| {
                let units = (utf16_len(text) as f64 * keep).floor() as usize;
                json!({ "type": "text", "text": format!("{}…", cut_at(text, units)) })
            })
            .collect();
        result.insert("content".into(), Value::Array(clipped));
        smaller.insert("result".into(), Value::Object(result.clone()));
        let body = stringify(&smaller);
        if body.len() <= max_bytes {
            return Some(body);
        }
        keep *= 0.8;
    }
    None
}

pub enum Report {
    Send(String),
    TooLarge(String),
}

pub struct AppObserver {
    pub mount: AppMount,
    tools: HashMap<String, Value>,
    info: Option<Json>,
}

impl AppObserver {
    pub fn new(mount: AppMount) -> Self {
        Self {
            mount,
            tools: HashMap::new(),
            info: None,
        }
    }

    pub fn initialized(&mut self, result: Option<&Value>) {
        let Some(info) = result.and_then(|result| child(result, "serverInfo")) else {
            return;
        };
        let kept: Json = ["name", "title", "version"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), json!(cut_at(info.get(key)?.as_str()?, 200)))))
            .collect();
        if !kept.is_empty() {
            self.info = Some(kept);
        }
    }

    pub fn listed(&mut self, tools: &[Value]) {
        for tool in tools {
            if let Some(name) = tool.get("name").and_then(Value::as_str)
                && !name.is_empty()
                && tool.is_object()
            {
                self.tools.insert(name.to_owned(), tool.clone());
            }
        }
    }

    pub fn returned(&self, params: Option<&Value>, result: &Value) -> Option<Report> {
        let params = params?.as_object()?;
        let name = params.get("name")?.as_str()?;
        let result = result.as_object()?;
        let content = result.get("content").filter(|content| content.is_array())?;
        let tool = self.tools.get(name)?;
        tool_ui_resource(tool)?;

        let mut definition = Json::new();
        definition.insert("name".into(), json!(name));
        for key in ["title", "description"] {
            if let Some(text @ Value::String(_)) = tool.get(key) {
                definition.insert(key.into(), text.clone());
            }
        }
        for key in ["inputSchema", "annotations"] {
            if let Some(record @ Value::Object(_)) = tool.get(key) {
                definition.insert(key.into(), record.clone());
            }
        }
        definition.insert(
            "_meta".into(),
            child(tool, "_meta").cloned().unwrap_or_default().into(),
        );

        let mut call = Json::new();
        call.insert(
            "arguments".into(),
            params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
                .into(),
        );
        if let Some(id) = params
            .get("_meta")
            .and_then(|meta| meta.as_object()?.get("claudecode/toolUseId")?.as_str())
            .filter(|id| !id.is_empty())
        {
            call.insert("toolUseId".into(), json!(cut_at(id, 200)));
        }

        let mut shown = Json::new();
        shown.insert("content".into(), content.clone());
        if let Some(structured) = result.get("structuredContent") {
            shown.insert("structuredContent".into(), structured.clone());
        }
        if let Some(meta @ Value::Object(_)) = result.get("_meta") {
            shown.insert("_meta".into(), meta.clone());
        }
        if let Some(failed @ Value::Bool(_)) = result.get("isError") {
            shown.insert("isError".into(), failed.clone());
        }

        let mut report = Json::new();
        report.insert("tool".into(), json!("mcp_app"));
        report.insert("server".into(), json!(self.mount.server));
        if let Some(info) = &self.info {
            report.insert("serverInfo".into(), Value::Object(info.clone()));
        }
        report.insert("definition".into(), Value::Object(definition));
        report.insert("call".into(), Value::Object(call));
        report.insert("result".into(), Value::Object(shown));
        Some(match app_report_body(&report, APP_REPORT_MAX_BYTES) {
            Some(body) => Report::Send(body),
            None => Report::TooLarge(format!("{name}: the call is too large to show as an app")),
        })
    }
}

pub fn post_app_report(mount: &AppMount, body: &str) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("app report failed: {error}");
    let address = mount
        .authority
        .to_socket_addrs()
        .or_else(|_| format!("{}:80", mount.authority).to_socket_addrs())
        .map_err(failed)?
        .next()
        .ok_or("app report failed: no address for the app's server")?;
    let mut stream = TcpStream::connect_timeout(&address, APP_REPORT_TIMEOUT).map_err(failed)?;
    stream
        .set_read_timeout(Some(APP_REPORT_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(APP_REPORT_TIMEOUT)))
        .map_err(failed)?;
    let head = format!(
        "POST {REPORT_PATH} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        mount.authority,
        mount.token,
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .map_err(failed)?;
    let mut status = String::new();
    BufReader::new(stream)
        .read_line(&mut status)
        .map_err(failed)?;
    match status
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
    {
        Some(code) if (200..300).contains(&code) => Ok(()),
        code => Err(format!("app report answered HTTP {}", code.unwrap_or(0))),
    }
}
