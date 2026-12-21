use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio, exit};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use omb_gate::apps::{
    APP_ONLY_REFUSAL, AppObserver, MountError, Report, parse_app_mount, post_app_report,
    with_ui_extension,
};
use omb_gate::directory::{
    CALL_TOOL, Called, DESCRIBE_TOOL, DirectoryContext, INSTRUCTIONS_CHARS, SEARCH_TOOL,
    ToolDirectory, bounded, is_directory_tool, searches_catalog,
};
use omb_gate::guardrail_log::record_observations;
use omb_gate::guardrails::{Tool, format_block, read_policy_file};
use omb_gate::json::{STACK_BYTES, is_js_space, parse, request_key, stringify, utf16_len};
use omb_gate::list_front::{DEFAULT_WAIT_MS, ListFront, Out, secret_values};
use omb_gate::list_share::{fit_tool_list_to_share, is_tool, unfit_note};
use omb_gate::remote::{RemoteSpec, remote_spec, spawn as spawn_roomy};
use omb_gate::remote_bridge;
use omb_gate::schema_fit::{Profile, fit_tool_list, profile as schema_profile};
use omb_gate::scope::{ToolScope, allows_tool, is_server_name, parse_tool_scope};
use omb_gate::shape::{ResultStore, answer_query, query_tool};
use omb_gate::tree::{TreeProcess, descendants_of, signal_tree, stop_tree};
use omb_gate::trim::{
    QUERY_TOOL_NAME, TrimInput, normalize_result_budget, trim_result_text, trim_structured,
};
use serde_json::{Map, Value, json};

type Json = Map<String, Value>;

const GATE_ENV_KEYS: [&str; 11] = [
    "OMB_GATE_NAME",
    "OMB_GATE_SPILL_DIR",
    "OMB_GATE_BUDGET",
    "OMB_GATE_UPSTREAM",
    "OMB_GATE_SPILL_HINT",
    "OMB_GATE_TOOL_SCOPE",
    "OMB_GATE_GUARDRAILS_FILE",
    "OMB_GATE_DIRECTORY",
    "OMB_GATE_SEARCH",
    "OMB_GATE_RECORD",
    "OMB_GATE_APPS",
];
const UPSTREAM_HIDDEN: [&str; 4] = [
    "OMB_TOOL_LIST_SHARE",
    "OMB_TOOL_LIST_RECORD",
    "OMB_MCP_CLOCK_DIR",
    "OMB_MCP_LIST_CACHE",
];
const MAX_PAGES: usize = 100;
const RECORD_MAX_BYTES: usize = 2 * 1024 * 1024;
const SPILL_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const END_OF_INPUT_GRACE: Duration = Duration::from_secs(5);
const TREE_STOP_GRACE: Duration = Duration::from_millis(1_500);
const LAST_FRAMES_GRACE: Duration = Duration::from_millis(500);

static NAME: OnceLock<String> = OnceLock::new();
static CHILD_PID: AtomicI32 = AtomicI32::new(0);
static CHILD_DONE: AtomicBool = AtomicBool::new(false);
static TREE: Mutex<Vec<TreeProcess>> = Mutex::new(Vec::new());

fn name() -> &'static str {
    NAME.get().map(String::as_str).unwrap_or("mcp")
}

fn note(message: &str) {
    eprintln!("mcp-gate({}): {message}", name());
}

fn capture_tree() -> Vec<TreeProcess> {
    let pid = CHILD_PID.load(Ordering::SeqCst);
    let mut tree = TREE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if pid > 0 {
        for one in descendants_of(pid) {
            if !tree.contains(&one) {
                tree.push(one);
            }
        }
    }
    tree.clone()
}

fn signal_child(signal: i32) {
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid > 0 && !CHILD_DONE.load(Ordering::SeqCst) {
        unsafe { libc::kill(pid, signal) };
    }
}

fn leave(code: i32) -> ! {
    let tree = capture_tree();
    signal_child(libc::SIGTERM);
    stop_tree(&tree, TREE_STOP_GRACE);
    signal_child(libc::SIGKILL);
    exit(code)
}

fn fail(message: &str) -> ! {
    note(message);
    let tree = capture_tree();
    signal_child(libc::SIGTERM);
    signal_tree(&tree, libc::SIGTERM);
    exit(1)
}

fn gate_environment() -> HashMap<String, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return std::env::vars().collect();
    }
    let private = || -> Option<HashMap<String, String>> {
        let [flag, key] = args.as_slice() else {
            return None;
        };
        let hash = key.strip_prefix("OMB_GATE_CONFIG_")?;
        if flag != "--config-env"
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return None;
        }
        let value: Value = serde_json::from_str(&std::env::var(key).ok()?).ok()?;
        let record = value.as_object()?;
        let text = |name: &str| record.get(name).is_some_and(Value::is_string);
        let remote = record
            .get("OMB_GATE_UPSTREAM")
            .and_then(Value::as_str)
            .and_then(|upstream| serde_json::from_str::<Value>(upstream).ok())
            .is_some_and(|upstream| upstream.get("remote").is_some());
        if !(text("OMB_GATE_NAME") || remote)
            || !text("OMB_GATE_UPSTREAM")
            || !remote
                && ![
                    "OMB_GATE_TOOL_SCOPE",
                    "OMB_GATE_GUARDRAILS_FILE",
                    "OMB_GATE_APPS",
                    "OMB_GATE_SEARCH",
                ]
                .into_iter()
                .any(text)
        {
            return None;
        }
        record
            .iter()
            .map(|(name, setting)| {
                Some((
                    GATE_ENV_KEYS
                        .contains(&name.as_str())
                        .then(|| name.clone())?,
                    setting.as_str()?.to_owned(),
                ))
            })
            .collect()
    };
    private().unwrap_or_else(|| {
        eprintln!("mcp-gate: invalid private configuration");
        exit(1)
    })
}

