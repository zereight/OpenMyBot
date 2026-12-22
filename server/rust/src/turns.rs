//! A message the owner sends and the answer to it (server/routes/bot-messages.ts and `startTurn` in server/index.ts),
//! and Stop. One turn runs in a conversation at a time.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLockWriteGuard};
use std::thread;
use std::time::Duration;

use hyper::StatusCode;
use omb_gate::json::is_js_space;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::admission::{self, Plan};
use crate::commands;
use crate::engine::{self, Said, Steered, Steering, Usage};
use crate::followups::{self, Waiting};
use crate::history;
use crate::messages::Error;
use crate::prompt;
use crate::replies;
use crate::reply::{self, Reply};
use crate::roster::{Ended, Roster};
use crate::routes::{Refused, Server, asked_thread};
use crate::sessions::now;
use crate::skills;
use crate::stored;
use crate::tool_text;

const GRACE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Turns(Mutex<State>);

#[derive(Default)]
struct State {
    /// By conversation.
    running: HashMap<String, Running>,
    /// Held by whoever writes in a conversation, so one message is wholly dealt with before the next.
    gates: HashMap<String, Arc<Mutex<()>>>,
    closing: bool,
}

#[derive(Default)]
struct Running {
    bot: String,
    turn: String,
    /// The engine's process, only while it has not been waited for.
    pid: Option<u32>,
    steering: Option<Steering>,
    stopped: bool,
}

impl Turns {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self, thread: &str) -> bool {
        self.state().running.contains_key(thread)
    }

    /// `None` when nothing answers there; without a way in where the answer has none, or is being stopped.
    fn steering(&self, thread: &str) -> Option<Option<Steering>> {
        let state = self.state();
        let running = state.running.get(thread)?;
        Some(running.steering.clone().filter(|_| !running.stopped))
    }

    fn gate(&self, thread: &str) -> Arc<Mutex<()>> {
        self.state()
            .gates
            .entry(thread.to_owned())
            .or_default()
            .clone()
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

/// Where the message goes when an answer is running (shared/follow-up.ts).
#[derive(PartialEq, Clone, Copy)]
enum FollowUp {
    Steer,
    Queue,
    Restart,
}

/// What the owner sent.
struct Sent {
    text: String,
    send_id: Option<String>,
    answers: Option<Value>,
    mentions: Option<Value>,
    follow_up: FollowUp,
}

impl Sent {
    fn read(body: &Value) -> Result<Self, Refused> {
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let asked = body
            .as_object()
            .ok_or(wrong("body must be a JSON object"))?;
        let known = [
            "text",
            "threadId",
            "sendId",
            "replyToId",
            "followUp",
            "mentions",
        ];
        if let Some(key) = asked.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                format!("a message with {key} is not ported to omb-server"),
            ));
        }
        let text = asked.get("text").and_then(Value::as_str);
        let text = text
            .map(|text| text.trim_matches(is_js_space))
            .filter(|text| !text.is_empty())
            .ok_or(wrong("text required"))?;
        if let Some(command) = commands::built_in(text) {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                format!("/{command} is not ported to omb-server"),
            ));
        }
        let send_id = match asked.get("sendId") {
            None => None,
            Some(Value::String(send)) if !send.is_empty() && send.len() <= 200 => {
                Some(send.clone())
            }
            Some(_) => return Err(wrong("invalid sendId")),
        };
        let follow_up = match asked.get("followUp").map(|chosen| chosen.as_str()) {
            None | Some(Some("steer")) => FollowUp::Steer,
            Some(Some("queue")) => FollowUp::Queue,
            Some(Some("restart")) => FollowUp::Restart,
            Some(_) => return Err(wrong("followUp must be steer, queue or restart")),
        };
        let mentions = asked.get("mentions").filter(|picked| !picked.is_null());
        let listed = mentions.is_none_or(|picked| {
            let picked = picked.as_array();
            picked.is_some_and(|picked| picked.len() <= 20 && picked.iter().all(Value::is_string))
        });
        if !listed {
            return Err(wrong("mentions must be a list of up to 20 bot ids"));
        }
        let answers = asked.get("replyToId");
        Ok(Self {
            text: text.to_owned(),
            send_id,
            answers: answers.filter(|id| !id.is_null() && **id != "").cloned(),
            mentions: mentions.cloned(),
            follow_up,
        })
    }

    fn row(&self, target: Option<&Value>) -> Map<String, Value> {
        let answers = target.map(|target| &target["id"]);
        owners_row(&self.text, answers, self.send_id.as_deref())
    }
}

