//! The bots' built-in browser. What drives Chrome is the Node server's own (server/browser-desk.ts), a program of its
//! own here: it starts at the first use of a browser, with the Node that Pi needs anyway, and ends by itself once no
//! browser runs. Security: it answers only to a secret made for it, and what reaches it was let in here first: a bot by
//! the secret of its running turn, the Browser panel by the owner's sign-in.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::body::{Body, Frame, Incoming};
use hyper::header::{AUTHORIZATION, CONNECTION, COOKIE, HeaderValue, UPGRADE};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use regress::Regex;
use serde_json::{Map, Value, json};
use tokio::net::TcpStream;

use crate::agents;
use crate::engine;
use crate::held::{Held, uri_component};
use crate::pi_app;
use crate::programs;
use crate::reply::{self, Reply};
use crate::routes::Server;
use crate::routines::text;

pub const PATH: &str = "/api/internal/browser";
const SECRET: &str = "x-omb-desk";
const BOT: &str = "x-omb-desk-bot";
const PASSED: [&str; 7] = ["HOME", "TMPDIR", "USER", "LOGNAME", "SHELL", "LANG", "TZ"];
const ENDS_WITHIN: Duration = Duration::from_secs(5);

/// The tools and what Pi is told of them, written by server/browser-vectors.test.ts.
pub static TOLD: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("browser.json")).expect("the file is part of this program")
});
static ATTACHED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::with_flags(
        r#"^<attached-(?:image|file)[\t ]+path="([^"\r\n]*)"[\t ]+name="([^"\r\n]*)"[\t ]*\/>$"#,
        "m",
    )
    .expect("a fixed pattern compiles")
});

struct Desk {
    child: Child,
    /// The program ends when this closes.
    stdin: ChildStdin,
    port: u16,
    secret: String,
}

#[derive(Default)]
pub struct Browser {
    program: Option<PathBuf>,
    desk: Mutex<Option<Desk>>,
    /// The turns that used a browser, which hold it until they end.
    used: Mutex<HashSet<String>>,
}

fn node() -> Option<PathBuf> {
    let path = programs::path();
    let mut found = std::env::split_paths(&path).map(|folder| folder.join("node"));
    found.find(|program| program.is_file())
}

fn chrome(data: &Path) -> bool {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let installed = Path::new("Applications/Google Chrome.app");
    let own = std::fs::read_dir(data.join("tools/chrome"));
    Path::new("/").join(installed).exists()
        || home.join(installed).exists()
        || own.is_ok_and(|mut versions| versions.next().is_some())
}

fn allowed(config: &Value, bot: &Value) -> bool {
    config["features"]["browser"] != false && bot["browser"] != false && bot["computer"] != "off"
}

fn known(bot: &Value) -> Value {
    let mut known = Map::new();
    for name in ["id", "name", "browserProfile", "recordBrowserSteps"] {
        if let Some(value) = bot.get(name) {
            known.insert(name.into(), value.clone());
        }
    }
    known.into()
}