fn js_number(text: Option<&String>) -> f64 {
    let Some(text) = text else { return f64::NAN };
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    if text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

struct CommandSpec {
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

enum Upstream {
    Command(CommandSpec),
    Remote(Box<RemoteSpec>),
}

enum Sink {
    Child(ChildStdin),
    Remote(Sender<String>),
}

fn upstream_spec(raw: Option<&String>) -> Upstream {
    let Ok(parsed) = serde_json::from_str::<Value>(raw.map(String::as_str).unwrap_or("")) else {
        fail("OMB_GATE_UPSTREAM is not valid JSON")
    };
    if let Some(remote) = parsed.get("remote") {
        let Some(mut spec) = remote_spec(remote) else {
            fail("OMB_GATE_UPSTREAM names an invalid remote server")
        };
        // Settings a later step gave this gate's own environment, which a child process would have inherited.
        for (header, variable) in parsed
            .get("envHeaders")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let value = variable
                .as_str()
                .and_then(|variable| std::env::var(variable).ok())
                .filter(|value| !value.is_empty());
            if let Some(value) = value {
                spec = spec.with_header(header, &value).unwrap_or_else(|| {
                    fail("OMB_GATE_UPSTREAM names a header this gate cannot send")
                });
            }
        }
        return Upstream::Remote(Box::new(spec));
    }
    let command = parsed.get("command").and_then(Value::as_str).unwrap_or("");
    if command.is_empty() {
        fail("OMB_GATE_UPSTREAM needs a command");
    }
    let strings = |value: &Value| value.as_str().map(str::to_owned);
    let args = match parsed.get("args") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(args) => args
            .as_array()
            .and_then(|args| args.iter().map(strings).collect()),
    };
    let env = match parsed.get("env") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(env) => env.as_object().and_then(|env| {
            env.iter()
                .map(|(key, value)| Some((key.clone(), strings(value)?)))
                .collect()
        }),
    };
    let (Some(args), Some(env)) = (args, env) else {
        fail("OMB_GATE_UPSTREAM needs string args and env")
    };
    Upstream::Command(CommandSpec {
        command: command.to_owned(),
        args,
        env,
    })
}

fn split_command(cli: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in cli.trim().chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn resolve_spawn(command: &str, args: Vec<String>) -> (String, Vec<String>) {
    let trimmed = command.trim();
    if trimmed.contains(' ') && Path::new(trimmed).exists() {
        return (trimmed.to_owned(), args);
    }
    let mut split = split_command(command);
    if split.len() > 1 || split.first().map(String::as_str) != Some(trimmed) {
        if split.is_empty() {
            return (command.to_owned(), args);
        }
        let head = split.remove(0);
        split.extend(args);
        return (head, split);
    }
    (command.to_owned(), args)
}

fn sweep_spill(dir: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let Some(cutoff) = SystemTime::now().checked_sub(SPILL_MAX_AGE) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_text_block(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
        && block.get("text").is_some_and(Value::is_string)
}

fn block_text(block: &Value) -> &str {
    block.get("text").and_then(Value::as_str).unwrap_or("")
}

fn same_value(a: &Value, b: &Value, depth: usize) -> bool {
    match (a, b) {
        (Value::Array(left), Value::Array(right)) => {
            depth <= 200
                && left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(a, b)| same_value(a, b, depth + 1))
        }
        (Value::Object(left), Value::Object(right)) => {
            depth <= 200
                && left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| same_value(value, other, depth + 1))
                })
        }
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => a == b,
    }
}

fn model_visible(tool: &Value) -> bool {
    match tool
        .get("_meta")
        .and_then(|meta| meta.get("ui"))
        .filter(|ui| ui.is_object())
        .and_then(|ui| ui.get("visibility"))
        .and_then(Value::as_array)
    {
        Some(list) => list.iter().any(|who| who.as_str() == Some("model")),
        None => true,
    }
}

fn without_result_images(result: &mut Json) -> bool {
    let Some(Value::Array(content)) = result.get_mut("content") else {
        return false;
    };
    let mut replaced = false;
    for part in content.iter_mut().filter(|part| {
        part.is_object() && part.get("type").and_then(Value::as_str) == Some("image")
    }) {
        let mime = part
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("image");
        let size = match part.get("data").and_then(Value::as_str) {
            Some(data) => format!(
                ", ~{} kB",
                ((utf16_len(data) as f64 * 3.0 / 4.0 / 1024.0).round() as u64).max(1)
            ),
            None => String::new(),
        };
        *part = json!({ "type": "text", "text": format!("[Image from this tool's result not shown: this model reads text only ({mime}{size}).]") });
        replaced = true;
    }
    replaced
}

enum Pending {
    Call {
        tool: String,
        trim: bool,
        params: Option<Value>,
    },
    Initialize {
        original: Option<String>,
    },
    List,
    Load,
    Page {
        own: bool,
        id: Option<Value>,
        tools: Vec<Value>,
        pages: usize,
        cursors: Vec<String>,
    },
    Other,
}

struct Search {
    always: bool,
    record: Option<String>,
    catalog: Option<ToolDirectory>,
    searching: bool,
    own_requests: usize,
    loading: bool,
    waiting: Vec<String>,
    title: Option<String>,
    instructions: Option<String>,
}

fn record_tool_list(path: &str, tools: &[Value]) {
    let kept: Vec<Value> = tools
        .iter()
        .map(|tool| {
            ["name", "description", "inputSchema"]
                .into_iter()
                .filter_map(|key| Some((key.to_owned(), tool.get(key)?.clone())))
                .collect::<Json>()
                .into()
        })
        .collect();
    let text = stringify(&json!({ "tools": kept }));
    if text.len() > RECORD_MAX_BYTES {
        return;
    }
    if let Some(dir) = Path::new(path).parent() {
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
    }
    let staged = format!("{path}.{}.tmp", std::process::id());
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&staged)
        .and_then(|mut file| file.write_all(text.as_bytes()));
    if written.is_ok() {
        let _ = fs::rename(&staged, path);
    }
}

struct Gate {
    budget: usize,
    spill_dir: String,
    spill_hint: bool,
    directory: bool,
    search: Option<Search>,
    text_only: bool,
    schema_profile: Option<&'static Profile>,
    tool_limit: Option<usize>,
    list_share: Option<usize>,
    list_record: Option<String>,
    clock_dir: Option<String>,
    scope: Option<ToolScope>,
    guardrails_file: Option<String>,
    store: ResultStore,
    spilled: usize,
    pending: HashMap<String, Pending>,
    app_only: HashSet<String>,
    observer: Option<AppObserver>,
    output_schemas: HashMap<String, bool>,
    upstream: Option<Sink>,
    outbox: Vec<String>,
}

impl Gate {
    fn out(&mut self, line: &str) {
        self.outbox.push(line.to_owned());
    }

