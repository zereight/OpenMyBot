//! One `pi --mode rpc` process for one turn (server/drivers/pi.ts, pi-launch.ts and pi-session.ts).

use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::agents;
use crate::limits::Limits;
use crate::messages::Error;
use crate::{programs, stored};

/// What a server's child is given of its own environment. Security: an allow-list, so no key in the server's
/// environment reaches pi's shell.
const PASSED: [&str; 9] = [
    "HOME", "PATH", "TMPDIR", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TZ",
];
const LINE_MAX: u64 = 64 * 1024 * 1024;

pub struct Launch {
    pub cli: String,
    pub environment: Vec<(String, String)>,
    pub agent_dir: Option<PathBuf>,
    pub session_dir: PathBuf,
    pub resume: Option<PathBuf>,
    pub provider: String,
    pub model: String,
    pub thinking: Option<&'static str>,
    pub system: String,
    pub cwd: PathBuf,
    /// The folder is this server's to make.
    pub own_folder: bool,
    pub extension: PathBuf,
    pub limits: Limits,
    /// Where the app's own tools are answered for this turn, and the secret that says it is this one; no port, no tools.
    pub agents: (u16, String),
    /// The built-in browser's tools are answered there too.
    pub browser: bool,
    /// The MCP servers the owner added.
    pub servers: Map<String, Value>,
}

const STEER_WAIT: Duration = Duration::from_secs(20);

pub struct Pi {
    child: Child,
    steering: Steering,
    stdout: BufReader<ChildStdout>,
    private: PathBuf,
    started: Instant,
    window: Option<u64>,
}

/// Puts a message into the run while it goes on (`steer` in server/drivers/pi.ts).
#[derive(Clone)]
pub struct Steering(Arc<Line>);

struct Line {
    stdin: Mutex<ChildStdin>,
    /// The messages put to this run and who waits to hear that pi took each; none before pi accepted the prompt, when
    /// a message would start a run of its own, and none once the run is over.
    asked: Mutex<Option<Vec<Option<Sender<bool>>>>>,
}

#[derive(Debug, PartialEq)]
pub enum Steered {
    Taken,
    Refused,
    /// Pi did not say: the words may be in the run, so they are never sent again.
    Unknown,
}

impl Steering {
    fn write(&self, frame: &Value) -> Result<(), String> {
        let mut stdin = self.0.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        writeln!(stdin, "{frame}").map_err(|_| "pi stdin closed".to_owned())
    }

    /// Tells pi what the owner answered to the request; `None` closes it unanswered.
    pub fn answer(&self, request: &str, answer: Option<(&str, Value)>) -> Result<(), String> {
        let (name, value) = answer.unwrap_or(("cancelled", true.into()));
        let mut frame = json!({ "type": "extension_ui_response", "id": request });
        frame[name] = value;
        self.write(&frame)
    }

    fn asked(&self) -> MutexGuard<'_, Option<Vec<Option<Sender<bool>>>>> {
        self.0.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn send(&self, text: &str) -> Steered {
        let (tell, told) = channel();
        let at = {
            let mut asked = self.asked();
            let Some(asked) = asked.as_mut() else {
                return Steered::Refused;
            };
            asked.push(Some(tell));
            asked.len() - 1
        };
        let frame = json!({ "type": "steer", "id": format!("steer:{at}"), "message": text });
        if self.write(&frame).is_err() {
            return Steered::Refused;
        }
        match told.recv_timeout(STEER_WAIT) {
            Ok(true) => Steered::Taken,
            // Nobody left to tell: the run ended without taking it.
            Ok(false) | Err(RecvTimeoutError::Disconnected) => Steered::Refused,
            Err(RecvTimeoutError::Timeout) => Steered::Unknown,
        }
    }

    fn open(&self) {
        self.asked().get_or_insert_default();
    }

