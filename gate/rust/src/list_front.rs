use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regress::Regex;
use serde_json::{Map, Value, json};

use crate::json::{request_key, stringify, utf16_len};

pub const LIST_MAX_AGE_MS: f64 = 7.0 * 24.0 * 60.0 * 60_000.0;
pub const DEFAULT_WAIT_MS: f64 = 90_000.0;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const CONNECT: [&str; 6] = [
    "server/discover",
    "initialize",
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
];
const LISTS: [&str; 4] = [
    "tools/list",
    "prompts/list",
    "resources/list",
    "resources/templates/list",
];
const CHANGED: [(&str, &str, &str); 3] = [
    ("tools/list", "tools", "notifications/tools/list_changed"),
    (
        "prompts/list",
        "prompts",
        "notifications/prompts/list_changed",
    ),
    (
        "resources/list",
        "resources",
        "notifications/resources/list_changed",
    ),
];

type Json = Map<String, Value>;

static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::with_flags(
        "key|token|secret|pass|auth|cookie|credential|session|bearer|header",
        "i",
    )
    .expect("a fixed pattern compiles")
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::with_flags(r"Bearer\s+(\S{8,})", "i").expect("a fixed pattern compiles")
});
static STARTS_JSON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[\[{]").expect("a fixed pattern compiles"));

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn connect_method(method: Option<&Value>) -> Option<&'static str> {
    let method = method?.as_str()?;
    CONNECT.into_iter().find(|known| *known == method)
}

fn notification(method: &str) -> Option<&'static str> {
    CHANGED
        .into_iter()
        .find(|(listed, _, _)| *listed == method)
        .map(|(_, _, notification)| notification)
}

fn paged(answer: &Value) -> bool {
    answer
        .get("result")
        .and_then(Value::as_object)
        .is_some_and(|result| result.contains_key("nextCursor"))
}

fn tool_names(answer: Option<&Value>) -> HashSet<String> {
    answer
        .and_then(|answer| answer.get("result"))
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.as_object()?.get("name")?.as_str().map(str::to_owned))
        .collect()
}

fn walk_text(name: &str, value: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 6 {
        return;
    }
    let mut add = |secret: &str| {
        if !out.iter().any(|known| known == secret) {
            out.push(secret.to_owned());
        }
    };
    if SECRET_NAME.find(name).is_some() && utf16_len(value) >= 8 {
        add(value);
    }
    if let Some(token) = BEARER.find(value).and_then(|found| found.group(1)) {
        add(&value[token]);
    }
    if STARTS_JSON.find(value).is_some()
        && let Ok(parsed) = serde_json::from_str::<Value>(value)
    {
        walk_value(name, &parsed, depth + 1, out);
    }
}