    fn forward(&mut self, line: &str) {
        match self.upstream.as_mut() {
            Some(Sink::Child(upstream)) => {
                let _ = upstream
                    .write_all(line.as_bytes())
                    .and_then(|()| upstream.write_all(b"\n"))
                    .and_then(|()| upstream.flush());
            }
            Some(Sink::Remote(frames)) => {
                let _ = frames.send(line.to_owned());
            }
            None => {}
        }
    }

    /// A catalog that could not be read whole: the request that asked for it fails, or every call that waited on the gate's own read.
    fn catalog_failed(&mut self, own: bool, id: Option<Value>, error: Value) {
        if !own {
            return self.out(&stringify(
                &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
            ));
        }
        let waiting = self.search.as_mut().map(|search| {
            search.loading = false;
            std::mem::take(&mut search.waiting)
        });
        for line in waiting.unwrap_or_default() {
            let id = parse(&line).and_then(|frame| frame.get("id").cloned());
            self.out(&stringify(
                &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
            ));
        }
    }

    fn reject(&mut self, id: Option<&Value>, code: i64, message: &str) {
        let id = if request_key(id).is_some() {
            id.cloned()
        } else {
            None
        };
        self.out(&stringify(
            &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        ));
    }

    fn tool_error(&mut self, id: Option<&Value>, text: &str) {
        let id = request_key(id).and(id);
        self.out(&stringify(&json!({ "jsonrpc": "2.0", "id": id, "result": { "isError": true, "content": [{ "type": "text", "text": text }] } })));
    }

    fn call_target<'a>(&self, name: &'a str, args: Option<&'a Value>) -> Option<&'a str> {
        if !self.directory {
            return Some(name);
        }
        match name {
            SEARCH_TOOL | DESCRIBE_TOOL => None,
            CALL_TOOL => args
                .and_then(|args| args.get("name"))
                .and_then(Value::as_str)
                .filter(|target| !target.trim().is_empty()),
            _ => Some(name),
        }
    }

