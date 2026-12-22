//! A message the owner sends and the answer to it (server/routes/bot-messages.ts and `startTurn` in server/index.ts),
//! and Stop. One turn runs in a conversation at a time.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use hyper::StatusCode;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::admission::{self, Plan};
use crate::engine::{self, Said, Usage};
use crate::history;
use crate::messages::Error;
use crate::replies;
use crate::reply::{self, Reply};
use crate::roster::{Ended, Roster};
use crate::routes::{Refused, Server};
use crate::sessions::now;
use crate::stored;
use crate::tool_text;

const GRACE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Turns(Mutex<State>);

#[derive(Default)]
struct State {
    /// By conversation.
    running: HashMap<String, Running>,
    closing: bool,
}

#[derive(Default)]
struct Running {
    bot: String,
    turn: String,
    /// The engine's process, only while it has not been waited for.
    pid: Option<u32>,
    stopped: bool,
}

impl Turns {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self, thread: &str) -> bool {
        self.state().running.contains_key(thread)
    }

    pub fn any(&self) -> bool {
        !self.state().running.is_empty()
    }

    fn answering(&self, bot: &str) -> u64 {
        let state = self.state();
        state
            .running
            .values()
            .filter(|turn| turn.bot == bot)
            .count() as u64
    }

    /// Stops every turn, as the server is going.
    pub fn close(&self) {
        let mut state = self.state();
        state.closing = true;
        for running in state.running.values_mut() {
            running.stopped = true;
            if let Some(pid) = running.pid {
                engine::signal_group(pid, libc::SIGKILL);
            }
        }
    }
}

struct Turn {
    bot: String,
    thread: String,
    id: String,
    /// The owner's message this answers.
    asked: String,
    /// What Pi reads for it.
    words: String,
    plan: Plan,
}

/// What a run has said that is not yet settled.
#[derive(Default)]
struct Heard {
    /// The words since the last tool call, and the id they stream under, given at the first visible one.
    words: String,
    item: Option<String>,
    /// The last stored answer, which the end of the turn is marked on.
    answer: Option<String>,
    /// The stored step of each tool call that has not ended.
    calls: HashMap<String, (String, Map<String, Value>)>,
}

fn row(role: &str, kind: &str, parent: Option<&str>) -> Map<String, Value> {
    let mut message = Map::new();
    message.insert("id".into(), engine::uuid().into());
    message.insert("at".into(), (now() as u64).into());
    message.insert("parentId".into(), parent.into());
    message.insert("role".into(), role.into());
    message.insert("kind".into(), kind.into());
    message
}

fn refused(status: StatusCode, why: impl Into<String>) -> Refused {
    Refused::Asked(status, why.into())
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: f64) -> String {
    let seconds = (ms / 1_000.0).floor() as libc::time_t;
    // SAFETY: gmtime_r writes only the struct it is given, and every member of an all-zero `tm` is valid.
    let date = unsafe {
        let mut date: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&seconds, &mut date);
        date
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.tm_year + 1900,
        date.tm_mon + 1,
        date.tm_mday,
        date.tm_hour,
        date.tm_min,
        date.tm_sec,
        (ms as u64) % 1_000
    )
}