fn owners_row(text: &str, answers: Option<&Value>, send_id: Option<&str>) -> Map<String, Value> {
    let mut message = row("user", "text", None);
    message.insert("text".into(), text.into());
    if let Some(answers) = answers {
        message.insert("replyToId".into(), answers.clone());
    }
    if let Some(send) = send_id {
        message.insert("sendId".into(), send.into());
    }
    message
}

impl Waiting {
    fn row(&self) -> Map<String, Value> {
        let mut row = owners_row(self.text(), self.answers(), self.send_id());
        row.insert("queueId".into(), self.id.as_str().into());
        row
    }
}

/// The owner's line that starts a turn.
struct Line<'a> {
    text: &'a str,
    /// What Pi reads for it, where that was settled when it was queued.
    words: Option<&'a str>,
    send_id: Option<&'a str>,
    answers: Option<&'a Value>,
    mentions: Option<&'a Value>,
    waited: Option<&'a str>,
}

/// A conversation as it stands.
struct Earlier {
    messages: Vec<Value>,
    leaf: Option<String>,
}

fn queued(thread: &str, id: &str, reason: Option<&str>) -> Reply {
    let mut body = json!({ "ok": true, "queued": true, "queueId": id, "threadId": thread });
    if let Some(reason) = reason {
        body["reason"] = reason.into();
    }
    reply::json(StatusCode::ACCEPTED, &body)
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
    /// The owner writes (`acceptDirectSend` in server/index.ts): into the running answer where Pi takes it, else in
    /// the queue behind it, else as a turn of its own.
    pub(crate) fn send(
        self: &Arc<Self>,
        id: &str,
        body: &Value,
        pinned: bool,
    ) -> Result<Reply, Refused> {
        let sent = Sent::read(body)?;
        let thread = asked_thread(&self.held_roster(), id, body, pinned)?;
        let gate = self.turns.gate(&thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut refused_steer = false;
        loop {
            let mut roster = self.held_roster();
            if roster.bot(id).and_then(|bot| bot.has(&thread)).is_none() {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "the target task no longer exists",
                ));
            }
            let earlier = self.earlier(&thread)?;
            if let Some(known) = self.already_sent(id, &thread, &sent, &earlier.messages)? {
                return Ok(known);
            }
            let target = answered(&earlier.messages, sent.answers.as_ref())?;
            let Some(steering) = self.turns.steering(&thread) else {
                let behind = self.waiting()?;
                let behind = behind
                    .iter()
                    .any(|one| one.thread == thread && one.is_owners());
                if behind || self.at_limit(id)? {
                    let reason = (!behind).then_some("capacity");
                    let reply = self.queue(id, &thread, &sent, target, reason)?;
                    drop(roster);
                    if behind {
                        let server = self.clone();
                        tokio::task::spawn_blocking(move || server.drain());
                    }
                    return Ok(reply);
                }
                let line = Line {
                    text: &sent.text,
                    words: None,
                    send_id: sent.send_id.as_deref(),
                    answers: sent.answers.as_ref(),
                    mentions: sent.mentions.as_ref(),
                    waited: None,
                };
                let stored = self.start(&mut roster, id, &thread, &line, earlier)?;
                return Ok(accepted(&thread, &stored));
            };
            if followups::is_stop(&sent.text) {
                let stored = self.tell_line(&thread, sent.row(target), None)?;
                drop(roster);
                self.interrupt(&thread, None);
                return Ok(accepted(&thread, &stored));
            }
            let steering = steering.filter(|_| sent.follow_up == FollowUp::Steer && !refused_steer);
            let Some(steering) = steering else {
                let reply = self.queue(id, &thread, &sent, target, None)?;
                drop(roster);
                if sent.follow_up == FollowUp::Restart {
                    self.interrupt(&thread, None);
                }
                return Ok(reply);
            };
            let person = self.person()?;
            let words = target.map_or_else(
                || sent.text.clone(),
                |target| replies::prompt(&sent.text, target, &person),
            );
            let mut row = sent.row(target);
            drop(roster);
            let steered = steering.send(&words);
            if steered == Steered::Refused {
                refused_steer = true;
                continue;
            }
            let mut roster = self.held_roster();
            if steered == Steered::Taken && !self.turns.is_running(&thread) {
                let why = "the running turn ended before the steered message could be recorded";
                return Err(refused(StatusCode::CONFLICT, why));
            }
            row.insert("steered".into(), true.into());
            let stored = self.steered(&mut roster, id, &thread, row, None)?;
            let body =
                json!({ "ok": true, "steered": true, "threadId": thread, "message": stored });
            return Ok(reply::json(StatusCode::ACCEPTED, &body));
        }
    }

    fn held_roster(&self) -> RwLockWriteGuard<'_, Roster> {
        self.roster.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn person(&self) -> Result<String, Error> {
        let config = stored::read(&self.data, "config.json")?.unwrap_or_else(|| "{}".into());
        Ok(admission::person_of(&stored::lossy(&config)?))
    }

    fn earlier(&self, thread: &str) -> Result<Earlier, Error> {
        let page = self.messages.whole(thread)?;
        let messages = page.messages.iter().map(|row| stored::lossy(row.get()));
        Ok(Earlier {
            messages: messages.collect::<Result<_, _>>()?,
            leaf: page.active_leaf_id,
        })
    }

    /// What a repeated send is answered with.
    fn already_sent(
        &self,
        bot: &str,
        thread: &str,
        sent: &Sent,
        messages: &[Value],
    ) -> Result<Option<Reply>, Refused> {
        let Some(send) = &sent.send_id else {
            return Ok(None);
        };
        let same = |text: &str, answers: Option<&Value>| {
            let answers = answers.and_then(Value::as_str);
            let same =
                text == sent.text && answers == sent.answers.as_ref().and_then(Value::as_str);
            same.then_some(()).ok_or_else(|| {
                refused(
                    StatusCode::CONFLICT,
                    "sendId already belongs to another message",
                )
            })
        };
        if let Some(message) = messages.iter().find(|one| one["sendId"] == **send) {
            same(
                message["text"].as_str().unwrap_or_default(),
                message.get("replyToId"),
            )?;
            let mut body = json!({ "ok": true, "threadId": thread, "message": message });
            if message["steered"] == true {
                body["steered"] = true.into();
            }
            return Ok(Some(reply::json(StatusCode::ACCEPTED, &body)));
        }
        let cancelled = |database: &_| followups::was_cancelled(database, bot, thread, send);
        if self.messages.snapshot(cancelled)? {
            let why = "this queued sendId was cancelled; send a new message to try again";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        let waiting = self.waiting()?;
        let known = waiting
            .iter()
            .find(|one| one.thread == thread && one.send_id() == Some(send));
        let Some(known) = known else {
            return Ok(None);
        };
        same(known.text(), known.answers())?;
        Ok(Some(queued(thread, &known.id, None)))
    }

    fn waiting(&self) -> Result<Vec<Waiting>, Error> {
        self.messages.snapshot(followups::waiting)
    }

    /// The waiting messages of the conversations a bot here has, as a snapshot and `bot.queued` carry them.
    pub(crate) fn queues(&self) -> Result<Value, Error> {
        Ok(followups::shown(&self.waiting()?))
    }

    fn tell_queues(&self) -> Result<(), Error> {
        let queues = self.queues()?;
        self.events
            .tell(&json!({ "kind": "bot.queued", "queues": queues }));
        Ok(())
    }

    fn at_limit(&self, bot: &str) -> Result<bool, Error> {
        let config = stored::read(&self.data, "config.json")?.unwrap_or_else(|| "{}".into());
        let config: Value = stored::lossy(&config)?;
        let most = config["threads"]["maxConcurrentPerBot"].as_u64();
        Ok(most.is_some_and(|most| self.turns.answering(bot) >= most))
    }

    fn queue(
        &self,
        bot: &str,
        thread: &str,
        sent: &Sent,
        target: Option<&Value>,
        reason: Option<&str>,
    ) -> Result<Reply, Refused> {
        let id = engine::uuid();
        let person = self.person()?;
        let words = target.map(|target| replies::prompt(&sent.text, target, &person));
        let mut said = json!({
            "messageId": id,
            "text": sent.text,
            "prompt": words.as_ref().unwrap_or(&sent.text),
            "queuedAt": now() as u64,
            "first": true,
        });
        let more = [
            ("replyToId", target.map(|target| target["id"].clone())),
            ("sendId", sent.send_id.as_deref().map(Value::from)),
            ("mentions", sent.mentions.clone()),
            ("reason", reason.map(Value::from)),
        ];
        for (name, value) in more {
            if let Some(value) = value {
                said[name] = value;
            }
        }
        self.messages
            .write(|database| followups::add(database, bot, thread, &said))?;
        self.tell_queues()?;
        Ok(queued(thread, &id, reason))
    }

    /// Stores a line where the conversation stands and tells the clients.
    fn tell_line(
        &self,
        thread: &str,
        row: Map<String, Value>,
        waited: Option<&str>,
    ) -> Result<Box<RawValue>, Error> {
        let stored = self.messages.append_next(thread, row, waited)?;
        self.said(thread, &stored);
        Ok(stored)
    }

    fn steered(
        &self,
        roster: &mut Roster,
        bot: &str,
        thread: &str,
        row: Map<String, Value>,
        waited: Option<&str>,
    ) -> Result<Box<RawValue>, Error> {
        let at = row["at"].as_u64().expect("a row has a time");
        let stored = self.tell_line(thread, row, waited)?;
        roster.wrote(&self.data, bot, thread, at)?;
        self.tell_thread(roster.bot(bot).expect("a change keeps the bot"), thread)?;
        Ok(stored)
    }

    pub(crate) fn cancel_queued(
        &self,
        bot: &str,
        thread: &str,
        queued: &str,
    ) -> Result<Reply, Refused> {
        let cancelled = self
            .messages
            .write(|database| followups::cancel(database, bot, thread, queued))?;
        if !cancelled {
            return Err(refused(StatusCode::NOT_FOUND, "no such queued message"));
        }
        self.tell_queues()?;
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }

    /// Everything of the owner's that waits here goes into the running answer at once.
    pub(crate) fn steer_queued(
        self: &Arc<Self>,
        id: &str,
        asked: &str,
        body: &Value,
        pinned: bool,
    ) -> Result<Reply, Refused> {
        let thread = asked_thread(&self.held_roster(), id, body, pinned)?;
        let gate = self.turns.gate(&thread);
        let alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut waiting = self.waiting()?;
        waiting.retain(|one| one.thread == thread && one.bot == id && one.is_owners());
        if !waiting.iter().any(|one| one.id == asked) {
            return Err(refused(StatusCode::NOT_FOUND, "no such queued message"));
        }
        let words: Vec<&str> = waiting.iter().map(Waiting::words).collect();
        let steering = self.turns.steering(&thread).flatten();
        let steered = steering.map_or(Steered::Refused, |steering| {
            steering.send(&words.join("\n\n"))
        });
        let mut roster = self.held_roster();
        let running = self.turns.is_running(&thread);
        let taken = steered == Steered::Unknown || (steered == Steered::Taken && running);
        if !taken || roster.bot(id).and_then(|bot| bot.has(&thread)).is_none() {
            drop((roster, alone));
            self.drain();
            let body = json!({ "ok": true, "queued": true, "threadId": thread });
            return Ok(reply::json(StatusCode::OK, &body));
        }
        let (mut messages, mut ids) = (Vec::new(), Vec::new());
        for one in &waiting {
            let mut row = one.row();
            row.insert("steered".into(), true.into());
            messages.push(self.steered(&mut roster, id, &thread, row, Some(&one.id))?);
            ids.push(&one.id);
        }
        self.tell_queues()?;
        let body = json!({ "ok": true, "steered": true, "threadId": thread, "messages": messages, "queueIds": ids });
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// Starts what waits and no longer has to: the first of the owner's lines in each conversation.
    pub(crate) fn drain(self: &Arc<Self>) {
        let threads: Vec<(String, String)> = match self.waiting() {
            Ok(waiting) => waiting
                .into_iter()
                .filter(Waiting::is_owners)
                .map(|one| (one.bot, one.thread))
                .collect(),
            Err(error) => {
                eprintln!("omb-server: the waiting messages cannot be read: {error}");
                return;
            }
        };
        let mut seen = HashSet::new();
        for (bot, thread) in threads {
            if seen.insert(thread.clone())
                && let Err(error) = self.start_waiting(&bot, &thread)
            {
                eprintln!("omb-server: a waiting message of {thread} was not started: {error}");
            }
        }
    }

    fn start_waiting(self: &Arc<Self>, bot: &str, thread: &str) -> Result<(), Error> {
        let gate = self.turns.gate(thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        let waiting = self.waiting()?;
        let mut waiting = waiting
            .iter()
            .filter(|one| one.thread == thread && one.bot == bot);
        let Some(one) = waiting.find(|one| one.is_owners()) else {
            return Ok(());
        };
        if self.turns.is_running(thread) || self.turns.state().closing || self.at_limit(bot)? {
            return Ok(());
        }
        if roster.bot(bot).and_then(|bot| bot.has(thread)).is_none() {
            self.messages
                .write(|database| followups::cancel(database, bot, thread, &one.id))?;
            return self.tell_queues();
        }
        let line = Line {
            text: one.text(),
            words: Some(one.words()),
            send_id: one.send_id(),
            answers: one.answers(),
            mentions: one.mentions(),
            waited: Some(&one.id),
        };
        let earlier = self.earlier(thread)?;
        match self.start(&mut roster, bot, thread, &line, earlier) {
            Ok(_) => {}
            Err(Refused::Failed(error)) => return Err(error),
            Err(Refused::Asked(_, why)) => {
                self.tell_line(thread, one.row(), Some(&one.id))?;
                let mut failed = row("bot", "activity", None);
                let name = format!("queued message could not start — {why}");
                failed.insert("tool".into(), json!({ "name": name, "ok": false }));
                self.tell_line(thread, failed, None)?;
            }
            Err(Refused::Told(..)) => unreachable!("a turn is refused in words"),
        }
        self.tell_queues()
    }

    /// Called with the roster held, so nothing else changes the conversation between the checks and the first write.
    fn start(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        line: &Line<'_>,
        earlier: Earlier,
    ) -> Result<Box<RawValue>, Refused> {
        let record = roster.bot(id).expect("the caller found the bot").record()?;
        let extension = self.pi_extension.as_deref();
        let leaf = earlier.leaf.as_deref();
        let mut plan = admission::plan(
            &self.data,
            extension,
            &record,
            thread,
            &earlier.messages,
            leaf,
        )
        .map_err(|why| refused(StatusCode::NOT_IMPLEMENTED, why))?;
        let called = commands::called(line.text);
        let files = if called.is_empty() {
            HashMap::new()
        } else {
            let set = plan
                .launch
                .environment
                .iter()
                .find(|(name, _)| name == "HOME");
            let home = set.map(|(_, home)| home.clone().into());
            let home = home.or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
            skills::files(&self.data, &record, plan.library, home.as_deref(), &called)
        };
        let read = commands::expand(line.text, &files);
        let words = match line.words {
            Some(words) if read == line.text => words.to_owned(),
            _ => match answered(&earlier.messages, line.answers)? {
                Some(target) => replies::prompt(&read, target, &plan.person),
                None => read,
            },
        };
        plan.launch
            .system
            .push_str(&prompt::playbooks(line.text, &record));
        let named = roster.named(id, line.text, line.mentions);
        plan.launch.system.push_str(&prompt::out_of_reach(&named));
        let mut message = owners_row(line.text, line.answers, line.send_id);
        if let Some(waited) = line.waited {
            message.insert("queueId".into(), waited.into());
        }
        let turn = Turn {
            bot: id.to_owned(),
            thread: thread.to_owned(),
            id: engine::uuid(),
            asked: message["id"].as_str().expect("a row has an id").to_owned(),
            words,
            plan,
        };
        let at = message["at"].as_u64().expect("a row has a time");
        let cwd = turn.plan.launch.cwd.to_string_lossy().into_owned();
        let from = (&*cwd, turn.plan.moved, turn.plan.summary.as_deref());
        roster.start_turn(&self.data, id, thread, from, line.text, at)?;
        self.tell_line(thread, message, line.waited)?;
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
        Ok(answer)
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
    fn run(self: &Arc<Self>, turn: Turn) {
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
        self.drain();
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
            running.steering = Some(pi.steering());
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
            running.steering = None;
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
                let mut message = row("bot", "activity", None);
                message.insert("tool".into(), tool.clone().into());
                message.insert("turnId".into(), turn.id.as_str().into());
                message.insert("requestMessageId".into(), turn.asked.as_str().into());
                let id = message["id"].as_str().expect("a row has an id").to_owned();
                self.tell_line(&turn.thread, message, None)?;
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
        let mut message = row("bot", "text", None);
        message.insert("text".into(), words.into());
        message.insert("turnId".into(), turn.id.as_str().into());
        message.insert("itemId".into(), item.into());
        message.insert("requestMessageId".into(), turn.asked.as_str().into());
        heard.answer = message["id"].as_str().map(str::to_owned);
        self.tell_line(&turn.thread, message, None)?;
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
            let mut message = row("bot", "activity", None);
            message.insert(
                "tool".into(),
                json!({ "name": turn.plan.held.redact(&format!("error: {why}")), "ok": false }),
            );
            message.insert("turnId".into(), turn.id.as_str().into());
            message.insert("requestMessageId".into(), turn.asked.as_str().into());
            message.insert("turnTerminal".into(), true.into());
            message.insert("turnCompletedAt".into(), (now() as u64).into());
            message.insert("turnSucceeded".into(), succeeded.into());
            self.tell_line(thread, message, None)?;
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