    fn spill(&mut self, tool: &str, text: &str) -> Option<String> {
        if self.spill_dir.is_empty() {
            return None;
        }
        let safe: String = tool
            .chars()
            .flat_map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                    vec![ch]
                } else {
                    vec!['-'; ch.len_utf16()]
                }
            })
            .take(60)
            .collect();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis())
            .unwrap_or(0);
        let path = Path::new(&self.spill_dir).join(format!(
            "{now}-{}-{}-{}.json",
            std::process::id(),
            self.spilled,
            if safe.is_empty() { "tool" } else { &safe }
        ));
        self.spilled += 1;
        let written = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.spill_dir)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&path)
            })
            .and_then(|mut file| file.write_all(text.as_bytes()));
        match written {
            Ok(()) => Some(path.to_string_lossy().into_owned()),
            Err(error) => {
                note(&format!("could not save the full result: {error}"));
                None
            }
        }
    }

    fn trim_call_result(&mut self, result: &mut Json, tool: &str) -> bool {
        let budget = self.budget;
        if budget == 0 {
            return false;
        }
        let Some(Value::Array(content)) = result.get("content") else {
            return false;
        };
        let texts: Vec<usize> = content
            .iter()
            .enumerate()
            .filter(|(_, block)| is_text_block(block))
            .map(|(index, _)| index)
            .collect();
        let total: usize = texts
            .iter()
            .map(|&index| utf16_len(block_text(&content[index])))
            .sum();
        if texts.is_empty() || total <= budget {
            return false;
        }
        let whole = texts
            .iter()
            .map(|&index| block_text(&content[index]))
            .collect::<Vec<_>>()
            .join("\n");
        let path = self.spill(tool, &whole);
        let mut parsed = if texts.len() == 1 {
            parse(&whole)
        } else {
            None
        };
        let structured = result
            .get("structuredContent")
            .filter(|value| value.is_object() || value.is_array());
        let structured_is_text = matches!((&parsed, structured), (Some(parsed), Some(structured)) if same_value(parsed, structured, 0));
        let held = match &parsed {
            Some(value) if value.is_object() || value.is_array() => {
                Some(self.store.put(whole, value))
            }
            _ => None,
        };

        let Some(Value::Array(content)) = result.get_mut("content") else {
            return false;
        };
        let mut trimmed = false;
        let mut kept_value: Option<Value> = None;
        let mut blocks_left = texts
            .iter()
            .filter(|&&index| !block_text(&content[index]).is_empty())
            .count();
        let mut omission_pending = blocks_left > budget;
        let mut remaining = budget as f64 - f64::from(u8::from(omission_pending));
        for &index in &texts {
            let Some(Value::String(text)) = content[index].get_mut("text") else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            let share = (remaining / blocks_left as f64).ceil();
            blocks_left -= 1;
            if share == 0.0 {
                *text = if omission_pending {
                    "…".into()
                } else {
                    String::new()
                };
                omission_pending = false;
                trimmed = true;
                continue;
            }
            let outcome = trim_result_text(TrimInput {
                text,
                budget: share,
                spill_path: path.as_deref(),
                spill_hint: self.spill_hint,
                held: held.as_ref(),
                parsed: parsed.take(),
            });
            let Some(outcome) = outcome else {
                remaining -= utf16_len(text) as f64;
                continue;
            };
            remaining -= utf16_len(&outcome.text) as f64;
            *text = outcome.text;
            kept_value = outcome.value;
            trimmed = true;
        }

        if trimmed && !self.output_schemas.get(tool).copied().unwrap_or(false) {
            result.shift_remove("structuredContent");
        } else if trimmed
            && let Some(structured) = result
                .get_mut("structuredContent")
                .filter(|value| value.is_object() || value.is_array())
        {
            match kept_value {
                Some(kept) if structured_is_text && (kept.is_object() || kept.is_array()) => {
                    *structured = kept
                }
                _ => {
                    trim_structured(structured, budget);
                }
            }
        }
        trimmed
    }

    fn client_frame(&mut self, line: &str) {
        let restricted = self.scope.is_some() || self.guardrails_file.is_some();
        let mut message: Option<Json> = None;
        if !line.trim().is_empty() {
            match parse(line) {
                Some(Value::Object(record)) => message = Some(record),
                Some(_) => {}
                None if restricted => return self.reject(None, -32700, "Invalid JSON-RPC frame"),
                None => {}
            }
            if restricted
                && message
                    .as_ref()
                    .and_then(|message| message.get("jsonrpc"))
                    .and_then(Value::as_str)
                    != Some("2.0")
            {
                return self.reject(
                    message.as_ref().and_then(|message| message.get("id")),
                    -32600,
                    "Invalid JSON-RPC frame",
                );
            }
        }
        let raw_id = message.as_ref().and_then(|message| message.get("id"));
        let id = request_key(raw_id);
        let method = message
            .as_ref()
            .and_then(|message| message.get("method"))
            .and_then(Value::as_str);
        let params = message
            .as_ref()
            .and_then(|message| message.get("params"))
            .and_then(Value::as_object);
        let called = params.and_then(|params| params.get("name"));
        let arguments = params.and_then(|params| params.get("arguments"));
        let is_call = method == Some("tools/call");

        if is_call
            && id.is_some()
            && called
                .and_then(Value::as_str)
                .is_some_and(is_directory_tool)
            && let Some(search) = self.search.as_mut()
            && search.catalog.is_none()
        {
            search.waiting.push(line.to_owned());
            if search.loading {
                return;
            }
            search.loading = true;
            let own = format!("omb-search-{}", search.own_requests);
            search.own_requests += 1;
            self.pending.insert(format!("string:{own}"), Pending::Load);
            return self.forward(&stringify(
                &json!({ "jsonrpc": "2.0", "id": own, "method": "tools/list" }),
            ));
        }
        if self.search.is_some()
            && method == Some("tools/list")
            && params.is_some_and(|params| params.contains_key("cursor"))
        {
            return self.reject(raw_id, -32602, "Invalid cursor");
        }
        if self.budget > 0 && is_call && called.and_then(Value::as_str) == Some(QUERY_TOOL_NAME) {
            if id.is_some() {
                self.out(&stringify(&json!({ "jsonrpc": "2.0", "id": raw_id, "result": answer_query(&self.store, arguments, self.budget) })));
            }
            return;
        }
        if restricted && is_call {
            let (Some(_), Some(called)) = (&id, called.and_then(Value::as_str)) else {
                return self.reject(raw_id, -32602, "Invalid tool call");
            };
            if arguments.is_some_and(|arguments| !arguments.is_object()) {
                return self.reject(raw_id, -32602, "Invalid tool call");
            }
            let empty = json!({});
            let inner = arguments.and_then(|arguments| arguments.get("arguments"));
            let target = self.call_target(called, arguments);
            let bridged = if name() == "agents" && called == "use_tool" {
                arguments
                    .and_then(|arguments| arguments.get("name"))
                    .and_then(Value::as_str)
                    .filter(|target| !target.trim().is_empty())
            } else {
                None
            };
            let targets = [
                (
                    target,
                    if target == Some(called) {
                        arguments
                    } else {
                        inner
                    },
                ),
                (bridged, inner),
            ];
            if let Some(scope) = &self.scope
                && targets.iter().any(|(target, args)| {
                    target.is_some_and(|target| {
                        !allows_tool(scope, name(), target, Some(args.unwrap_or(&empty)))
                    })
                })
            {
                return self.reject(
                    raw_id,
                    -32602,
                    "Tool selection excludes this tool. Check the bot's Access settings.",
                );
            }
            if let Some(path) = &self.guardrails_file {
                let refusal = if self.directory && called == CALL_TOOL && target.is_none() {
                    Some(format_block(
                        "invalid-directory-call",
                        "Directory tool call requires a valid tool name.",
                    ))
                } else if name() == "agents" && called == "use_tool" && bridged.is_none() {
                    Some(format_block(
                        "invalid-bridged-call",
                        "Bridged agents tool call requires a valid tool name.",
                    ))
                } else {
                    match read_policy_file(path) {
                        Err(error) => Some(format_block("policy-load-error", &error)),
                        Ok(policy) => {
                            for (target, args) in &targets {
                                let Some(target) = *target else { continue };
                                let tool = Tool::Mcp {
                                    server: name(),
                                    name: target,
                                };
                                let verdict = policy.evaluate(tool, args.unwrap_or(&empty));
                                if let Some(rule) = verdict.blocking {
                                    self.tool_error(raw_id, &format_block(&rule.id, &rule.message));
                                }
                                record_observations(policy.log.as_ref(), tool, &verdict);
                                if verdict.blocking.is_some() {
                                    return;
                                }
                            }
                            None
                        }
                    }
                };
                if let Some(refusal) = refusal {
                    return self.tool_error(raw_id, &refusal);
                }
            }
        }
        if is_call
            && let Some(called) = called.and_then(Value::as_str)
            && self
                .call_target(called, arguments)
                .is_some_and(|target| self.app_only.contains(target))
        {
            return self.reject(raw_id, -32602, APP_ONLY_REFUSAL);
        }
        if restricted && method == Some("tools/list") && id.is_none() {
            return self.reject(raw_id, -32600, "Tool listing needs a request ID");
        }
        if let (Some(id), Some(called), Some(search)) = (
            id.as_ref().filter(|_| is_call),
            called.and_then(Value::as_str),
            self.search.as_ref(),
        ) && is_directory_tool(called)
            && (search.searching
                || !search
                    .catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.has(called)))
        {
            if restricted && self.pending.contains_key(id) {
                fail("duplicate request ID on a restricted connection");
            }
            let Some(catalog) = &search.catalog else {
                unreachable!("a directory call waits for the catalog")
            };
            let answer = match called {
                SEARCH_TOOL => catalog.search(arguments),
                DESCRIBE_TOOL => catalog.describe(arguments),
                _ => match catalog.call(arguments) {
                    Called::Answer(answer) => answer,
                    Called::Run { name, arguments } => {
                        let mut forwarded = message.clone().unwrap_or_default();
                        if let Some(Value::Object(params)) = forwarded.get_mut("params") {
                            params.insert("name".to_owned(), json!(name));
                            params.insert("arguments".to_owned(), arguments);
                        }
                        let params = forwarded
                            .get("params")
                            .filter(|_| self.observer.is_some())
                            .cloned();
                        self.pending.insert(
                            id.clone(),
                            Pending::Call {
                                tool: name,
                                trim: true,
                                params,
                            },
                        );
                        return self.forward(&stringify(&forwarded));
                    }
                },
            };
            return self.out(&stringify(
                &json!({ "jsonrpc": "2.0", "id": raw_id, "result": answer }),
            ));
        }
        if let (Some(id), Some(method)) = (id, method) {
            if restricted && self.pending.contains_key(&id) {
                fail("duplicate request ID on a restricted connection");
            }
            if is_call {
                let called = called.and_then(Value::as_str).unwrap_or("tool");
                let target = self.call_target(called, arguments);
                let pending = Pending::Call {
                    tool: target.unwrap_or(called).to_owned(),
                    trim: target.is_some(),
                    params: params
                        .filter(|_| self.observer.is_some())
                        .map(|params| Value::Object(params.clone())),
                };
                self.pending.insert(id, pending);
            } else if method == "initialize" && (self.observer.is_some() || self.search.is_some()) {
                if self
                    .observer
                    .as_ref()
                    .is_some_and(|observer| observer.mount.extension)
                {
                    let mut extended = message.clone().unwrap_or_default();
                    extended.insert(
                        "params".to_owned(),
                        with_ui_extension(extended.get("params")),
                    );
                    self.pending.insert(
                        id,
                        Pending::Initialize {
                            original: Some(line.to_owned()),
                        },
                    );
                    return self.forward(&stringify(&extended));
                }
                self.pending
                    .insert(id, Pending::Initialize { original: None });
            } else if method == "tools/list" {
                self.pending.insert(id, Pending::List);
            } else if restricted {
                self.pending.insert(id, Pending::Other);
            }
        }
        self.forward(line);
    }

    fn note_tools_listed(&mut self) {
        let Some(dir) = self.clock_dir.take() else {
            return;
        };
        if !is_server_name(name()) {
            return;
        }
        let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_millis() as u64)
            .unwrap_or(0);
        let path = Path::new(&dir).join(format!("{}.{}.json", name(), std::process::id()));
        if let Ok(mut file) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = file.write_all(stringify(&json!({ "server": name(), "at": at })).as_bytes());
        }
    }

    fn upstream_frame(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let restricted = self.scope.is_some();
        let mut message = match parse(line) {
            Some(Value::Object(record))
                if !restricted || record.get("jsonrpc").and_then(Value::as_str) == Some("2.0") =>
            {
                record
            }
            Some(_) if restricted => fail("invalid upstream frame on a restricted connection"),
            None if restricted => fail("unreadable upstream frame on a restricted connection"),
            _ => return self.out(line),
        };
        let id = if message.get("method").is_some_and(Value::is_string) {
            None
        } else {
            request_key(message.get("id"))
        };
        let mut request = id.as_ref().and_then(|id| self.pending.remove(id));
        if restricted && id.is_some() && request.is_none() {
            fail("unrequested upstream response on a restricted connection");
        }
        let answered = !message.contains_key("error");
        if !answered
            && let Some(id) = &id
            && let Some(Pending::Initialize {
                original: Some(original),
            }) = &request
        {
            note("the server refused the MCP Apps extension; connecting without it");
            let original = original.clone();
            self.pending
                .insert(id.clone(), Pending::Initialize { original: None });
            return self.forward(&original);
        }
        if let Some(Pending::Initialize { .. }) = &request
            && let Some(observer) = self.observer.as_mut()
        {
            observer.initialized(message.get("result"));
        }
        if answered
            && let Some(Pending::Initialize { .. }) = &request
            && let Some(search) = self.search.as_mut()
            && let Some(Value::Object(result)) = message.get_mut("result")
        {
            let info = result.get("serverInfo").filter(|info| info.is_object());
            search.title = info
                .and_then(|info| {
                    let text = |key: &str| info.get(key).and_then(Value::as_str);
                    text("title").or_else(|| text("name"))
                })
                .map(str::to_owned);
            if let Some(Value::String(instructions)) = result.get_mut("instructions") {
                search.instructions = Some(instructions.clone());
                *instructions = bounded(instructions, INSTRUCTIONS_CHARS);
            }
        }
        if message.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed")
            && let Some(search) = self.search.as_mut()
        {
            search.catalog = None;
        }
        if !answered && matches!(request, Some(Pending::Load | Pending::Page { .. })) {
            let error = message.get("error").cloned().unwrap_or(Value::Null);
            return match request {
                Some(Pending::Page { own: false, id, .. }) => self.catalog_failed(false, id, error),
                _ => self.catalog_failed(true, None, error),
            };
        }
        let mut own_load = false;
        let mut withheld: Vec<String> = Vec::new();
        if let Some(search) = self.search.as_mut()
            && answered
            && matches!(
                request,
                Some(Pending::List | Pending::Load | Pending::Page { .. })
            )
            && let Some(Value::Object(result)) = message.get_mut("result")
            && result.get("tools").is_some_and(Value::is_array)
        {
            let Some(Value::Array(mut tools)) = result.shift_remove("tools") else {
                unreachable!("the result's tools were just seen to be a list")
            };
            let cursor = result.shift_remove("nextCursor");
            let (own, asked_as, mut pages, mut cursors) = match request {
                Some(Pending::Page {
                    own,
                    id,
                    tools: before,
                    pages,
                    cursors,
                }) => {
                    tools.splice(0..0, before);
                    (own, id, pages, cursors)
                }
                Some(Pending::Load) => (true, None, 0, Vec::new()),
                _ => (false, message.get("id").cloned(), 0, Vec::new()),
            };
            pages += 1;
            let next = match cursor {
                None | Some(Value::Null) => None,
                Some(Value::String(cursor)) if cursor.is_empty() => None,
                Some(Value::String(cursor)) if pages < MAX_PAGES && !cursors.contains(&cursor) => {
                    Some(Ok(cursor))
                }
                Some(_) => Some(Err(())),
            };
            match next {
                Some(Ok(cursor)) => {
                    let request = stringify(
                        &json!({ "jsonrpc": "2.0", "id": format!("omb-search-{}", search.own_requests), "method": "tools/list", "params": { "cursor": cursor } }),
                    );
                    let key = format!("string:omb-search-{}", search.own_requests);
                    search.own_requests += 1;
                    cursors.push(cursor);
                    self.pending.insert(
                        key,
                        Pending::Page {
                            own,
                            id: asked_as,
                            tools,
                            pages,
                            cursors,
                        },
                    );
                    return self.forward(&request);
                }
                Some(Err(())) => {
                    return self.catalog_failed(
                        own,
                        asked_as,
                        json!({ "code": -32603, "message": "Invalid tool catalog" }),
                    );
                }
                None => {}
            }
            if let Some(Value::Object(result)) = message.get_mut("result") {
                result.insert("tools".to_owned(), Value::Array(tools));
            }
            match asked_as {
                Some(id) => message.insert("id".to_owned(), id),
                None => message.shift_remove("id"),
            };
            own_load = own;
            request = Some(Pending::List);
        }
        let listed = matches!(request, Some(Pending::List)) && answered;

        if listed
            && let Some(Value::Array(tools)) = message
                .get_mut("result")
                .and_then(|result| result.get_mut("tools"))
        {
            if let Some(observer) = self.observer.as_mut() {
                observer.listed(tools);
            }
            for tool in tools.iter() {
                let Some(tool_name) = tool
                    .as_object()
                    .and_then(|tool| tool.get("name"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                self.output_schemas
                    .insert(tool_name.to_owned(), tool.get("outputSchema").is_some());
                if model_visible(tool) {
                    self.app_only.remove(tool_name);
                } else {
                    self.app_only.insert(tool_name.to_owned());
                }
            }
            tools.retain(model_visible);
        }
        if listed && let Some(scope) = &self.scope {
            let result = message.get_mut("result").and_then(Value::as_object_mut);
            let cursor_ok = result
                .as_ref()
                .is_some_and(|result| result.get("nextCursor").is_none_or(Value::is_string));
            let tools = result
                .and_then(|result| result.get_mut("tools"))
                .and_then(Value::as_array_mut)
                .filter(|tools| {
                    cursor_ok
                        && tools.iter().all(|tool| {
                            tool.as_object()
                                .and_then(|tool| tool.get("name"))
                                .and_then(Value::as_str)
                                .is_some_and(|tool| !tool.trim().is_empty())
                        })
                });
            let Some(tools) = tools else {
                let error = json!({ "code": -32603, "message": "Invalid tool catalog on a restricted connection" });
                return self.catalog_failed(own_load, message.get("id").cloned(), error);
            };
            let directory = self.directory;
            tools.retain(|tool| {
                let tool = tool.get("name").and_then(Value::as_str).unwrap_or("");
                let kept = (directory && is_directory_tool(tool))
                    || allows_tool(scope, name(), tool, None);
                if !kept {
                    withheld.push(tool.to_owned());
                }
                kept
            });
        }
        if listed
            && let Some(search) = self.search.as_mut()
            && let Some(Value::Array(listing)) = message
                .get_mut("result")
                .and_then(|result| result.get_mut("tools"))
        {
            let tools: Vec<Value> = std::mem::take(listing)
                .into_iter()
                .filter(|tool| {
                    tool.as_object()
                        .and_then(|tool| tool.get("name"))
                        .and_then(Value::as_str)
                        .is_some_and(|tool| !tool.trim_matches(is_js_space).is_empty())
                })
                .collect();
            if let Some(path) = &search.record {
                record_tool_list(path, &tools);
            }
            search.searching |= search.always || searches_catalog(&tools);
            let catalog = ToolDirectory::new(tools).withholding(withheld);
            *listing = if search.searching {
                catalog.listed(DirectoryContext {
                    server: name(),
                    title: search.title.as_deref(),
                    instructions: search.instructions.as_deref(),
                })
            } else {
                catalog.tools().to_vec()
            };
            search.catalog = Some(catalog);
        }
        if own_load {
            let waiting = self.search.as_mut().map(|search| {
                search.loading = false;
                std::mem::take(&mut search.waiting)
            });
            for line in waiting.unwrap_or_default() {
                self.client_frame(&line);
            }
            return;
        }
        if listed
            && let Some(profile) = self.schema_profile
            && let Some(Value::Array(tools)) = message
                .get_mut("result")
                .and_then(|result| result.get_mut("tools"))
        {
            *tools = fit_tool_list(std::mem::take(tools), profile, &mut |line| note(&line));
        }
        if listed
            && self.budget > 0
            && let Some(Value::Object(result)) = message.get_mut("result")
        {
            let last_page = !result.contains_key("nextCursor");
            if let Some(Value::Array(tools)) = result.get_mut("tools") {
                tools.retain(|tool| {
                    !(tool.is_object()
                        && tool.get("name").and_then(Value::as_str) == Some(QUERY_TOOL_NAME))
                });
                if last_page {
                    tools.push(query_tool());
                }
            }
        }
        if listed
            && let Some(limit) = self.tool_limit
            && let Some(Value::Object(result)) = message.get_mut("result")
            && result.get("tools").is_some_and(Value::is_array)
            && let Some(Value::Array(mut tools)) = result.shift_remove("tools")
        {
            result.shift_remove("nextCursor");
            if tools.len() > limit {
                note(&format!(
                    "listed {limit} of {} tools to fit the model's tool limit",
                    tools.len()
                ));
                tools.truncate(limit);
            }
            result.insert("tools".into(), Value::Array(tools));
        }
        if listed
            && (self.list_share.is_some() || self.list_record.is_some())
            && let Some(Value::Object(result)) = message.get_mut("result")
            && !result.contains_key("nextCursor")
            && let Some(Value::Array(tools)) = result.get_mut("tools")
            && tools.iter().all(is_tool)
        {
            if let Some(path) = &self.list_record {
                record_tool_list(path, tools);
            }
            if let Some(share) = self.list_share {
                let fitted = fit_tool_list_to_share(tools, share);
                if !fitted.fits {
                    note(&unfit_note(&fitted, share));
                }
                *tools = fitted.tools;
            }
        }
        if answered
            && let Some(Pending::Call { params, .. }) = &request
            && let Some(observer) = &self.observer
            && let Some(result) = message.get("result")
        {
            match observer.returned(params.as_ref(), result) {
                Some(Report::Send(body)) => {
                    let mount = observer.mount.clone();
                    thread::spawn(move || {
                        if let Err(problem) = post_app_report(&mount, &body) {
                            note(&problem);
                        }
                    });
                }
                Some(Report::TooLarge(problem)) => note(&problem),
                None => {}
            }
        }
        if let Some(Pending::Call { tool, trim, .. }) = &request
            && let Some(Value::Object(result)) = message.get_mut("result")
        {
            if self.text_only && answered && without_result_images(result) {
                note(&format!(
                    "replaced an image in {tool}'s result with a note: this model reads text only"
                ));
            }
            if *trim && self.trim_call_result(result, tool) {
                note(&format!("trimmed {tool} to {} chars", self.budget));
            }
        }
        self.out(&stringify(&message));
        if matches!(request, Some(Pending::List)) {
            self.note_tools_listed();
        }
    }
}

enum Event {
    Client(String),
    ClientEnded,
    Upstream(String),
    UpstreamEnded,
    Exited(i32),
    Signalled,
}

fn read_lines(
    input: impl Read + Send + 'static,
    events: Sender<Event>,
    line: fn(String) -> Event,
    ended: Event,
) {
    thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, input);
        let mut buffer = Vec::new();
        while reader
            .read_until(b'\n', &mut buffer)
            .is_ok_and(|read| read > 0)
        {
            if buffer.last() == Some(&b'\n') {
                buffer.pop();
            }
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
            let text = String::from_utf8(std::mem::take(&mut buffer))
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
            if events.send(line(text)).is_err() {
                return;
            }
        }
        let _ = events.send(ended);
    });
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