impl Desk {
    fn start(program: &Path, data: &Path) -> Result<Self, String> {
        let failed = |why: String| format!("The browser could not be started: {why}");
        let node = node().ok_or_else(|| failed("Node.js was not found".into()))?;
        let mut child = Command::new(node)
            .arg(program)
            .env_clear()
            .envs(
                PASSED
                    .iter()
                    .filter_map(|name| Some((*name, std::env::var_os(name)?))),
            )
            .env("PATH", programs::path())
            .env("OMB_DATA_DIR", data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| failed(error.to_string()))?;
        let secret = format!("{}{}", engine::uuid(), engine::uuid());
        let mut stdin = child.stdin.take().expect("stdin was piped");
        let mut lines = BufReader::new(child.stdout.take().expect("stdout was piped")).lines();
        let told = writeln!(stdin, "{secret}").ok().and_then(|()| {
            lines
                .by_ref()
                .map_while(Result::ok)
                .find_map(|line| serde_json::from_str::<Value>(&line).ok()?["port"].as_u64())
        });
        let Some(port) = told.and_then(|port| u16::try_from(port).ok()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failed("it ended before it was ready".into()));
        };
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                eprintln!("browser: {line}");
            }
        });
        Ok(Self {
            child,
            stdin,
            port,
            secret,
        })
    }

    fn runs(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Browser {
    pub fn new(program: Option<PathBuf>) -> Self {
        Self {
            program: program.and_then(|program| program.canonicalize().ok()),
            ..Self::default()
        }
    }

    /// Where the running program answers and its secret, once it is started if `start`.
    fn reach(&self, data: &Path, start: bool) -> Result<Option<(u16, String)>, String> {
        let mut desk = self.desk.lock().unwrap_or_else(PoisonError::into_inner);
        if !desk.as_mut().is_some_and(Desk::runs) {
            *desk = None;
            if start {
                let program = self.program.as_deref();
                let program = program.ok_or("the built-in browser is not part of this server")?;
                *desk = Some(Desk::start(program, data)?);
            }
        }
        Ok(desk.as_ref().map(|desk| (desk.port, desk.secret.clone())))
    }

    fn ask(&self, data: &Path, start: bool, path: &str, body: &Value) -> Result<Value, String> {
        match self.reach(data, start)? {
            Some((port, secret)) => agents::ask(port, path, (SECRET, &secret), body),
            None => Ok(Value::Null),
        }
    }

    fn ready(&self, data: &Path) -> Result<(), &'static str> {
        if self.program.is_none() {
            return Err("the built-in browser is not part of this server");
        }
        if node().is_none() {
            return Err("Node.js was not found, which the built-in browser runs on");
        }
        if !chrome(data) {
            return Err("Google Chrome was not found, which the built-in browser runs on");
        }
        Ok(())
    }

    pub fn is_ready(&self, data: &Path) -> bool {
        self.ready(data).is_ok()
    }

    /// Whether a turn of the bot gets the browser's tools.
    pub fn mounts(&self, data: &Path, bot: &Value) -> bool {
        let config = pi_app::config_file(data);
        config.is_ok_and(|config| allowed(&config, bot)) && self.is_ready(data)
    }

    /// The part of the settings that tells the app what browser there is.
    pub fn tell(&self, data: &Path, config: &Value, out: &mut Value) {
        let profiles = config["browserProfiles"].as_array().into_iter().flatten();
        let profiles = profiles.map(|profile| {
            let mut profile = profile.clone();
            if let Some(profile) = profile.as_object_mut() {
                profile.retain(|name, _| ["id", "name", "browser"].contains(&name.as_str()));
            }
            profile
        });
        out["browserProfiles"] = profiles.collect();
        let engine = &mut out["browserEngine"];
        engine["engine"] = "chrome".into();
        engine["serverSites"] = (config["browserEngine"]["egress"]["localNetwork"] == true).into();
        match self.ready(data) {
            Ok(()) => {
                engine["kind"] = "engine".into();
                engine["version"] = "omb-cdp".into();
                engine["chrome"] = "Google Chrome".into();
                for name in ["reason", "installable"] {
                    engine.as_object_mut().expect("it is one").remove(name);
                }
                out["features"]["browser"] = (config["features"]["browser"] != false).into();
            }
            Err(why) => engine["reason"] = why.into(),
        }
    }

    /// Another turn may have the browser now.
    pub fn turn_ended(&self, data: &Path, thread: &str, turn: &str) {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        if !used.remove(turn) {
            return;
        }
        drop(used);
        let turn = json!({ "threadId": thread, "generation": turn });
        if let Err(why) = self.ask(data, false, "/desk/release", &turn) {
            eprintln!("omb-server: a browser was not given back: {why}");
        }
    }

    /// The bot's browser profile or its leave to use one is another now.
    pub fn changed(&self, data: &Path, bot: &Value) {
        if let Err(why) = self.ask(data, false, "/desk/changed", &known(bot)) {
            eprintln!("omb-server: a view of a browser was not closed: {why}");
        }
    }

    /// The deleted bot's own browser, with the sign-ins it saved.
    pub fn erase(&self, data: &Path, bot: &str) {
        if self.program.is_none() || !data.join("browser/profiles").exists() {
            return;
        }
        if let Err(why) = self.ask(data, true, "/desk/erase", &json!({ "id": bot })) {
            eprintln!("omb-server: the browser of the deleted {bot} stayed: {why}");
        }
    }

    /// Closes every browser, as the server is going.
    pub fn close(&self) {
        let mut desk = self.desk.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(Desk {
            mut child, stdin, ..
        }) = desk.take()
        else {
            return;
        };
        drop(stdin);
        let asked = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if asked.elapsed() > ENDS_WITHIN {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn refused(why: impl Into<String>) -> Value {
    json!({ "isError": true, "content": [{ "type": "text", "text": why.into() }] })
}

fn masked(held: &Held, mut result: Value) -> Value {
    for part in result["content"].as_array_mut().into_iter().flatten() {
        if let Value::String(text) = &mut part["text"] {
            *text = held.redact(text);
        }
    }
    result
}

/// What of the app's routes the browser's own program answers.
pub fn answers(path: &str) -> bool {
    path.starts_with("/api/browser-chrome/") || bot_of(path).is_some()
}

fn bot_of(path: &str) -> Option<&str> {
    let (bot, rest) = path.strip_prefix("/api/bots/")?.split_once('/')?;
    rest.starts_with("browser/").then_some(bot)
}

/// A body that ends where the browser's program stopped sending it.
struct Passed(Incoming);

impl Body for Passed {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut self.0)
            .poll_frame(context)
            .map(|frame| frame.and_then(Result::ok).map(Ok))
    }
}

impl Server {
    /// One browser call of a turn's bot. `None` when the secret is no running turn's.
    pub(crate) fn browser_tool(&self, token: &str, call: &Value) -> Option<Value> {
        let asker = self.turns.asker(token)?;
        let record = self
            .roster()
            .bot(&asker.bot)
            .and_then(|bot| bot.record().ok());
        let Some(record) = record.filter(|record| self.browser.mounts(&self.data, record)) else {
            return Some(refused("browser tools are not enabled for this bot"));
        };
        let held = match Held::read(&self.data) {
            Ok(held) => held,
            Err(why) => return Some(refused(why)),
        };
        let mut names = Map::new();
        if call["arguments"]["files"].is_array() {
            let page = self.messages.whole(&asker.thread);
            for message in page.iter().flat_map(|page| &page.messages) {
                let message: Value = serde_json::from_str(message.get()).unwrap_or_default();
                for found in ATTACHED.find_iter(text(&message, "text")) {
                    let said = text(&message, "text");
                    let part = |at| found.group(at).map(|range| said[range].to_owned());
                    if let (Some(path), Some(name)) = (part(1), part(2)) {
                        names.insert(path, name.into());
                    }
                }
            }
        }
        let body = json!({
            "bot": known(&record),
            "turn": { "threadId": asker.thread, "generation": asker.turn },
            "roots": [
                asker.cwd,
                self.data.join("workspaces").join(&asker.bot),
                self.data.join("attachments"),
            ],
            "names": names,
            "params": call,
        });
        self.browser
            .used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(asker.turn);
        let done = self.browser.ask(&self.data, true, "/desk/call", &body);
        Some(masked(&held, done.unwrap_or_else(refused)))
    }

    /// The owner's look at a bot's browser, and their hands in it: the request goes on as it came, sockets included.
    pub(crate) async fn browser_panel(self: Arc<Self>, mut request: Request<Incoming>) -> Reply {
        let failed = |why: &str| reply::error(StatusCode::BAD_GATEWAY, why);
        let bot = match bot_of(request.uri().path()) {
            None => None,
            Some(id) => {
                let record = self.roster().bot(id).and_then(|bot| bot.record().ok());
                let Some(record) = record else {
                    return reply::error(StatusCode::NOT_FOUND, "no such bot");
                };
                let config = pi_app::config_file(&self.data).unwrap_or_default();
                if config["features"]["browser"] == false || record["browser"] == false {
                    let why = "Enable this bot's browser in its profile first.";
                    return reply::error(StatusCode::CONFLICT, why);
                }
                Some(uri_component(&known(&record).to_string()))
            }
        };
        let server = self.clone();
        let reached = tokio::task::spawn_blocking(move || server.browser.reach(&server.data, true));
        let (port, secret) = match reached
            .await
            .expect("a start neither panics nor is cancelled")
        {
            Ok(Some(reached)) => reached,
            Ok(None) => unreachable!("it was asked to start"),
            Err(why) => return reply::error(StatusCode::SERVICE_UNAVAILABLE, &why),
        };
        let plain = |value: String| HeaderValue::try_from(value).expect("it is plain ASCII");
        let headers = request.headers_mut();
        for name in [COOKIE, AUTHORIZATION] {
            headers.remove(name);
        }
        headers.remove(BOT);
        headers.insert(SECRET, plain(secret));
        if let Some(bot) = bot {
            headers.insert(BOT, plain(bot));
        }
        let socket = headers.contains_key(UPGRADE);
        if !socket {
            headers.remove(CONNECTION);
        }
        let ours = socket.then(|| hyper::upgrade::on(&mut request));
        let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await else {
            return failed("The browser did not answer. Try again.");
        };
        let opened = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await;
        let Ok((mut sender, connection)) = opened else {
            return failed("The browser did not answer. Try again.");
        };
        tokio::spawn(connection.with_upgrades());
        let Ok(mut answer) = sender.send_request(request).await else {
            return failed("The browser did not answer. Try again.");
        };
        if answer.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(ours) = ours
        {
            let theirs = hyper::upgrade::on(&mut answer);
            tokio::spawn(async move {
                if let (Ok(ours), Ok(theirs)) = (ours.await, theirs.await) {
                    let (mut ours, mut theirs) = (TokioIo::new(ours), TokioIo::new(theirs));
                    let _ = tokio::io::copy_bidirectional(&mut ours, &mut theirs).await;
                }
            });
            let (head, _) = answer.into_parts();
            return Response::from_parts(head, Empty::new().boxed());
        }
        answer.map(|body| Passed(body).boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bot_gets_a_browser_only_where_the_owner_leaves_it_on() {
        let on = json!({});
        for (config, bot, given) in [
            (json!({}), json!({}), true),
            (
                json!({}),
                json!({ "computer": "browser", "browser": true }),
                true,
            ),
            (json!({}), json!({ "computer": "off" }), false),
            (json!({}), json!({ "browser": false }), false),
            (json!({ "features": { "browser": false } }), on, false),
        ] {
            assert_eq!(allowed(&config, &bot), given, "{config} {bot}");
        }
    }

    #[test]
    fn only_a_bots_browser_and_its_chrome_are_passed_on() {
        assert!(answers("/api/bots/b/browser/stream"));
        assert!(answers("/api/browser-chrome/status"));
        for path in [
            "/api/bots/b",
            "/api/bots/b/messages",
            "/api/bots/browser/x",
            "/desk/call",
        ] {
            assert!(!answers(path), "{path}");
        }
    }

    #[test]
    fn the_app_is_told_of_no_browser_where_there_is_none_and_never_a_chrome_address() {
        let config = json!({ "browserProfiles": [{ "id": "p", "name": "P", "cdpUrl": "http://u:secret@h" }] });
        let mut out =
            json!({ "features": { "browser": false }, "browserEngine": { "kind": "unavailable" } });
        Browser::default().tell(Path::new("/nowhere"), &config, &mut out);
        assert_eq!(out["features"]["browser"], false);
        assert_eq!(out["browserEngine"]["kind"], "unavailable");
        assert_eq!(out["browserProfiles"], json!([{ "id": "p", "name": "P" }]));
    }
}