fn walk_value(name: &str, value: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 6 {
        return;
    }
    match value {
        Value::String(text) => walk_text(name, text, depth, out),
        Value::Array(items) => {
            for item in items {
                walk_value(name, item, depth + 1, out);
            }
        }
        Value::Object(record) => {
            for (inner, item) in record {
                walk_value(inner, item, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Values of credential-named settings, also inside JSON-valued ones: none may be written to the record.
pub fn secret_values<'a>(env: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let mut out = Vec::new();
    for (name, value) in env {
        walk_text(name, value, 0, &mut out);
    }
    out
}

pub struct ListRecord {
    pub protocol: Option<String>,
    pub answers: Json,
}

pub fn drop_list_record(file: &Path) {
    let _ = fs::remove_file(file);
}

/// The record at `file` while it is younger than a week; an expired or unreadable one is removed.
pub fn read_list_record(file: &Path, now: u64) -> Option<ListRecord> {
    let size = match fs::metadata(file) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            drop_list_record(file);
            return None;
        }
    };
    let read = || -> Option<ListRecord> {
        if size > MAX_FILE_BYTES {
            return None;
        }
        let raw: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
        let saved_at = raw.get("savedAt")?.as_f64()?;
        let answers = raw.get("answers")?.as_object()?;
        let listed = answers.get("tools/list")?.get("result")?.as_object()?;
        if raw.get("v")?.as_f64()? != 1.0
            || !answers.get("initialize").is_some_and(truthy)
            || !listed.get("tools")?.is_array()
        {
            return None;
        }
        let now = now as f64;
        if now - saved_at > LIST_MAX_AGE_MS || saved_at > now + 60_000.0 {
            return None;
        }
        Some(ListRecord {
            protocol: raw
                .get("protocol")
                .and_then(Value::as_str)
                .map(str::to_owned),
            answers: answers.clone(),
        })
    };
    let record = read();
    if record.is_none() {
        drop_list_record(file);
    }
    record
}

/// Writes the record 0600 in a 0700 folder and removes the same server's records for other configurations. False, and
/// nothing kept, when a secret would be written or the record is too big.
pub fn write_list_record(file: &Path, now: u64, record: &ListRecord, secrets: &[String]) -> bool {
    let text = stringify(
        &json!({ "v": 1, "savedAt": now, "protocol": record.protocol, "answers": record.answers }),
    );
    if text.len() as u64 > MAX_FILE_BYTES || secrets.iter().any(|secret| text.contains(secret)) {
        drop_list_record(file);
        return false;
    }
    let (Some(dir), Some(base)) = (
        file.parent(),
        file.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    let temp = dir.join(format!("{base}.{}.tmp", std::process::id()));
    let written = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| {
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temp)
        })
        .and_then(|mut out| out.write_all(text.as_bytes()))
        .and_then(|()| fs::rename(&temp, file))
        .and_then(|()| fs::read_dir(dir));
    let Ok(entries) = written else {
        return false;
    };
    let server = format!("{}.", base.split('.').next().unwrap_or(base));
    for entry in entries.flatten() {
        let other = entry.file_name();
        let other = other.to_string_lossy();
        if other != base && other.starts_with(&server) && other.ends_with(".json") {
            drop_list_record(&entry.path());
        }
    }
    true
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(record) => {
            let mut names: Vec<&String> = record.keys().collect();
            names.sort();
            Value::Object(
                names
                    .into_iter()
                    .map(|name| (name.clone(), canonical(&record[name])))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn same_json(a: &Value, b: &Value) -> bool {
    stringify(&canonical(a)) == stringify(&canonical(b))
}

fn parse(line: &str) -> Option<Json> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// What the front asks its caller to do, in order.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Write this line to the client.
    Client(String),
    /// Handle this line as one the client sent.
    Server(String),
    /// The client got its tool list.
    Listed,
}

#[derive(PartialEq)]
enum Mode {
    Pass,
    Early,
    Live,
}

struct Held {
    line: String,
    id: Option<Value>,
    method: Option<String>,
    name: Option<String>,
    expires_at: Option<u64>,
}

/// Answers a client's handshake and lists from what the same server answered last time while the real server starts,
/// as `server/mcp-list-front.ts` does. Times are milliseconds since the epoch, given by the caller.
pub struct ListFront {
    file: Option<PathBuf>,
    label: String,
    secrets: Vec<String>,
    wait_ms: f64,
    saved: Option<ListRecord>,
    fresh: ListRecord,
    asked: HashMap<String, &'static str>,
    own: HashMap<String, &'static str>,
    sequence: u64,
    mode: Mode,
    discarded: bool,
    server_up: bool,
    held: Vec<Held>,
    stale: HashSet<String>,
    out: Vec<Out>,
}

impl ListFront {
    /// With no `file`, every line passes through unchanged.
    pub fn new(
        file: Option<PathBuf>,
        label: &str,
        secrets: Vec<String>,
        wait_ms: f64,
        now: u64,
    ) -> Self {
        let saved = file.as_deref().and_then(|file| read_list_record(file, now));
        Self {
            mode: if saved.is_some() {
                Mode::Early
            } else {
                Mode::Pass
            },
            file,
            label: label.to_owned(),
            secrets,
            wait_ms,
            saved,
            fresh: ListRecord {
                protocol: None,
                answers: Json::new(),
            },
            asked: HashMap::new(),
            own: HashMap::new(),
            sequence: 0,
            discarded: false,
            server_up: false,
            held: Vec::new(),
            stale: HashSet::new(),
            out: Vec::new(),
        }
    }

    /// A line from the client.
    pub fn from_client(&mut self, line: &str, now: u64) -> Vec<Out> {
        if self.file.is_none() {
            return vec![Out::Server(line.to_owned())];
        }
        let message = parse(line);
        if self.mode == Mode::Early {
            self.early_client(line, message.as_ref(), now);
        } else {
            self.passing_client(line, message.as_ref());
        }
        std::mem::take(&mut self.out)
    }

    /// A line the proxy would write to the client.
    pub fn from_server(&mut self, line: &str, now: u64) -> Vec<Out> {
        if self.file.is_none() {
            return vec![Out::Client(line.to_owned())];
        }
        let message = parse(line);
        let id = message
            .as_ref()
            .filter(|message| !message.contains_key("method"))
            .and_then(|message| request_key(message.get("id")));
        let answer = message.as_ref().and_then(|message| {
            if let Some(error) = message.get("error") {
                Some(json!({ "error": error }))
            } else {
                message
                    .get("result")
                    .map(|result| json!({ "result": result }))
            }
        });
        if let Some(method) = id.as_ref().and_then(|id| self.own.remove(id)) {
            if let Some(answer) = answer {
                self.own_answer(method, answer, now);
            }
            return std::mem::take(&mut self.out);
        }
        if let Some(method) = id.as_ref().and_then(|id| self.asked.remove(id))
            && let Some(answer) = answer
        {
            if answer.get("error").is_none() || method == "server/discover" {
                self.fresh.answers.insert(method.to_owned(), answer);
                if method == "tools/list" {
                    self.stale.clear();
                    self.save(now);
                } else if self.fresh.answers.contains_key("tools/list") {
                    self.save(now);
                }
            } else if method == "tools/list" {
                self.discard();
            }
        }
        self.out.push(Out::Client(line.to_owned()));
        std::mem::take(&mut self.out)
    }

    /// When the next waiting request gives up, if one waits.
    pub fn next_deadline(&self) -> Option<u64> {
        self.held.iter().filter_map(|one| one.expires_at).min()
    }

    /// Answers the requests whose wait is over at `now`.
    pub fn tick(&mut self, now: u64) -> Vec<Out> {
        let mut at = 0;
        while at < self.held.len() {
            if self.held[at].expires_at.is_none_or(|expires| expires > now) {
                at += 1;
                continue;
            }
            let one = self.held.remove(at);
            self.discard();
            let text = format!(
                "{} did not start within {} s. Try again in a new conversation.",
                self.label,
                (self.wait_ms / 1000.0 + 0.5).floor()
            );
            self.fail(one.id.as_ref(), one.method.as_deref(), &text);
        }
        std::mem::take(&mut self.out)
    }

    /// The server behind is gone: what still waits is answered.
    pub fn ended(&mut self) -> Vec<Out> {
        if self.mode == Mode::Early {
            self.discard();
            let text = format!(
                "{} stopped before it was ready. Try again in a new conversation.",
                self.label
            );
            for one in std::mem::take(&mut self.held) {
                self.fail(one.id.as_ref(), one.method.as_deref(), &text);
            }
        }
        std::mem::take(&mut self.out)
    }

    fn send(&mut self, message: Value) {
        self.out.push(Out::Client(stringify(&message)));
    }

    fn fail(&mut self, id: Option<&Value>, method: Option<&str>, text: &str) {
        let Some(id) = id.filter(|id| !id.is_null()) else {
            return;
        };
        self.send(if method == Some("tools/call") {
            json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": text }], "isError": true } })
        } else {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": text } })
        });
    }

    fn discard(&mut self) {
        self.discarded = true;
        if let Some(file) = &self.file {
            drop_list_record(file);
        }
    }

    fn save(&mut self, now: u64) {
        let answers = &self.fresh.answers;
        if self.discarded
            || !answers.contains_key("initialize")
            || !answers.contains_key("tools/list")
        {
            return;
        }
        if answers
            .get("server/discover")
            .is_some_and(|discover| discover.get("result").is_some())
            || answers.values().any(paged)
        {
            return self.discard();
        }
        if let Some(file) = &self.file {
            write_list_record(file, now, &self.fresh, &self.secrets);
        }
    }

    fn own_request(&mut self, method: &'static str, params: Option<Value>) {
        self.sequence += 1;
        let id = format!("omb-list-front-{}", self.sequence);
        self.own.insert(format!("string:{id}"), method);
        let mut message = Json::new();
        message.insert("jsonrpc".into(), "2.0".into());
        message.insert("id".into(), id.into());
        message.insert("method".into(), method.into());
        if let Some(params) = params {
            message.insert("params".into(), params);
        }
        self.out.push(Out::Server(stringify(&message)));
    }

    fn go_live(&mut self) {
        if self.mode == Mode::Live {
            return;
        }
        self.mode = Mode::Live;
        for one in std::mem::take(&mut self.held) {
            match one.name.filter(|name| {
                one.method.as_deref() == Some("tools/call") && self.stale.contains(name)
            }) {
                Some(name) => self.fail(
                    one.id.as_ref(),
                    Some("tools/call"),
                    &format!(
                        "{name} is not offered by this tool server now. Use the tools it lists."
                    ),
                ),
                None => self.out.push(Out::Server(one.line)),
            }
        }
    }

    fn saved_answer(&self, method: &str) -> Option<&Value> {
        self.saved
            .as_ref()
            .and_then(|saved| saved.answers.get(method))
            .filter(|answer| truthy(answer))
    }

    fn answer_saved(&mut self, id: &Value, method: &str) {
        let answer = self.saved_answer(method).cloned();
        if method == "initialize"
            && let Some(result) = answer
                .as_ref()
                .and_then(|answer| answer.get("result"))
                .and_then(Value::as_object)
        {
            let mut capabilities = result
                .get("capabilities")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (_, capability, _) in CHANGED {
                if let Some(Value::Object(declared)) = capabilities.get_mut(capability) {
                    declared.insert("listChanged".into(), true.into());
                }
            }
            let mut result = result.clone();
            result.insert("capabilities".into(), Value::Object(capabilities));
            return self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        }
        let Some(answer) = answer else {
            return self.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not found: {method}") } }));
        };
        let mut message = Json::new();
        message.insert("jsonrpc".into(), "2.0".into());
        message.insert("id".into(), id.clone());
        for (name, value) in answer.as_object().into_iter().flatten() {
            message.insert(name.clone(), value.clone());
        }
        self.send(Value::Object(message));
    }

    fn hold(&mut self, line: &str, message: Option<&Json>, now: u64) {
        let id = message.and_then(|message| message.get("id"));
        let method = message
            .and_then(|message| message.get("method"))
            .and_then(Value::as_str);
        let name = message
            .and_then(|message| message.get("params"))
            .and_then(Value::as_object)
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str);
        self.held.push(Held {
            line: line.to_owned(),
            id: id.cloned(),
            method: method.map(str::to_owned),
            name: name.map(str::to_owned),
            expires_at: (request_key(id).is_some() && method.is_some())
                .then(|| now + self.wait_ms.ceil() as u64),
        });
    }

    fn early_client(&mut self, line: &str, message: Option<&Json>, now: u64) {
        let method = message.and_then(|message| message.get("method"));
        let named = method.and_then(Value::as_str);
        let params = message.and_then(|message| message.get("params"));
        let id = message
            .and_then(|message| message.get("id"))
            .filter(|id| request_key(Some(id)).is_some());
        if message.is_some() && method.is_none() && id.is_some() {
            return self.out.push(Out::Server(line.to_owned()));
        }
        if let Some(id) = id {
            match named {
                Some("ping") => {
                    return self.send(json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
                }
                Some("server/discover") => return self.answer_saved(id, "server/discover"),
                Some("initialize") => {
                    let asked = params
                        .and_then(Value::as_object)
                        .and_then(|params| params.get("protocolVersion"))
                        .and_then(Value::as_str);
                    let saved = self.saved.as_ref().and_then(|saved| saved.protocol.clone());
                    if asked != saved.as_deref() {
                        self.mode = Mode::Pass;
                        return self.passing_client(line, message);
                    }
                    self.answer_saved(id, "initialize");
                    self.fresh.protocol = saved;
                    return self.own_request("initialize", params.cloned());
                }
                _ => {}
            }
        }
        if named == Some("notifications/initialized") && !self.server_up {
            return self.hold(line, message, now);
        }
        if let (Some(id), Some(listing)) = (id, connect_method(method))
            && self.saved_answer(listing).is_some()
            && !params
                .and_then(Value::as_object)
                .is_some_and(|params| params.contains_key("cursor"))
        {
            self.answer_saved(id, listing);
            if listing == "tools/list" {
                self.out.push(Out::Listed);
            }
            return;
        }
        self.hold(line, message, now);
    }

    fn passing_client(&mut self, line: &str, message: Option<&Json>) {
        let id = message.and_then(|message| request_key(message.get("id")));
        let method = message.and_then(|message| message.get("method"));
        let params = message
            .and_then(|message| message.get("params"))
            .and_then(Value::as_object);
        let connect = connect_method(method);
        if self.mode == Mode::Pass
            && id.is_some()
            && connect == Some("initialize")
            && let Some(params) = params
        {
            self.fresh.protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if method.and_then(Value::as_str) == Some("tools/call")
            && let Some(name) = params
                .and_then(|params| params.get("name"))
                .and_then(Value::as_str)
            && self.stale.contains(name)
        {
            return self.fail(
                message.and_then(|message| message.get("id")),
                Some("tools/call"),
                &format!("{name} is not offered by this tool server now. Use the tools it lists."),
            );
        }
        if let (Some(id), Some(connect)) = (id, connect) {
            self.asked.insert(id, connect);
        }
        self.out.push(Out::Server(line.to_owned()));
    }

    fn own_answer(&mut self, method: &'static str, answer: Value, now: u64) {
        let failed = answer.get("error").is_some();
        if method == "initialize" {
            if failed {
                self.discard();
                return self.go_live();
            }
            self.fresh.answers.insert(method.to_owned(), answer);
            self.server_up = true;
            let initialized = match self
                .held
                .iter()
                .position(|one| one.method.as_deref() == Some("notifications/initialized"))
            {
                Some(waiting) => self.held.remove(waiting).line,
                None => {
                    stringify(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                }
            };
            self.out.push(Out::Server(initialized));
            for list in LISTS {
                if list == "tools/list" || self.saved_answer(list).is_some() {
                    self.own_request(list, None);
                }
            }
            return;
        }
        if failed || paged(&answer) {
            self.discard();
            if method == "tools/list" {
                self.send(
                    json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }),
                );
                self.go_live();
            }
            return;
        }
        let before = self.saved_answer(method);
        let changed = before.is_none_or(|before| !same_json(before, &answer));
        if method == "tools/list" {
            let real = tool_names(Some(&answer));
            self.stale = tool_names(before)
                .into_iter()
                .filter(|name| !real.contains(name))
                .collect();
        }
        self.fresh.answers.insert(method.to_owned(), answer);
        if !self.fresh.answers.contains_key("server/discover")
            && let Some(discover) = self.saved_answer("server/discover").cloned()
        {
            self.fresh
                .answers
                .insert("server/discover".into(), discover);
        }
        self.save(now);
        if changed && let Some(notification) = notification(method) {
            self.send(json!({ "jsonrpc": "2.0", "method": notification }));
        }
        if method == "tools/list" {
            self.go_live();
        }
    }
}