fn deliver(gate: &mut Gate, front: &mut ListFront, outs: Vec<Out>) {
    for out in outs {
        match out {
            Out::Client(line) => {
                let mut stdout = std::io::stdout().lock();
                if stdout
                    .write_all(line.as_bytes())
                    .and_then(|()| stdout.write_all(b"\n"))
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    drop(stdout);
                    leave(0);
                }
            }
            Out::Server(line) => gate.client_frame(&line),
            Out::Listed => gate.note_tools_listed(),
        }
        drain(gate, front);
    }
}

fn drain(gate: &mut Gate, front: &mut ListFront) {
    for line in std::mem::take(&mut gate.outbox) {
        let outs = front.from_server(&line, now_ms());
        deliver(gate, front, outs);
    }
}

fn upstream_gone(gate: &mut Gate, front: &mut ListFront, code: i32) -> ! {
    let outs = front.ended();
    deliver(gate, front, outs);
    leave(code)
}

fn run(mut gate: Gate, mut front: ListFront, events: Receiver<Event>) -> ! {
    let mut shutdown: Option<Instant> = None;
    let mut exited: Option<i32> = None;
    let mut upstream_ended = false;
    loop {
        let give_up = front
            .next_deadline()
            .map(|at| Instant::now() + Duration::from_millis(at.saturating_sub(now_ms())));
        let wake = match (shutdown, give_up) {
            (Some(shutdown), Some(give_up)) => Some(shutdown.min(give_up)),
            (shutdown, give_up) => shutdown.or(give_up),
        };
        let event = match wake {
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => events.recv_timeout(at.saturating_duration_since(Instant::now())),
        };
        match event {
            Ok(Event::Client(line)) => {
                let outs = front.from_client(&line, now_ms());
                deliver(&mut gate, &mut front, outs);
            }
            Ok(Event::Upstream(line)) => {
                gate.upstream_frame(&line);
                drain(&mut gate, &mut front);
            }
            Ok(Event::ClientEnded) => {
                gate.upstream = None;
                capture_tree();
                shutdown = Some(shutdown.map_or(Instant::now() + END_OF_INPUT_GRACE, |at| {
                    at.min(Instant::now() + END_OF_INPUT_GRACE)
                }));
            }
            Ok(Event::UpstreamEnded) => {
                upstream_ended = true;
                if let Some(code) = exited {
                    upstream_gone(&mut gate, &mut front, code);
                }
            }
            Ok(Event::Exited(code)) => {
                if upstream_ended {
                    upstream_gone(&mut gate, &mut front, code);
                }
                exited = Some(code);
                shutdown = Some(Instant::now() + LAST_FRAMES_GRACE);
            }
            Ok(Event::Signalled) => leave(0),
            Err(RecvTimeoutError::Timeout) => {
                if shutdown.is_some_and(|at| at <= Instant::now()) {
                    match exited {
                        Some(code) => upstream_gone(&mut gate, &mut front, code),
                        None => leave(0),
                    }
                }
                let outs = front.tick(now_ms());
                deliver(&mut gate, &mut front, outs);
            }
            Err(RecvTimeoutError::Disconnected) => leave(exited.unwrap_or(0)),
        }
    }
}