impl Server {
    /// Called with the roster held, so nothing else changes the conversation between the checks and the first write.
    pub(crate) fn send(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let asked = body.as_object().ok_or(refused(
            StatusCode::BAD_REQUEST,
            "body must be a JSON object",
        ))?;
        let known = ["text", "threadId", "sendId", "replyToId"];
        if let Some(key) = asked.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                format!("a message with {key} is not ported to omb-server"),
            ));
        }
        let text = asked.get("text").and_then(Value::as_str).map(str::trim);
        let text = text
            .filter(|text| !text.is_empty())
            .ok_or(refused(StatusCode::BAD_REQUEST, "text required"))?;
        if text.starts_with('/') || text.contains('@') {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                "commands and mentions are not ported to omb-server",
            ));
        }
        let send_id = match asked.get("sendId") {
            None => None,
            Some(Value::String(send)) if !send.is_empty() && send.len() <= 200 => Some(send),
            Some(_) => return Err(refused(StatusCode::BAD_REQUEST, "invalid sendId")),
        };

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Said {
            send_id: Option<String>,
        }
        let page = self.messages.whole(thread)?;
        for message in &page.messages {
            let said: Said = serde_json::from_str(message.get()).map_err(Error::Json)?;
            if send_id.is_some() && said.send_id.as_ref() == send_id {
                return Ok(accepted(thread, message));
            }
        }
        if self.turns.is_running(thread) {
            return Err(refused(
                StatusCode::CONFLICT,
                "this conversation is still answering, and omb-server does not queue messages",
            ));
        }
        let record = roster.bot(id).expect("the caller found the bot").record()?;
        let extension = self.pi_extension.as_deref();
        let earlier = page
            .messages
            .iter()
            .map(|message| stored::lossy(message.get()))
            .collect::<Result<Vec<Value>, _>>()
            .map_err(Error::Json)?;
        let target = answered(&earlier, asked.get("replyToId"))?;
        let leaf = page.active_leaf_id.as_deref();
        let plan = admission::plan(&self.data, extension, &record, thread, &earlier, leaf)
            .map_err(|why| refused(StatusCode::NOT_IMPLEMENTED, why))?;
        if plan
            .most
            .is_some_and(|most| self.turns.answering(id) >= most)
        {
            return Err(refused(
                StatusCode::CONFLICT,
                "this bot has reached its limit of parallel conversations, and omb-server does not queue messages",
            ));
        }

        let mut message = row("user", "text", page.active_leaf_id.as_deref());
        message.insert("text".into(), text.into());
        if let Some(target) = target {
            message.insert("replyToId".into(), target["id"].clone());
        }
        if let Some(send) = send_id {
            message.insert("sendId".into(), send.as_str().into());
        }
        let turn = Turn {
            bot: id.to_owned(),
            thread: thread.to_owned(),
            id: engine::uuid(),
            asked: message["id"].as_str().expect("a row has an id").to_owned(),
            words: target.map_or_else(
                || text.to_owned(),
                |target| replies::prompt(text, target, &plan.person),
            ),
            plan,
        };
        let at = message["at"].as_u64().expect("a row has a time");
        let cwd = turn.plan.launch.cwd.to_string_lossy().into_owned();
        roster.start_turn(
            &self.data,
            id,
            thread,
            (&cwd, turn.plan.moved, turn.plan.summary.as_deref()),
            text,
            at,
        )?;
        let stored = self.messages.append(thread, &message)?;
        self.said(thread, &stored);
        self.mark(thread, &turn.asked, &[("requestPending", true.into())])?;
        let answer = self.messages.message(thread, &turn.asked)?;
        let answer =
            RawValue::from_string(answer.expect("it was just stored")).map_err(Error::Json)?;

        let running = Running {
            bot: turn.bot.clone(),
            turn: turn.id.clone(),
            ..Running::default()
        };
        self.turns
            .state()
            .running
            .insert(thread.to_owned(), running);
        roster.work(id, thread, true);
        let server = self.clone();
        tokio::task::spawn_blocking(move || server.run(turn));
        self.tell_thread(roster.bot(id).expect("a change keeps the bot"), thread)?;
        Ok(accepted(thread, &answer))
    }

    /// A Stop that names a turn stops that one only: the next is not what the person saw.
    pub(crate) fn interrupt(self: &Arc<Self>, thread: &str, turn: Option<&str>) -> Reply {
        let mut state = self.turns.state();
        let running = state.running.get_mut(thread);
        let Some(running) = running.filter(|running| turn.is_none_or(|turn| running.turn == turn))
        else {
            return reply::json(
                StatusCode::OK,
                &json!({ "ok": true, "outcome": "already-stopped" }),
            );
        };
        running.stopped = true;
        if let Some(pid) = running.pid {
            engine::signal_group(pid, libc::SIGTERM);
            drop(state);
            self.kill_later(thread.to_owned(), pid);
        }
        reply::json(StatusCode::OK, &json!({ "ok": true }))
    }

    /// For an engine that ignores TERM. Signals only while the turn still holds that process.
    fn kill_later(self: &Arc<Self>, conversation: String, pid: u32) {
        let server = self.clone();
        thread::spawn(move || {
            thread::sleep(GRACE);
            let state = server.turns.state();
            let running = state.running.get(&conversation);
            if running.is_some_and(|running| running.pid == Some(pid)) {
                engine::signal_group(pid, libc::SIGKILL);
            }
        });
    }

    pub(crate) fn said(&self, thread: &str, message: &RawValue) {
        self.events
            .tell(&json!({ "kind": "message", "threadId": thread, "message": message }));
    }

    pub(crate) fn mark(
        &self,
        thread: &str,
        id: &str,
        members: &[(&'static str, Value)],
    ) -> Result<(), Error> {
        let message = self.messages.mark(thread, id, members)?;
        self.events.tell(
            &json!({ "kind": "message.patch", "threadId": thread, "message": message.shown }),
        );
        Ok(())
    }

    fn runtime(&self, turn: &Turn, kind: &str, more: Value) {
        let mut event = Map::new();
        static EVENTS: AtomicU64 = AtomicU64::new(0);
        let number = EVENTS.fetch_add(1, Ordering::Relaxed);
        let id = format!("ev-{}-{number}", now() as u64);
        event.insert("eventId".into(), id.into());
        event.insert("provider".into(), "piAgent".into());
        event.insert(
            "providerInstanceId".into(),
            turn.plan.instance.as_str().into(),
        );
        event.insert("threadId".into(), turn.thread.as_str().into());
        event.insert("turnId".into(), turn.id.as_str().into());
        event.insert("createdAt".into(), iso(now()).into());
        event.insert("type".into(), kind.into());
        if let Value::Object(more) = more {
            event.extend(more);
        }
        self.events
            .tell(&json!({ "kind": "runtime", "event": event }));
    }

    /// Runs the engine to the end and stores what came of it.
    fn run(&self, turn: Turn) {
        self.runtime(&turn, "turn.started", json!({}));
        let mut heard = Heard::default();
        let mut session = None;
        let outcome = self.ask(&turn, &mut heard, &mut session);
        let stopped = self
            .turns
            .state()
            .running
            .get(&turn.thread)
            .is_none_or(|running| running.stopped);
        if let Err(error) = self.settle(&turn, heard, session.as_deref(), outcome, stopped) {
            eprintln!("omb-server: storing the turn of {}: {error}", turn.thread);
            let mut roster = self.roster.write().unwrap_or_else(PoisonError::into_inner);
            roster.work(&turn.bot, &turn.thread, false);
            self.turns.state().running.remove(&turn.thread);
        }
    }

    fn ask(
        &self,
        turn: &Turn,
        heard: &mut Heard,
        session: &mut Option<String>,
    ) -> Result<Usage, String> {
        let launch = &turn.plan.launch;
        let mut pi = launch.spawn()?;
        {
            let mut state = self.turns.state();
            let running = state.running.get_mut(&turn.thread);
            let running = running.expect("a turn stays listed until it settles");
            if running.stopped {
                drop(state);
                pi.close();
                return Err("stopped".into());
            }
            running.pid = Some(pi.id());
        }
        let done = (|| {
            let opened = pi.open(launch)?;
            pi.limited(launch)?;
            self.runtime(
                turn,
                "session.started",
                json!({ "sessionId": opened, "model": format!("{}/{}", launch.provider, launch.model) }),
            );
            *session = Some(opened);
            let text = match &turn.plan.preamble {
                Some(preamble) => history::after(preamble, &turn.words),
                None => turn.words.clone(),
            };
            let text = format!("{}\n\n{text}", turn.plan.clock);
            pi.prompt(&text, |said| {
                self.hear(turn, heard, said)
                    .map_err(|error| format!("the turn could not be stored: {error}"))
            })
        })();
        if let Some(running) = self.turns.state().running.get_mut(&turn.thread) {
            running.pid = None;
        }
        pi.close();
        done
    }

    fn hear(&self, turn: &Turn, heard: &mut Heard, said: Said<'_>) -> Result<(), Error> {
        match said {
            Said::Text(delta) => {
                heard.words.push_str(delta);
                if heard.item.is_none() && delta.trim().is_empty() {
                    return Ok(());
                }
                let item = heard
                    .item
                    .get_or_insert_with(|| format!("text-{}", engine::uuid()));
                self.runtime(
                    turn,
                    "content.delta",
                    json!({ "streamKind": "assistant_text", "delta": delta, "itemId": item }),
                );
            }
            Said::ToolStarted { call, name, args } => {
                self.keep_words(turn, heard)?;
                let name: String = turn.plan.held.redact(name).chars().take(80).collect();
                let mut tool = Map::new();
                tool.insert("name".into(), name.as_str().into());
                if let Some(spoken) = tool_text::spoken(&name) {
                    tool.insert("spoken".into(), spoken.into());
                }
                let mut event = json!({ "itemType": "tool", "itemId": call, "title": name });
                if let Some(summary) =
                    args.and_then(|args| tool_text::command_summary(&turn.plan.held, args))
                {
                    tool.insert("summary".into(), turn.plan.held.redact(&summary).into());
                    event["summary"] = summary.into();
                }
                if let Some(input) = args.and_then(|args| tool_text::preview(&turn.plan.held, args))
                {
                    tool.insert("input".into(), input.as_str().into());
                    event["input"] = input.into();
                }
                tool.insert("itemId".into(), call.into());
                self.runtime(turn, "item.started", event);
                let parent = self.messages.standing(&turn.thread)?;
                let mut message = row("bot", "activity", parent.as_deref());
                message.insert("tool".into(), tool.clone().into());
                message.insert("turnId".into(), turn.id.as_str().into());
                message.insert("requestMessageId".into(), turn.asked.as_str().into());
                let id = message["id"].as_str().expect("a row has an id").to_owned();
                let stored = self.messages.append(&turn.thread, &message)?;
                self.said(&turn.thread, &stored);
                heard.calls.insert(call.to_owned(), (id, tool));
            }
            Said::ToolEnded { call, ok, result } => {
                let output = result.and_then(|result| tool_text::preview(&turn.plan.held, result));
                let mut event = json!({ "itemType": "tool", "itemId": call, "ok": ok });
                if let Some(output) = &output {
                    event["output"] = output.as_str().into();
                }
                self.runtime(turn, "item.completed", event);
                if let Some((id, mut tool)) = heard.calls.remove(call) {
                    tool.insert("ok".into(), ok.into());
                    if let Some(output) = output {
                        tool.insert("output".into(), output.into());
                    }
                    self.mark(&turn.thread, &id, &[("tool", tool.into())])?;
                }
            }
        }
        Ok(())
    }

    /// Stores the words said so far as a message of their own.
    fn keep_words(&self, turn: &Turn, heard: &mut Heard) -> Result<(), Error> {
        let words = std::mem::take(&mut heard.words);
        let item = heard.item.take();
        if words.trim().is_empty() {
            return Ok(());
        }
        let item = item.unwrap_or_else(|| format!("text-{}", engine::uuid()));
        let words = turn.plan.held.redact(&words);
        self.runtime(
            turn,
            "item.completed",
            json!({ "itemType": "assistant_text", "text": words, "itemId": item }),
        );
        let parent = self.messages.standing(&turn.thread)?;
        let mut message = row("bot", "text", parent.as_deref());
        message.insert("text".into(), words.into());
        message.insert("turnId".into(), turn.id.as_str().into());
        message.insert("itemId".into(), item.into());
        message.insert("requestMessageId".into(), turn.asked.as_str().into());
        heard.answer = message["id"].as_str().map(str::to_owned);
        let stored = self.messages.append(&turn.thread, &message)?;
        self.said(&turn.thread, &stored);
        Ok(())
    }

    fn settle(
        &self,
        turn: &Turn,
        mut heard: Heard,
        session: Option<&str>,
        outcome: Result<Usage, String>,
        stopped: bool,
    ) -> Result<(), Error> {
        let thread = turn.thread.as_str();
        let mut roster = self.roster.write().unwrap_or_else(PoisonError::into_inner);
        let succeeded = outcome.is_ok() && !stopped;
        self.keep_words(turn, &mut heard)?;
        if let Some(answer) = &heard.answer {
            let ended = [
                ("turnTerminal", true.into()),
                ("turnCompletedAt", (now() as u64).into()),
            ];
            self.mark(thread, answer, &ended)?;
            self.mark(thread, answer, &[("turnSucceeded", succeeded.into())])?;
        }
        if let Err(why) = &outcome
            && !stopped
        {
            let parent = self.messages.standing(thread)?;
            let mut message = row("bot", "activity", parent.as_deref());
            message.insert(
                "tool".into(),
                json!({ "name": turn.plan.held.redact(&format!("error: {why}")), "ok": false }),
            );
            message.insert("turnId".into(), turn.id.as_str().into());
            message.insert("requestMessageId".into(), turn.asked.as_str().into());
            message.insert("turnTerminal".into(), true.into());
            message.insert("turnCompletedAt".into(), (now() as u64).into());
            message.insert("turnSucceeded".into(), succeeded.into());
            let stored = self.messages.append(thread, &message)?;
            self.said(thread, &stored);
        }
        self.mark(thread, &turn.asked, &[("requestPending", false.into())])?;
        let usage = outcome
            .as_ref()
            .ok()
            .map(|usage| (usage.input, usage.output));
        let ended = Ended {
            instance: &turn.plan.instance,
            session,
            usage,
            unread: !stopped,
            rewind_over: turn.plan.rewound && succeeded,
        };
        let saved = roster.end_turn(&self.data, &turn.bot, thread, &ended);
        self.turns.state().running.remove(thread);
        saved?;
        let stop = match (stopped, &outcome) {
            (true, _) => "cancelled",
            (false, Ok(_)) => "end_turn",
            (false, Err(_)) => "failed",
        };
        self.runtime(
            turn,
            "turn.completed",
            json!({ "ok": succeeded, "stopReason": stop }),
        );
        self.tell_thread(
            roster.bot(&turn.bot).expect("a change keeps the bot"),
            thread,
        )
    }
}

/// The message the owner answers (`replyTargetIn` in server/replies.ts).
fn answered<'a>(messages: &'a [Value], id: Option<&Value>) -> Result<Option<&'a Value>, Refused> {
    let id = match id {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(id)) if id.is_empty() => return Ok(None),
        Some(Value::String(id)) => id,
        Some(_) => {
            let why = "replyToId must be a message id";
            return Err(refused(StatusCode::BAD_REQUEST, why));
        }
    };
    let target = messages.iter().find(|message| message["id"] == **id);
    let target = target.filter(|target| {
        let text = target["text"].as_str().unwrap_or_default();
        matches!(target["kind"].as_str(), Some("text" | "widget" | "app"))
            && !text.trim().is_empty()
    });
    let gone = "the message being replied to is no longer available";
    target
        .map(Some)
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, gone))
}

fn accepted(thread: &str, message: &RawValue) -> Reply {
    reply::json(
        StatusCode::ACCEPTED,
        &json!({ "ok": true, "threadId": thread, "message": message }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_reads_as_javascript_writes_it() {
        assert_eq!(iso(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_797_916_465_419.0), "2026-12-22T05:14:25.419Z");
    }
}