    fn answered(&self, frame: &Value) {
        let id = frame["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("steer:"));
        let at = id.and_then(|at| at.parse::<usize>().ok());
        let mut asked = self.asked();
        let waiting = at.and_then(|at| asked.as_mut()?.get_mut(at)?.take());
        if let Some(waiting) = waiting {
            let _ = waiting.send(frame["success"] == true);
        }
    }

    /// Whether the run may end here. With a message put to it, only pi knows that nothing is left to do.
    fn may_end(&self) -> bool {
        let mut asked = self.asked();
        let none = asked.as_ref().is_none_or(Vec::is_empty);
        if none {
            *asked = None;
        }
        none
    }

    fn close(&self) {
        *self.asked() = None;
    }
}

pub enum Said<'a> {
    Text(&'a str),
    Thinking,
    Drafting {
        call: &'a str,
        name: &'a str,
    },
    Drafted(&'a str),
    ToolStarted {
        call: &'a str,
        name: &'a str,
        args: Option<&'a Value>,
    },
    /// What the call has given so far, all of it.
    ToolOutput {
        call: &'a str,
        result: &'a Value,
    },
    ToolEnded {
        call: &'a str,
        ok: bool,
        result: Option<&'a Value>,
    },
    Summarizing(bool),
    Retrying {
        attempt: u64,
        delay: u64,
        why: &'a str,
    },
    /// Pi waits until it is told an answer to `request` (`Steering::answer`).
    Asked {
        request: &'a str,
        frame: &'a Value,
    },
}

#[derive(Debug, Default, PartialEq)]
pub struct Usage {
    /// Everything the model read, `cached` included.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    /// What Pi makes of its price list; none for a model it has no price of.
    pub cost: Option<f64>,
    /// What the last model call read and wrote, as Pi counts it; none once Pi summarized the session after it.
    pub context: Option<u64>,
    pub window: Option<u64>,
}

impl Usage {
    fn add(&mut self, spent: &Value) {
        let count = |name: &str| spent[name].as_u64().unwrap_or(0);
        let cached = count("cacheRead");
        let read = count("input") + cached + count("cacheWrite");
        self.input += read;
        self.cached += cached;
        self.output += count("output");
        if let Some(cost) = spent["cost"]["total"].as_f64().filter(|cost| *cost > 0.0) {
            self.cost = Some(self.cost.unwrap_or(0.0) + cost);
        }
        if read > 0 {
            self.context = Some(read + count("output"));
        }
    }

    pub fn merge(&mut self, other: Usage) {
        self.input += other.input;
        self.cached += other.cached;
        self.output += other.output;
        self.cost = match (self.cost, other.cost) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        if other.context.is_some() {
            self.context = other.context;
        }
        if other.window.is_some() {
            self.window = other.window;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn session_dir(data: &Path, instance: &str, bot: &str, thread: &str) -> PathBuf {
    let key = json!([instance, bot, thread]).to_string();
    data.join("pi-sessions/local").join(digest(&key))
}

pub fn private_dir(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

pub fn agent_dir(
    data: &Path,
    instance: &str,
    environment: &[(String, String)],
) -> Result<Option<PathBuf>, String> {
    let own = data
        .join("providers/pi-own")
        .join(digest(instance))
        .join("agent");
    let given = |name: &str| {
        let set = environment.iter().find(|(key, _)| key == name);
        set.map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
    };
    let person = given("PI_CODING_AGENT_DIR").map(PathBuf::from);
    let person = person.or_else(|| Some(PathBuf::from(given("HOME")?).join(".pi/agent")));
    match person {
        Some(person) if person.exists() => {
            let _one = AGENT_DIR.lock().unwrap_or_else(PoisonError::into_inner);
            if !own.is_dir() {
                own_agent_dir(&person, &own).map_err(|error| {
                    format!("Pi's own folder for the bots could not be made: {error}")
                })?;
            } else if let Err(error) = follow(&person, &own) {
                eprintln!("omb-server: Pi's own folder could not follow the person's: {error}");
            }
            Ok(Some(own))
        }
        _ if own.is_dir() => Ok(Some(own)),
        _ => Ok(None),
    }
}

static AGENT_DIR: Mutex<()> = Mutex::new(());

/// What of the person's settings.json chooses a model and how Pi reaches it.
const SETTINGS_KEPT: [&str; 9] = [
    "defaultProvider",
    "defaultModel",
    "defaultThinkingLevel",
    "transport",
    "retry",
    "httpProxy",
    "httpIdleTimeoutMs",
    "websocketConnectTimeoutMs",
    "shellPath",
];

/// Security: a bot's Pi gets the person's sign-in, providers and model settings, and none of their extensions, skills,
/// instructions, MCP servers or project trust. The sign-in is linked even before there is one, so one made later counts.
fn own_agent_dir(person: &Path, own: &Path) -> Result<(), Error> {
    let person = std::path::absolute(person)?;
    let draft = own.with_file_name(format!("agent.{}.tmp", uuid()));
    private_dir(&draft)?;
    let made = (|| {
        symlink(person.join("auth.json"), draft.join("auth.json"))?;
        if person.join("bin").is_dir() {
            symlink(person.join("bin"), draft.join("bin"))?;
        }
        follow(&person, &draft)?;
        fs::rename(&draft, own)?;
        Ok(())
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(&draft);
    }
    made
}

/// Copies the person's models.json and model settings when they changed since the last copy. What Pi or the Node server
/// added to the copies meanwhile stays until then (`seeded` in server/drivers/pi-agent-dir.ts).
fn follow(person: &Path, own: &Path) -> Result<(), Error> {
    let read = |name: &str| fs::read_to_string(person.join(name)).ok();
    let settings = read("settings.json").and_then(|text| {
        let settings: Map<String, Value> = serde_json::from_str(&text).ok()?;
        let kept = SETTINGS_KEPT.iter();
        let kept = kept.filter_map(|name| Some((*name, settings.get(*name)?)));
        let kept: Value = kept
            .map(|(name, value)| (name.to_owned(), value.clone()))
            .collect();
        Some(format!("{kept:#}\n"))
    });
    for (name, text) in [
        ("models.json", read("models.json")),
        ("settings.json", settings),
    ] {
        let mark = format!(".{name}.from");
        let hash = text.as_ref().map(digest);
        if fs::read_to_string(own.join(&mark)).ok() == hash {
            continue;
        }
        if let (Some(text), Some(hash)) = (text, hash) {
            stored::write(own, name, &text)?;
            stored::write(own, &mark, &hash)?;
        } else {
            let _ = fs::remove_file(own.join(name));
            let _ = fs::remove_file(own.join(mark));
        }
    }
    Ok(())
}

/// Pi with a bot's environment and nothing of the server's.
pub fn command(cli: &str, environment: &[(String, String)], agent_dir: Option<&Path>) -> Command {
    let passed = PASSED
        .iter()
        .filter_map(|name| Some((*name, std::env::var_os(name)?)));
    let mut command = Command::new(cli);
    command
        .env_clear()
        .envs(passed)
        .envs(environment.iter().map(|(name, value)| (name, value)));
    if !environment.iter().any(|(name, _)| name == "PATH") {
        command.env("PATH", programs::path());
    }
    if let Some(dir) = agent_dir {
        command.env("PI_CODING_AGENT_DIR", dir);
    }
    command
}

impl Launch {
    pub fn spawn(&self) -> Result<Pi, String> {
        let failed = |error: std::io::Error| format!("pi could not be started: {error}");
        private_dir(&self.session_dir).map_err(failed)?;
        if self.own_folder {
            private_dir(&self.cwd).map_err(failed)?;
        } else if !self.cwd.is_dir() {
            return Err(format!(
                "This chat's working folder no longer exists: {}. Choose another folder in the bot's settings, or create it again.",
                self.cwd.display()
            ));
        }
        let private =
            std::env::temp_dir().join(format!("omb-pi-{}", &digest(unique().to_string())[..16]));
        private_dir(&private).map_err(failed)?;
        let system = private.join("system.md");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&system)
            .and_then(|mut file| file.write_all(self.system.as_bytes()))
            .map_err(failed)?;
        let mut config = self.limits.config.clone();
        let receipt = self
            .limits
            .receipt
            .is_some()
            .then(|| private.join("scope-ready.json"));
        if let Some(receipt) = &receipt {
            config.insert("scopeReadyPath".into(), receipt.to_string_lossy().into());
        }
        config.insert(
            "mcpPidsPath".into(),
            private.join("mcp-pids.json").to_string_lossy().into(),
        );
        let (port, token) = &self.agents;
        if *port > 0 {
            let program = std::env::current_exe().map_err(failed)?;
            let server = |name: &str| {
                json!({
                    "command": program,
                    "args": [name],
                    "env": { agents::PORT: port.to_string(), agents::TOKEN: token },
                })
            };
            let mut servers = Value::from(self.servers.clone());
            servers["agents"] = server("agents");
            if self.browser {
                servers["browser"] = server("browser");
            }
            config.insert("mcpServers".into(), servers);
        }
        let servers = private.join("mcp.json");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&servers)
            .and_then(|mut file| file.write_all(Value::from(config).to_string().as_bytes()))
            .map_err(failed)?;
        let bash_env = private.join("bash-env.sh");
        let pgids_file = private.join("bash-pgids.log");
        let quoted_log = pgids_file.to_string_lossy().replace('\'', "'\\''");
        let hook = format!(
            "unset BASH_ENV\n_omb_p=$(/bin/ps -o pgid= -p $$ 2>/dev/null)\n[ -n \"$_omb_p\" ] && printf '%s\\n' \"$_omb_p\" >> '{quoted_log}' 2>/dev/null\nunset _omb_p\n:\n"
        );
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&bash_env)
            .and_then(|mut file| file.write_all(hook.as_bytes()))
            .map_err(failed)?;
        let mut command = command(&self.cli, &self.environment, self.agent_dir.as_deref());
        command
            .args(["--mode", "rpc", "--session-dir"])
            .arg(&self.session_dir);
        if let Some(session) = &self.resume {
            command.arg("--session").arg(session);
        }
        command
            .args(["--provider", &self.provider, "--model", &self.model])
            .args(self.thinking.iter().flat_map(|level| ["--thinking", level]))
            .args(&self.limits.args)
            .arg("-e")
            .arg(&self.extension)
            .arg("--append-system-prompt")
            .arg(&system)
            .current_dir(&self.cwd)
            .env("OMB_MCP_CONFIG", &servers);
        if !self.environment.iter().any(|(name, _)| name == "BASH_ENV") {
            command.env("BASH_ENV", &bash_env);
        }
        let errors = File::create(private.join("stderr.log")).map_err(failed)?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(errors)
            .process_group(0)
            .spawn()
            .map_err(failed)?;
        Ok(Pi {
            steering: Steering(Arc::new(Line {
                stdin: Mutex::new(child.stdin.take().expect("stdin was piped")),
                asked: Mutex::new(None),
            })),
            stdout: BufReader::new(child.stdout.take().expect("stdout was piped")),
            child,
            private,
            started: Instant::now(),
            window: None,
        })
    }
}

/// Signals a process and everything it started. Only for a child not yet waited for, whose id is still its own.
pub fn signal_group(pid: u32, signal: i32) {
    // SAFETY: kill(2) takes no pointers; a group that is already gone answers ESRCH.
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

fn unique() -> u128 {
    let mut bytes = [0_u8; 16];
    // SAFETY: getentropy(2) fills exactly the buffer it is given, which is under its 256-byte limit.
    let filled = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) };
    assert_eq!(filled, 0, "the system gives random bytes");
    u128::from_le_bytes(bytes)
}

/// A random (version 4) UUID, as `randomUUID` spells one.
pub fn uuid() -> String {
    let random = unique() & !(0xf000_u128 << 64) & !(0xc000_u128 << 48);
    let text = format!(
        "{:032x}",
        random | (0x4000_u128 << 64) | (0x8000_u128 << 48)
    );
    format!(
        "{}-{}-{}-{}-{}",
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..]
    )
}

impl Pi {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn mcp_pids(&self) -> Vec<u32> {
        let Ok(raw) = fs::read_to_string(self.private.join("mcp-pids.json")) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<u32>>(&raw).unwrap_or_default()
    }

    pub fn tracked_pgids(&self) -> Vec<u32> {
        let Ok(raw) = fs::read_to_string(self.private.join("bash-pgids.log")) else {
            return Vec::new();
        };
        let mut seen = Vec::new();
        for line in raw.lines() {
            if let Ok(pgid) = line.trim().parse::<u32>()
                && pgid > 1
                && !seen.contains(&pgid)
            {
                seen.push(pgid);
            }
        }
        seen
    }

    pub fn started_at(&self) -> Instant {
        self.started
    }

    fn send(&mut self, frame: &Value) -> Result<(), String> {
        self.steering.write(frame)
    }

    pub fn steering(&self) -> Steering {
        self.steering.clone()
    }

    fn next(&mut self) -> Result<Value, String> {
        loop {
            let mut line = Vec::new();
            let read = (&mut self.stdout)
                .take(LINE_MAX)
                .read_until(b'\n', &mut line)
                .map_err(|error| format!("pi stopped answering: {error}"))?;
            if read == 0 {
                return Err(self.ended());
            }
            if let Ok(frame) = serde_json::from_slice::<Value>(&line)
                && frame.is_object()
            {
                return Ok(frame);
            }
        }
    }

    fn ended(&self) -> String {
        let errors = fs::read_to_string(self.private.join("stderr.log")).unwrap_or_default();
        match errors.lines().find_map(|line| line.strip_prefix("Error: ")) {
            Some(said) => format!(
                "pi exited before replying: {}",
                said.chars().take(300).collect::<String>()
            ),
            None => "pi process exited before replying".into(),
        }
    }

    /// Whether the extension wrote that it applies the limits it was given. Ask once pi has answered `open`.
    pub fn limited(&self, launch: &Launch) -> Result<(), String> {
        let Some(asked) = &launch.limits.receipt else {
            return Ok(());
        };
        let written = fs::read(self.private.join("scope-ready.json")).ok();
        let written = written.and_then(|json| serde_json::from_slice::<Value>(&json).ok());
        match written {
            Some(receipt) if receipt["ok"] == true && receipt["toolScope"] == *asked => Ok(()),
            _ => Err("Pi tool selection enforcement is unavailable. Update Pi and check the OpenMyBot extension before retrying.".into()),
        }
    }

    /// Has pi replace what its session holds with a summary.
    pub fn compact(&mut self) -> Result<(), String> {
        self.send(&json!({ "id": "compact", "type": "compact" }))?;
        loop {
            let frame = self.next()?;
            if frame["type"] == "response" && frame["command"] == "compact" {
                let why = frame["error"].as_str().unwrap_or("it did not say why");
                return match frame["success"] == true {
                    true => Ok(()),
                    false => Err(why.to_owned()),
                };
            }
        }
    }

    /// The session pi opened, once it says it runs the model it was asked for.
    pub fn open(&mut self, launch: &Launch) -> Result<String, String> {
        self.send(&json!({ "id": "get_state", "type": "get_state" }))?;
        loop {
            let frame = self.next()?;
            if frame["type"] != "response" || frame["command"] != "get_state" {
                continue;
            }
            let model = &frame["data"]["model"];
            if model["provider"] != launch.provider.as_str() || model["id"] != launch.model.as_str()
            {
                return Err("Pi did not confirm the selected model".into());
            }
            self.window = model["contextWindow"].as_u64().filter(|size| *size > 0);
            return frame["data"]["sessionFile"]
                .as_str()
                .map(str::to_owned)
                .ok_or("pi named no session file".into());
        }
    }

    /// Sends the person's words and reads until the run is over, giving each piece of the answer and each tool call
    /// to `said`, whose error ends the run.
    pub fn prompt(
        &mut self,
        text: &str,
        pictures: &[Value],
        said: impl FnMut(Said<'_>) -> Result<(), String>,
    ) -> Result<Usage, String> {
        let done = self.run(text, pictures, said);
        self.steering.close();
        done
    }

    fn run(
        &mut self,
        text: &str,
        pictures: &[Value],
        mut said: impl FnMut(Said<'_>) -> Result<(), String>,
    ) -> Result<Usage, String> {
        let mut asked = json!({ "type": "prompt", "message": text });
        if !pictures.is_empty() {
            asked["images"] = pictures.into();
        }
        self.send(&asked)?;
        let mut usage = Usage {
            window: self.window,
            ..Usage::default()
        };
        let mut failure = None;
        loop {
            let frame = self.next()?;
            match frame["type"].as_str().unwrap_or_default() {
                "response" if frame["command"] == "prompt" && frame["success"] == false => {
                    return Err("pi refused the prompt".into());
                }
                "response" if frame["command"] == "prompt" => self.steering.open(),
                "response" if frame["command"] == "steer" => self.steering.answered(&frame),
                "prompt_result" if frame["agentInvoked"] == false => {
                    let why = frame["error"]["message"].as_str();
                    return Err(why.unwrap_or("pi did not start the turn").to_owned());
                }
                "message_update" => {
                    let event = &frame["assistantMessageEvent"];
                    let delta = event["delta"].as_str().unwrap_or_default();
                    match event["type"].as_str().unwrap_or_default() {
                        "text_delta" => said(Said::Text(delta))?,
                        "thinking_start" => said(Said::Thinking)?,
                        "toolcall_start" => said(Said::Drafting {
                            call: event["id"].as_str().unwrap_or_default(),
                            name: event["toolName"].as_str().unwrap_or_default(),
                        })?,
                        "toolcall_delta" => said(Said::Drafted(delta))?,
                        _ => {}
                    }
                }
                "tool_execution_start" => said(Said::ToolStarted {
                    call: frame["toolCallId"].as_str().unwrap_or_default(),
                    name: frame["toolName"].as_str().unwrap_or("tool"),
                    args: frame.get("args"),
                })?,
                "tool_execution_update" => said(Said::ToolOutput {
                    call: frame["toolCallId"].as_str().unwrap_or_default(),
                    result: &frame["partialResult"],
                })?,
                "compaction_start" => said(Said::Summarizing(true))?,
                "compaction_end" => {
                    if frame["result"].is_object() {
                        usage.context = None;
                    }
                    said(Said::Summarizing(false))?;
                }
                "auto_retry_start" => said(Said::Retrying {
                    attempt: frame["attempt"].as_u64().unwrap_or(1),
                    delay: frame["delayMs"].as_u64().unwrap_or(0),
                    why: frame["errorMessage"].as_str().unwrap_or_default(),
                })?,
                "tool_execution_end" => said(Said::ToolEnded {
                    call: frame["toolCallId"].as_str().unwrap_or_default(),
                    ok: !frame["isError"].as_bool().unwrap_or(false),
                    result: frame.get("result"),
                })?,
                "turn_end" => {
                    let message = &frame["message"];
                    let spent = match &message["usage"] {
                        Value::Null => &frame["usage"],
                        spent => spent,
                    };
                    usage.add(spent);
                    failure = matches!(message["stopReason"].as_str(), Some("error" | "failed"))
                        .then(|| {
                            let why = message["errorMessage"].as_str().unwrap_or("pi turn failed");
                            why.chars().take(2_000).collect::<String>()
                        });
                }
                "extension_ui_request"
                    if matches!(
                        frame["method"].as_str(),
                        Some("select" | "confirm" | "input")
                    ) =>
                {
                    said(Said::Asked {
                        request: frame["id"].as_str().unwrap_or_default(),
                        frame: &frame,
                    })?;
                }
                "agent_end" if frame["isTerminal"] == true && self.steering.may_end() => {
                    break;
                }
                "agent_settled" => break,
                _ => {}
            }
        }
        failure.map_or(Ok(usage), Err)
    }

    /// Ends the whole tree and removes the private files.
    pub fn close(mut self) {
        signal_group(self.child.id(), libc::SIGKILL);
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.private);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uuid_is_version_4() {
        let id = uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!("89ab".contains(&id[19..20]), "{id}");
        assert_ne!(id, uuid());
    }

    #[test]
    fn a_turn_counts_what_was_read_again_and_what_it_cost() {
        let mut usage = Usage::default();
        for (input, read, write, cost) in [(2, 0, 100, 0.5), (3, 100, 10, 0.25)] {
            usage.add(&serde_json::json!({
                "input": input, "output": 7, "cacheRead": read, "cacheWrite": write,
                "cost": { "total": cost },
            }));
        }
        let read = Usage {
            input: 215,
            cached: 100,
            output: 14,
            cost: Some(0.75),
            context: Some(120),
            window: None,
        };
        assert_eq!(usage, read);
        usage.add(&serde_json::json!({ "input": 0, "output": 0, "cost": { "total": 0 } }));
        assert_eq!(usage, read, "a call that failed changes nothing");

        let mut merged = Usage {
            input: 100,
            cached: 50,
            output: 20,
            cost: Some(0.1),
            context: Some(120),
            window: Some(200_000),
        };
        merged.merge(Usage {
            input: 80,
            cached: 40,
            output: 10,
            cost: Some(0.05),
            context: Some(150),
            window: Some(200_000),
        });
        assert_eq!(merged.input, 180);
        assert_eq!(merged.cached, 90);
        assert_eq!(merged.output, 30);
        assert!((merged.cost.unwrap() - 0.15).abs() < 1e-9);
        assert_eq!(merged.context, Some(150));
        assert_eq!(merged.window, Some(200_000));
    }

    fn scripted(root: &Path, script: &str, environment: Vec<(String, String)>) -> Launch {
        let cli = root.join("cli");
        fs::write(&cli, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        Launch {
            cli: cli.display().to_string(),
            environment,
            agent_dir: None,
            session_dir: root.join("sessions"),
            resume: None,
            provider: "p".into(),
            model: "m".into(),
            thinking: None,
            system: String::new(),
            cwd: root.join("work"),
            own_folder: true,
            extension: root.join("extension.ts"),
            limits: crate::limits::of(root, &serde_json::json!({})).unwrap(),
            agents: (0, String::new()),
            browser: false,
            servers: Map::new(),
        }
    }

    #[test]
    fn a_run_goes_on_until_pi_has_summarized_after_the_answer() {
        let root = std::env::temp_dir().join(format!("omb-settled-{}", uuid()));
        private_dir(&root).unwrap();
        let frames = [
            json!({ "type": "response", "command": "prompt", "success": true }),
            json!({ "type": "turn_end", "message": { "usage": { "input": 90, "output": 10 } } }),
            json!({ "type": "agent_end", "willRetry": false }),
            json!({ "type": "compaction_start" }),
            json!({ "type": "compaction_end", "result": { "tokensBefore": 100 } }),
            json!({ "type": "agent_settled" }),
        ];
        let frames = frames.map(|frame| frame.to_string()).join("\n");
        let script = format!("read -r asked\ncat <<'END'\n{frames}\nEND\n");
        let mut pi = scripted(&root, &script, Vec::new()).spawn().unwrap();
        let mut summarizing = Vec::new();
        let usage = pi.prompt("hi", &[], |said| {
            if let Said::Summarizing(on) = said {
                summarizing.push(on);
            }
            Ok(())
        });
        pi.close();
        let usage = usage.unwrap();
        assert_eq!(summarizing, [true, false]);
        assert_eq!((usage.input, usage.context), (90, None));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_listed_environment_reaches_the_engine() {
        let root = std::env::temp_dir().join(format!("omb-env-{}", uuid()));
        private_dir(&root).unwrap();
        let seen = root.join("seen");
        let launch = scripted(
            &root,
            "/usr/bin/env > \"$SEEN\"\n",
            vec![("SEEN".into(), seen.display().to_string())],
        );
        let mut pi = launch.spawn().unwrap();
        assert!(pi.next().is_err(), "it says nothing and ends");
        pi.close();
        let given = fs::read_to_string(seen).unwrap();
        let names: Vec<&str> = given
            .lines()
            .filter_map(|line| line.split('=').next())
            .collect();
        assert!(
            std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
            "this process has more"
        );
        for name in names {
            let shells_own = ["PWD", "SHLVL", "_", "__CF_USER_TEXT_ENCODING"].contains(&name);
            assert!(
                name == "SEEN"
                    || name == "OMB_MCP_CONFIG"
                    || name == "BASH_ENV"
                    || PASSED.contains(&name)
                    || shells_own,
                "{name}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_persons_own_pi_folder_is_never_loaded() {
        let person = std::env::temp_dir().join(format!("omb-person-{}", uuid()));
        private_dir(&person).unwrap();
        for name in ["mcp.json", "AGENTS.md", "models.json"] {
            std::fs::write(person.join(name), "{}").unwrap();
        }
        let settings = r#"{"defaultModel":"m","packages":["x"]}"#;
        std::fs::write(person.join("settings.json"), settings).unwrap();
        let set = [(
            "PI_CODING_AGENT_DIR".to_owned(),
            person.to_string_lossy().into_owned(),
        )];
        let data = person.join("data");
        let own = agent_dir(&data, "pi", &set).unwrap().unwrap();
        assert!(own.starts_with(&data));
        let mut names: Vec<_> = fs::read_dir(&own)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        let copied = [".models.json.from", ".settings.json.from", "auth.json"];
        assert_eq!(
            names,
            [&copied[..], &["models.json", "settings.json"]].concat()
        );
        let settings = fs::read_to_string(own.join("settings.json")).unwrap();
        assert_eq!(settings, "{\n  \"defaultModel\": \"m\"\n}\n");
        fs::write(own.join("models.json"), "pi's own").unwrap();
        agent_dir(&data, "pi", &set).unwrap();
        assert_eq!(
            fs::read_to_string(own.join("models.json")).unwrap(),
            "pi's own"
        );
        fs::write(person.join("models.json"), "changed").unwrap();
        agent_dir(&data, "pi", &set).unwrap();
        assert_eq!(
            fs::read_to_string(own.join("models.json")).unwrap(),
            "changed"
        );
        std::fs::write(person.join("auth.json"), "later").unwrap();
        assert_eq!(fs::read_to_string(own.join("auth.json")).unwrap(), "later");
        assert!(agent_dir(Path::new("/nowhere"), "pi", &set).is_err());
        std::fs::remove_dir_all(person).unwrap();
    }

    #[test]
    fn a_session_folder_is_the_one_node_names() {
        let dir = session_dir(Path::new("/data"), "pi", "b", "t");
        let key = digest(r#"["pi","b","t"]"#);
        assert_eq!(dir, Path::new("/data/pi-sessions/local").join(key));
    }
}