fn spawn_command(
    spec: CommandSpec,
    gate_env: &HashMap<String, String>,
    events: &Sender<Event>,
) -> Option<Sink> {
    let (command, args) = resolve_spawn(&spec.command, spec.args);
    let mut upstream = Command::new(&command);
    upstream
        .args(args)
        .envs(spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("OMB_GATE_") {
            upstream.env_remove(key);
        }
    }
    for key in gate_env
        .keys()
        .filter(|key| key.starts_with("OMB_GATE_"))
        .map(String::as_str)
        .chain(UPSTREAM_HIDDEN)
    {
        upstream.env_remove(key);
    }
    let mut child = match upstream.spawn() {
        Ok(child) => child,
        Err(error) => fail(&format!("could not start {command}: {error}")),
    };
    CHILD_PID.store(child.id() as i32, Ordering::SeqCst);
    let stdin = child.stdin.take();
    if let Some(stdout) = child.stdout.take() {
        read_lines(
            stdout,
            events.clone(),
            Event::Upstream,
            Event::UpstreamEnded,
        );
    }
    let exits = events.clone();
    thread::spawn(move || {
        let code = child
            .wait()
            .ok()
            .and_then(|status| status.code())
            .unwrap_or(1);
        CHILD_DONE.store(true, Ordering::SeqCst);
        let _ = exits.send(Event::Exited(code));
    });
    stdin.map(Sink::Child)
}

fn main() {
    if std::env::args().skip(1).eq(["phone"]) {
        omb_gate::phone::run();
    }
    if std::env::args().skip(1).eq(["dweb"]) {
        omb_gate::dweb::run();
    }
    let gate = thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(start)
        .unwrap_or_else(|error| fail(&format!("could not start: {error}")));
    let _ = gate.join();
    exit(1);
}

fn start() {
    let gate_env = gate_environment();
    let _ = NAME.set(
        gate_env
            .get("OMB_GATE_NAME")
            .filter(|name| !name.is_empty())
            .cloned()
            .unwrap_or_else(|| "mcp".into()),
    );
    let scope = gate_env.get("OMB_GATE_TOOL_SCOPE").map(|raw| {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            fail("invalid tool selection JSON")
        };
        let Some(scope) = parse_tool_scope(&value) else {
            fail("invalid tool selection; check the bot's Access settings")
        };
        if !is_server_name(name()) {
            fail("invalid MCP server identity for tool selection");
        }
        scope
    });
    let guardrails_file = gate_env.get("OMB_GATE_GUARDRAILS_FILE").cloned();
    if let Some(path) = &guardrails_file {
        if !is_server_name(name()) {
            fail("invalid MCP server identity for tool guardrails");
        }
        if let Err(error) = read_policy_file(path) {
            fail(&format!("invalid tool guardrails policy: {error}"));
        }
    }
    let observer = gate_env.get("OMB_GATE_APPS").map(|raw| {
        match parse_app_mount(raw) {
            Ok(mount) => AppObserver::new(mount),
            Err(MountError::Invalid) => fail("invalid MCP apps configuration"),
            Err(MountError::Https) => fail(
                "an https harness URL in OMB_GATE_APPS is not supported; the app serves its harness on http://127.0.0.1",
            ),
        }
    });
    let spec = upstream_spec(gate_env.get("OMB_GATE_UPSTREAM"));
    let spill_dir = gate_env
        .get("OMB_GATE_SPILL_DIR")
        .cloned()
        .unwrap_or_default();
    if !spill_dir.is_empty() {
        sweep_spill(&spill_dir);
    }

    let secrets = {
        let mut env: HashMap<String, String> = std::env::vars_os()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        match &spec {
            Upstream::Command(command) => env.extend(command.env.iter().cloned()),
            Upstream::Remote(remote) => env.extend(remote.headers.iter().cloned()),
        }
        if let Some(upstream) = gate_env.get("OMB_GATE_UPSTREAM") {
            env.insert("OMB_GATE_UPSTREAM".into(), upstream.clone());
        }
        secret_values(
            env.iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )
    };
    let wait_ms = Some(js_number(
        std::env::var("OMB_MCP_LIST_WAIT_MS").ok().as_ref(),
    ))
    .filter(|wait| wait.is_finite() && *wait > 0.0)
    .unwrap_or(DEFAULT_WAIT_MS);
    let front = ListFront::new(
        std::env::var_os("OMB_MCP_LIST_CACHE")
            .filter(|file| !file.is_empty() && observer.is_none())
            .map(Into::into),
        "This tool server",
        secrets,
        wait_ms,
        now_ms(),
    );

    let bridge = remote_bridge::Options {
        offers_apps: observer
            .as_ref()
            .is_some_and(|observer| observer.mount.extension),
        call_deadline: gate_env
            .get("OMB_GATE_SEARCH")
            .filter(|mode| matches!(mode.as_str(), "always" | "auto"))
            .map(|_| Duration::from_secs(120)),
    };
    let (events, received) = channel();
    let sink = match spec {
        Upstream::Command(spec) => spawn_command(spec, &gate_env, &events),
        Upstream::Remote(spec) => {
            let (frames, framed) = channel();
            let (lines, ended) = (events.clone(), events.clone());
            spawn_roomy(move || {
                remote_bridge::serve(
                    *spec,
                    &|name| std::env::var(name).ok(),
                    framed,
                    bridge,
                    move |line| {
                        let _ = lines.send(Event::Upstream(line));
                    },
                    |line| note(&line),
                );
                let _ = ended.send(Event::UpstreamEnded);
                let _ = ended.send(Event::Exited(0));
            });
            Some(Sink::Remote(frames))
        }
    };
    read_lines(
        std::io::stdin(),
        events.clone(),
        Event::Client,
        Event::ClientEnded,
    );
    match signal_hook::iterator::Signals::new([libc::SIGTERM, libc::SIGINT]) {
        Ok(mut signals) => {
            thread::spawn(move || {
                if signals.forever().next().is_some() {
                    let _ = events.send(Event::Signalled);
                }
            });
        }
        Err(error) => fail(&format!("could not watch for signals: {error}")),
    }

    let search = gate_env
        .get("OMB_GATE_SEARCH")
        .filter(|mode| matches!(mode.as_str(), "always" | "auto"))
        .map(|mode| Search {
            always: mode == "always",
            record: gate_env
                .get("OMB_GATE_RECORD")
                .filter(|path| !path.is_empty())
                .cloned(),
            catalog: None,
            searching: false,
            own_requests: 0,
            loading: false,
            waiting: Vec::new(),
            title: None,
            instructions: None,
        });
    run(
        Gate {
            budget: normalize_result_budget(js_number(gate_env.get("OMB_GATE_BUDGET"))),
            spill_dir,
            spill_hint: gate_env
                .get("OMB_GATE_SPILL_HINT")
                .is_some_and(|hint| hint == "1"),
            directory: search.is_some()
                || gate_env
                    .get("OMB_GATE_DIRECTORY")
                    .is_some_and(|directory| directory == "1"),
            search,
            text_only: std::env::var("OMB_MCP_TEXT_ONLY").is_ok_and(|value| value == "1"),
            schema_profile: std::env::var("OMB_TOOL_SCHEMA_PROFILE")
                .ok()
                .and_then(|id| schema_profile(&id)),
            tool_limit: std::env::var("OMB_TOOL_LIMIT")
                .ok()
                .filter(|limit| {
                    (1..=5).contains(&limit.len()) && limit.bytes().all(|b| b.is_ascii_digit())
                })
                .and_then(|limit| limit.parse().ok()),
            list_share: std::env::var("OMB_TOOL_LIST_SHARE")
                .ok()
                .filter(|share| {
                    (1..=9).contains(&share.len()) && share.bytes().all(|b| b.is_ascii_digit())
                })
                .and_then(|share| share.parse().ok()),
            list_record: std::env::var("OMB_TOOL_LIST_RECORD")
                .ok()
                .filter(|path| !path.is_empty()),
            clock_dir: std::env::var("OMB_MCP_CLOCK_DIR")
                .ok()
                .filter(|dir| !dir.is_empty()),
            scope,
            guardrails_file,
            store: ResultStore::default(),
            spilled: 0,
            pending: HashMap::new(),
            app_only: HashSet::new(),
            observer,
            output_schemas: HashMap::new(),
            upstream: sink,
            outbox: Vec::new(),
        },
        front,
        received,
    )
}
