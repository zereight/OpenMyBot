//! A message the owner sends and the answer to it (server/routes/bot-messages.ts and `startTurn` in server/index.ts),
//! and Stop. One turn runs in a conversation at a time.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLockWriteGuard};
use std::thread;
use std::time::Duration;

use hyper::StatusCode;
use omb_gate::json::{cut_at, is_js_space};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::about::{self, About};
use crate::admission::{self, Plan};
use crate::browser;
use crate::check_work::Check;
use crate::commands;
use crate::engine::{self, Said, Steered, Steering, Usage};
use crate::followups::{self, Waiting};
use crate::goals::{self, Goal, StepEnd};
use crate::history;
use crate::lines;
use crate::live_step::{self, Draft};
use crate::mcp;
use crate::messages::Error;
use crate::missed_rules;
use crate::notifications::News;
use crate::own_automations::said_by;
use crate::pi_app;
use crate::preflight::{self, Cause, IncidentKey, LoopbackCheck};
use crate::prompt;
use crate::questions::{self, Question};
use crate::replies;
use crate::reply::{self, Reply};
use crate::roster::{Ended, Roster};
use crate::routes::{Refused, Server, asked_thread};
use crate::runner::{RunEnd, RunOf};
use crate::sessions::now;
use crate::skills;
use crate::stored;
use crate::teammates::{Asker, WorkEnd, WorkOf};
use crate::tidy;
use crate::tool_text;
use crate::unfinished;
use crate::usage_limit;
use crate::widget;
use crate::widgets::Press;

const GRACE: Duration = Duration::from_secs(5);
const CARD_SETTLE: u64 = 1_500;
/// `QUESTION_DISMISS_MESSAGE` in packages/phone-protocol/src/ask-question.ts.
const DISMISSED: &str =
    "The user closed this question without answering. Use your best judgment and continue.";

/// A question on the screen.
struct Shown {
    request: String,
    card: String,
}

#[derive(Default)]
pub struct Turns(Mutex<State>);

#[derive(Default)]
struct State {
    /// By conversation.
    running: HashMap<String, Running>,
    /// Held by whoever writes in a conversation, so one message is wholly dealt with before the next.
    gates: HashMap<String, Arc<Mutex<()>>>,
    closing: bool,
    /// When each bot last began to work.
    began: HashMap<String, f64>,
}

struct Ask {
    /// The card that shows it.
    card: String,
    at: u64,
    question: Question,
}

#[derive(Default)]
struct Running {
    bot: String,
    turn: String,
    /// The engine's process, only while it has not been waited for.
    pid: Option<u32>,
    steering: Option<Steering>,
    instance: String,
    /// The questions it waits for the owner's answer to, by what pi calls each.
    asks: HashMap<String, Ask>,
    stopped: bool,
    /// Who its bot is to the app's tools, and the secret that proves it.
    asker: Option<Asker>,
    token: String,
    attached: usize,
    rule: Option<String>,
    delivered: bool,
    deferred: bool,
}

impl Turns {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_running(&self, thread: &str) -> bool {
        self.state().running.contains_key(thread)
    }

    pub(crate) fn live(&self, thread: &str) -> Option<String> {
        let state = self.state();
        Some(state.running.get(thread)?.turn.clone())
    }

    /// `None` when nothing answers there; without a way in where the answer has none, or is being stopped.
    fn steering(&self, thread: &str) -> Option<Option<Steering>> {
        let state = self.state();
        let running = state.running.get(thread)?;
        Some(running.steering.clone().filter(|_| !running.stopped))
    }

    /// Something other than a turn works in the conversation, and holds it as one does.
    pub(crate) fn works_on(&self, thread: &str, bot: &str, instance: &str) {
        let running = Running {
            bot: bot.to_owned(),
            turn: engine::uuid(),
            instance: instance.to_owned(),
            ..Running::default()
        };
        self.state().running.insert(thread.to_owned(), running);
    }

    /// Names the process that works there now. False once it was stopped.
    pub(crate) fn holds(&self, thread: &str, pid: Option<u32>) -> bool {
        let mut state = self.state();
        let running = state.running.get_mut(thread);
        running.is_some_and(|running| {
            running.pid = pid;
            !running.stopped
        })
    }

    /// Says whether it was stopped.
    pub(crate) fn done_with(&self, thread: &str) -> bool {
        let running = self.state().running.remove(thread);
        running.is_none_or(|running| running.stopped)
    }

    pub(crate) fn gate(&self, thread: &str) -> Arc<Mutex<()>> {
        self.state()
            .gates
            .entry(thread.to_owned())
            .or_default()
            .clone()
    }

    pub fn any(&self) -> bool {
        !self.state().running.is_empty()
    }

    pub fn is_stopped(&self, thread: &str) -> bool {
        let state = self.state();
        state.closing
            || state
                .running
                .get(thread)
                .is_none_or(|running| running.stopped)
    }

    /// An automation's own turn runs there.
    pub fn is_run(&self, thread: &str) -> bool {
        let state = self.state();
        let asker = state
            .running
            .get(thread)
            .and_then(|running| running.asker.as_ref());
        asker.is_some_and(|asker| asker.run.is_some())
    }

    /// The handed work a turn there does.
    pub fn work_in(&self, thread: &str) -> Option<String> {
        let state = self.state();
        state.running.get(thread)?.asker.as_ref()?.work.clone()
    }

    /// Counts a file its turn attaches; false once it attached `most`.
    pub fn attaches(&self, thread: &str, most: usize) -> bool {
        let mut state = self.state();
        let running = state.running.get_mut(thread);
        running.is_some_and(|running| {
            running.attached += 1;
            running.attached <= most
        })
    }

    pub fn worked_since(&self, bot: &str, at: f64) -> bool {
        self.state()
            .began
            .get(bot)
            .is_some_and(|began| *began >= at)
    }

    pub fn works(&self, bot: &str) -> bool {
        self.answering(bot) > 0
    }

    /// The turn a secret was made for, while it runs.
    pub fn asker(&self, token: &str) -> Option<Asker> {
        let state = self.state();
        let mut running = state.running.values().filter(|running| !running.stopped);
        let running = running.find(|running| running.token == token)?;
        running.asker.clone()
    }

    pub fn rule_saved(&self, thread: &str) {
        if let Some(running) = self.state().running.get_mut(thread) {
            running.rule = None;
        }
    }

    pub fn mark_delivered(&self, thread: &str) {
        if let Some(running) = self.state().running.get_mut(thread) {
            running.delivered = true;
        }
    }

    pub fn mark_deferred(&self, thread: &str) {
        if let Some(running) = self.state().running.get_mut(thread) {
            running.deferred = true;
        }
    }

    pub fn turn_flags(&self, thread: &str) -> (bool, bool, bool) {
        let state = self.state();
        let Some(running) = state.running.get(thread) else {
            return (true, false, false);
        };
        (
            state.closing || running.stopped,
            running.delivered,
            running.deferred,
        )
    }

    pub fn closing(&self) -> bool {
        self.state().closing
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

const CUT: &str = "chat.notice.restartInterrupted";

fn cut_row(turn: &str, asked: &str) -> Map<String, Value> {
    let mut message = row("bot", "activity", None);
    let name = format!("error: {}", lines::line("en", CUT, &[]));
    message.insert(
        "tool".into(),
        json!({ "name": name, "ok": false, "nameCode": CUT }),
    );
    message.insert("turnId".into(), turn.into());
    message.insert("requestMessageId".into(), asked.into());
    message.insert("turnTerminal".into(), true.into());
    message.insert("turnCompletedAt".into(), (now() as u64).into());
    message.insert("turnSucceeded".into(), false.into());
    message
}

pub(crate) struct Turn {
    pub bot: String,
    pub thread: String,
    pub id: String,
    /// The owner's message this answers.
    asked: String,
    /// What Pi reads for it.
    pub words: String,
    plan: Plan,
    run: Option<RunOf>,
    work: Option<WorkOf>,
    /// The goal it is a turn of.
    goal: Option<Arc<Goal>>,
    pictures: Vec<Value>,
    /// Its message is in the conversation, and waits for the answer there.
    waits: bool,
    pub limited: u8,
    /// It took over from one the conversation's own model refused.
    backup: bool,
    /// What the answer before ran on, unless a line above already says that a backup took over from it.
    ran_before: Option<Value>,
    /// The check whose findings it fixes.
    fixes: Option<Arc<Check>>,
}

impl Turn {
    fn is_owners(&self) -> bool {
        (self.waits || self.limited > 0 || self.backup) && self.run.is_none() && self.goal.is_none()
    }

    /// Its words go to a chat or a bot elsewhere, so nothing here is news to the owner.
    fn told_elsewhere(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.reports_to.is_some())
            || self.work.as_ref().is_some_and(|work| work.given)
    }
}

/// What a run has said that is not yet settled.
#[derive(Default)]
struct Heard {
    /// The words since the last tool call, and the id they stream under, given at the first visible one.
    words: String,
    item: Option<String>,
    /// The last stored answer, which the end of the turn is marked on.
    answer: Option<String>,
    said: Option<String>,
    /// What a goal's turn says, which is shown only once the turn is over.
    private: Vec<String>,
    /// The tool calls that ended, and those of them that worked.
    counted: (u64, u64),
    draft: Draft,
    commands: HashMap<String, (Map<String, Value>, Vec<String>)>,
    /// The stored step of each tool call that has not ended.
    calls: HashMap<String, (String, Map<String, Value>)>,
    retried: bool,
}

impl Heard {
    /// Whether a second run could do something twice.
    fn has_begun(&self) -> bool {
        self.counted.0 > 0
            || !self.calls.is_empty()
            || self.answer.is_some()
            || !self.words.trim().is_empty()
    }
}

pub(crate) fn row(role: &str, kind: &str, parent: Option<&str>) -> Map<String, Value> {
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
    goal: bool,
    /// An answer to a question whose turn is over.
    late: bool,
    /// The press on a widget it is.
    press: Option<Press>,
    about: About,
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
            "mode",
            "widgetAction",
            "appMessage",
            "openPage",
            "pointed",
        ];
        if let Some(key) = asked.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                format!("a message with {key} is not ported to omb-server"),
            ));
        }
        let press = match &body["widgetAction"] {
            Value::Null => None,
            pressed => Some(Press::read(pressed).ok_or_else(Press::bad)?),
        };
        let text = asked.get("text").and_then(Value::as_str);
        let text = text
            .map(|text| text.trim_matches(is_js_space))
            .filter(|text| !text.is_empty() || press.is_some());
        let page = !body["appMessage"].is_null();
        if press.is_some() && page {
            return Err(wrong("send widgetAction or appMessage, not both"));
        }
        let given = |name: &str| !body[name].is_null();
        if (press.is_some() || page) && (given("openPage") || given("pointed")) {
            let why = "only a typed message can carry what the person pointed at or has open";
            return Err(wrong(why));
        }
        let text = match press {
            Some(_) => "",
            None if page => "",
            None => {
                let mut pointed = body["pointed"].as_array().into_iter().flatten();
                let comments = pointed.any(about::is_comment);
                text.or(comments.then_some(""))
                    .ok_or(wrong("text required"))?
            }
        };
        let goal = match asked.get("mode").map(|mode| mode.as_str()) {
            None | Some(Some("chat")) => false,
            Some(Some("goal")) => true,
            Some(_) => return Err(wrong("mode must be chat or goal")),
        };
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
        if goal && (press.is_some() || page || given("pointed")) {
            return Err(wrong("a goal is a plain typed message"));
        }
        if (press.is_some() || page) && asked.contains_key("followUp") {
            let why = "only a typed message can choose how it meets the running turn";
            return Err(wrong(why));
        }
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
            follow_up: if press.is_some() {
                FollowUp::Queue
            } else {
                follow_up
            },
            goal,
            late: false,
            press,
            about: About::default(),
        })
    }

    /// What Pi reads for it.
    fn words(&self, target: Option<&Value>, person: &str) -> String {
        let words = match (&self.about.words, target) {
            (Some(words), _) => words.clone(),
            (None, Some(target)) => replies::prompt(&self.text, target, person),
            (None, None) => self.text.clone(),
        };
        self.about.lead.clone() + &words
    }

    fn row(&self, target: Option<&Value>) -> Map<String, Value> {
        let answers = target.map(|target| &target["id"]);
        let mut row = owners_row(&self.text, answers, self.send_id.as_deref());
        row.extend(self.about.row.clone());
        row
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
    fn line(&self) -> Map<String, Value> {
        let mut row = owners_row(self.text(), self.answers(), self.send_id());
        row.extend(self.row());
        row.insert("queueId".into(), self.id.as_str().into());
        row
    }
}

/// The owner's line that starts a turn.
pub(crate) struct Line<'a> {
    pub text: &'a str,
    /// What Pi reads for it, where that is settled already.
    pub words: Option<&'a str>,
    /// What Pi reads before it.
    pub lead: &'a str,
    /// What its line in the conversation carries besides its words.
    pub row: Map<String, Value>,
    /// Nobody typed it, so it is no command.
    pub pressed: bool,
    pub send_id: Option<&'a str>,
    pub answers: Option<&'a Value>,
    pub mentions: Option<&'a Value>,
    pub waited: Option<&'a str>,
    /// The automation whose words these are.
    pub run: Option<&'a RunOf>,
    /// The handed work it is, or whose results it goes on with.
    pub work: Option<&'a WorkOf>,
    /// The app's own words, which the conversation does not show.
    pub unseen: bool,
    /// How many turns in a row, this one too, a usage limit has made start again.
    pub limited: u8,
    /// The turn the conversation's own model refused, which it takes over.
    pub refused: Option<&'a Turn>,
    /// The check whose findings it is to fix.
    pub fixes: Option<&'a Arc<Check>>,
    /// The goal whose turn it starts.
    pub goal: Option<&'a Arc<Goal>>,
    /// The owner's earlier message it stands in place of.
    pub instead_of: Option<&'a Value>,
}

impl<'a> Line<'a> {
    pub(crate) fn of(text: &'a str) -> Self {
        Self {
            text,
            words: None,
            lead: "",
            row: Map::new(),
            pressed: false,
            send_id: None,
            answers: None,
            mentions: None,
            waited: None,
            run: None,
            work: None,
            unseen: false,
            limited: 0,
            refused: None,
            fixes: None,
            goal: None,
            instead_of: None,
        }
    }
}

/// A conversation as it stands.
pub(crate) struct Earlier {
    pub messages: Vec<Value>,
    pub leaf: Option<String>,
}

fn queued(thread: &str, id: &str, reason: Option<&str>, picture: bool) -> Reply {
    let mut body = json!({ "ok": true, "queued": true, "queueId": id, "threadId": thread });
    if let Some(reason) = reason {
        body["reason"] = reason.into();
    }
    if picture {
        body["blockedBy"] = "images".into();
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
        let mut sent = Sent::read(body)?;
        let thread = asked_thread(&self.held_roster(), id, body, pinned)?;
        let gate = self.turns.gate(&thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let messages = self.earlier(&thread)?.messages;
        let waiting = self.waiting()?;
        let known = messages.iter().map(|one| one["sendId"].as_str());
        let mut known = known.chain(waiting.iter().map(Waiting::send_id));
        let again = sent.send_id.is_some() && known.any(|one| one == sent.send_id.as_deref());
        if !again && !sent.goal {
            let language = lines::language(&self.data);
            sent.about = About::read(&thread, &language, &messages, body)?;
        }
        if !body["appMessage"].is_null() {
            let (text, page) = sent.about.sent(&messages, &body["appMessage"])?;
            let key = format!("send:{thread}:{page}");
            if !self.apps.may(key, 20, 3_600_000.0, sent.send_id.as_deref()) {
                let why =
                    "This app has sent too many messages. Wait a while, or type your message.";
                return Err(refused(StatusCode::TOO_MANY_REQUESTS, why));
            }
            (sent.text, sent.answers) = (text, Some(page));
        }
        let Some(press) = sent.press.take() else {
            let reply = self.deliver(id, &thread, &sent)?;
            self.contexts_told(&thread, &sent.about.told)?;
            return Ok(reply);
        };
        let answer = Self::pressed(&messages, &mut sent, &press)?;
        let reply = self.deliver(id, &thread, &sent)?;
        self.contexts_told(&thread, &sent.about.told)?;
        let waiting = self.waiting()?;
        let same = |one: &&Waiting| one.thread == thread && one.answers() == sent.answers.as_ref();
        let queued = waiting.iter().rfind(same).map(|one| &*one.id);
        self.settle_press(&thread, &press, &answer, sent.send_id.as_deref(), queued)?;
        Ok(reply)
    }

    /// Words the press as the message it is.
    fn pressed(
        messages: &[Value],
        sent: &mut Sent,
        press: &Press,
    ) -> Result<widget::Answer, Refused> {
        let answer = press.answer(messages, sent.send_id.as_deref())?;
        let target = named(messages, Some(&press.message.as_str().into()));
        let target = target.expect("the press was read against it");
        let words = replies::pressed(&answer.text, target, &answer.label, &answer.action);
        sent.about.words = Some(words);
        sent.text.clone_from(&answer.text);
        sent.answers = Some(press.message.as_str().into());
        Ok(answer)
    }

    /// Called with the conversation's gate held.
    fn deliver(self: &Arc<Self>, id: &str, thread: &str, sent: &Sent) -> Result<Reply, Refused> {
        let mut refused_steer = false;
        loop {
            let mut roster = self.held_roster();
            if roster.bot(id).and_then(|bot| bot.has(thread)).is_none() {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "the target task no longer exists",
                ));
            }
            let earlier = self.earlier(thread)?;
            if let Some(known) = self.already_sent(id, thread, sent, &earlier.messages)? {
                return Ok(known);
            }
            if sent.goal {
                drop(roster);
                return self.set_goal(id, thread, &sent.text, sent.send_id.as_deref());
            }
            let target = if sent.late {
                let question = named(&earlier.messages, sent.answers.as_ref());
                if question.is_none_or(|question| settled(&question["card"])) {
                    let why = "this question has already been answered";
                    return Err(refused(StatusCode::CONFLICT, why));
                }
                question
            } else {
                answered(&earlier.messages, sent.answers.as_ref())?
            };
            let from_page = sent.about.row.contains_key("fromApp");
            let stops = followups::is_stop(&sent.text) && !sent.late && !from_page;
            let working = self.turns.is_running(thread)
                || self.goals.is_live(thread)
                || self.checks.is_live(thread);
            if stops && working {
                let stored = self.tell_line(thread, sent.row(target), None)?;
                drop(roster);
                self.interrupt(thread, None);
                return Ok(accepted(thread, &stored));
            }
            let Some(steering) = self.turns.steering(thread) else {
                let behind = self.owner_waits(thread)?;
                if behind || self.at_limit(id)? {
                    let reason = (!behind).then_some("capacity");
                    let reply = self.queue(id, thread, sent, target, reason, false)?;
                    drop(roster);
                    if behind {
                        let server = self.clone();
                        tokio::task::spawn_blocking(move || server.drain());
                    }
                    return Ok(reply);
                }
                let line = Line {
                    words: sent.about.words.as_deref(),
                    lead: &sent.about.lead,
                    row: sent.about.row.clone(),
                    pressed: sent.about.words.is_some(),
                    send_id: sent.send_id.as_deref(),
                    answers: sent.answers.as_ref(),
                    mentions: sent.mentions.as_ref(),
                    ..Line::of(&sent.text)
                };
                let stored = self.start(&mut roster, id, thread, &line, earlier)?;
                return Ok(accepted(thread, &stored));
            };
            if let Some(card) = self.asked_by_now(thread, sent) {
                let question = named(&earlier.messages, Some(&card.card.into()));
                let words = question.map(|question| {
                    let words = questions::typed(&question["card"], &sent.text);
                    (question, words)
                });
                if let Some((question, words)) = words
                    && self.tell_answer(&mut roster, thread, &card.request, "answer", &words)?
                {
                    let row = sent.row(Some(question));
                    let stored = self.tell_line(thread, row, None)?;
                    return Ok(accepted(thread, &stored));
                }
            }
            let steers = steering.is_some() && sent.follow_up == FollowUp::Steer && !refused_steer;
            let picture = steers && followups::has_picture(&sent.text);
            let Some(steering) = steering.filter(|_| steers && !picture) else {
                let reply = self.queue(id, thread, sent, target, None, picture)?;
                drop(roster);
                if sent.follow_up == FollowUp::Restart {
                    self.interrupt(thread, None);
                }
                return Ok(reply);
            };
            let person = self.person()?;
            let words = sent.words(target, &person);
            let mut row = sent.row(target);
            drop(roster);
            let steered = steering.send(&words);
            if steered == Steered::Refused {
                refused_steer = true;
                continue;
            }
            let mut roster = self.held_roster();
            if steered == Steered::Taken && !self.turns.is_running(thread) {
                let why = "the running turn ended before the steered message could be recorded";
                return Err(refused(StatusCode::CONFLICT, why));
            }
            row.insert("steered".into(), true.into());
            let stored = self.steered(&mut roster, id, thread, row, None)?;
            let body =
                json!({ "ok": true, "steered": true, "threadId": thread, "message": stored });
            return Ok(reply::json(StatusCode::ACCEPTED, &body));
        }
    }

    /// The owner says an earlier message again, in other words or the same: a branch beside it, answered from where it
    /// was said (`/messages/:id/edit` in server/routes/bot-messages.ts).
    pub(crate) fn say_again(
        self: &Arc<Self>,
        id: &str,
        message: &str,
        body: &Value,
        pinned: bool,
    ) -> Result<Reply, Refused> {
        let known = |key: &&String| !["text", "threadId", "sendId"].contains(&key.as_str());
        if let Some(key) = body.as_object().and_then(|body| body.keys().find(known)) {
            return Err(refused(
                StatusCode::NOT_IMPLEMENTED,
                format!("an edited message with {key} is not ported to omb-server"),
            ));
        }
        let mut sent = Sent::read(body)?;
        let thread = asked_thread(&self.held_roster(), id, body, pinned)?;
        let gate = self.turns.gate(&thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        if roster.bot(id).and_then(|bot| bot.has(&thread)).is_none() {
            return Err(refused(StatusCode::NOT_FOUND, "no such task"));
        }
        let earlier = self.earlier(&thread)?;
        let source = named(&earlier.messages, Some(&message.into())).cloned();
        let source = source.filter(|one| one["role"] == "user" && one["kind"] == "text");
        let why = "only user messages can be edited";
        let source = source.ok_or_else(|| refused(StatusCode::NOT_FOUND, why))?;
        sent.answers = source.get("replyToId").cloned();
        let same = |one: &&Value| sent.send_id.as_deref() == one["sendId"].as_str();
        let known = earlier.messages.iter().find(same);
        if let Some(known) = known.filter(|_| sent.send_id.is_some()) {
            if known["text"] != *sent.text
                || known["parentId"] != source["parentId"]
                || known["replyToId"] != source["replyToId"]
            {
                let why = "sendId already belongs to another message";
                return Err(refused(StatusCode::CONFLICT, why));
            }
            let body = json!({ "ok": true, "message": known });
            return Ok(reply::json(StatusCode::ACCEPTED, &body));
        }
        if self.turns.is_running(&thread) || self.goals.is_live(&thread) {
            let why = "the thread is working — stop it before editing";
            let body = json!({ "error": why, "errorKey": "serverError.chat.busyEdit" });
            return Err(Refused::Told(StatusCode::CONFLICT, body));
        }
        let line = Line {
            send_id: sent.send_id.as_deref(),
            answers: sent.answers.as_ref(),
            instead_of: Some(&source),
            ..Line::of(&sent.text)
        };
        let stored = self.start(&mut roster, id, &thread, &line, earlier)?;
        let body = json!({ "ok": true, "message": stored });
        Ok(reply::json(StatusCode::ACCEPTED, &body))
    }

    pub(crate) fn held_roster(&self) -> RwLockWriteGuard<'_, Roster> {
        self.roster.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn person(&self) -> Result<String, Error> {
        let config = stored::read(&self.data, "config.json")?.unwrap_or_else(|| "{}".into());
        Ok(admission::person_of(&stored::lossy(&config)?))
    }

    pub(crate) fn earlier(&self, thread: &str) -> Result<Earlier, Error> {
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
            let card = answers.is_some_and(|id| {
                let question = messages.iter().find(|one| one["id"] == *id);
                question.is_some_and(|one| !one["card"]["requestId"].is_null())
            });
            let said = sent.answers.as_ref().and_then(Value::as_str);
            let same = text == sent.text && (answers == said || (card && said.is_none()));
            same.then_some(()).ok_or_else(|| {
                let why = if sent.late {
                    "this question already has a different recorded answer"
                } else {
                    "sendId already belongs to another message"
                };
                refused(StatusCode::CONFLICT, why)
            })
        };
        if let Some(message) = messages.iter().find(|one| one["sendId"] == **send) {
            if (message["channelMode"] == "goal") != sent.goal {
                let why = "sendId already belongs to another message";
                return Err(refused(StatusCode::CONFLICT, why));
            }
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
        Ok(Some(queued(thread, &known.id, None, known.is_blocked())))
    }

    fn waiting(&self) -> Result<Vec<Waiting>, Error> {
        self.messages.snapshot(followups::waiting)
    }

    /// Whether a message of the owner's waits to be answered there.
    pub(crate) fn owner_waits(&self, thread: &str) -> Result<bool, Error> {
        let waiting = self.waiting()?;
        let mut here = waiting.iter().filter(|one| one.thread == thread);
        Ok(here.any(Waiting::is_owners))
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

    pub(crate) fn at_limit(&self, bot: &str) -> Result<bool, Error> {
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
        picture: bool,
    ) -> Result<Reply, Refused> {
        let id = engine::uuid();
        let person = self.person()?;
        let words = sent.words(target, &person);
        let mut said = json!({
            "messageId": id,
            "text": sent.text,
            "prompt": words,
            "lead": sent.about.lead,
            "queuedAt": now() as u64,
            "first": true,
        });
        for (name, value) in &sent.about.row {
            said[name] = value.clone();
        }
        let more = [
            ("replyToId", target.map(|target| target["id"].clone())),
            ("sendId", sent.send_id.as_deref().map(Value::from)),
            ("mentions", sent.mentions.clone()),
            ("reason", reason.map(Value::from)),
            ("blockedBy", picture.then(|| "images".into())),
        ];
        for (name, value) in more {
            if let Some(value) = value {
                said[name] = value;
            }
        }
        self.messages
            .write(|database| followups::add(database, bot, thread, &said))?;
        self.tell_queues()?;
        Ok(queued(thread, &id, reason, picture))
    }

    /// Stores a line where the conversation stands and tells the clients.
    pub(crate) fn tell_line(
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
        self.reopen_press(thread, queued)?;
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
        let running = self.turns.is_running(&thread);
        if running && waiting.iter().any(Waiting::has_picture) {
            let body =
                json!({ "ok": true, "queued": true, "threadId": thread, "blockedBy": "images" });
            return Ok(reply::json(StatusCode::OK, &body));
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
            let mut row = one.line();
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
            words: Some(&one.words()[one.lead().len()..]),
            lead: one.lead(),
            pressed: one.row().contains_key("fromApp"),
            row: one.row(),
            send_id: one.send_id(),
            answers: one.answers(),
            mentions: one.mentions(),
            waited: Some(&one.id),
            ..Line::of(one.text())
        };
        let earlier = self.earlier(thread)?;
        match self.start(&mut roster, bot, thread, &line, earlier) {
            Ok(_) => {}
            Err(Refused::Failed(error)) => return Err(error),
            Err(Refused::Asked(_, why)) => {
                self.tell_line(thread, one.line(), Some(&one.id))?;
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
    pub(crate) fn start(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        line: &Line<'_>,
        earlier: Earlier,
    ) -> Result<Box<RawValue>, Refused> {
        let mut record = roster.bot(id).expect("the caller found the bot").record()?;
        let extension = self.pi_extension.as_deref();
        let mut leaf = earlier.leaf.as_deref();
        if let Some(replaced) = line.instead_of {
            leaf = replaced["parentId"].as_str();
            let tasks = record["tasks"].as_array_mut().into_iter().flatten();
            for task in tasks.filter(|task| task["threadId"] == *thread) {
                task["rewound"] = true.into();
            }
        }
        let switch = self.backup_for(&record, thread);
        if let Some(switch) = &switch {
            let tasks = record["tasks"].as_array_mut().into_iter().flatten();
            for task in tasks.filter(|task| task["threadId"] == *thread) {
                task["modelSelection"] = switch.selection.clone();
            }
        }
        let mut plan = admission::plan(
            &self.data,
            extension,
            &record,
            thread,
            &earlier.messages,
            leaf,
        )
        .map_err(|why| refused(StatusCode::NOT_IMPLEMENTED, why))?;
        let outside = line.run.is_some_and(|run| run.trigger == "webhook");
        let outside = outside || line.work.is_some() || line.unseen || line.pressed;
        let called = commands::called(if outside { "" } else { line.text });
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
        let read = match outside || line.goal.is_some() {
            true => read,
            false => commands::built_in(&read).unwrap_or(read),
        };
        let own_note = line.run.filter(|_| line.work.is_none());
        let read = own_note.map_or_else(String::new, Self::run_note) + &read;
        let words = match line.words {
            Some(words) if read == line.text => words.to_owned(),
            _ => match named(&earlier.messages, line.answers) {
                Some(target) => replies::prompt(&read, target, &plan.person),
                None => read,
            },
        };
        let (words, pictures) = match line.refused {
            Some(refused) => (words, refused.pictures.clone()),
            None if line.work.is_some() || line.unseen => (words, Vec::new()),
            None => self
                .pictures(&words)
                .map_err(|(status, why)| refused(status, why))?,
        };
        let own = !outside && line.run.is_none() && line.goal.is_none() && tidy::is_on(&record);
        let reminder = match own {
            true => missed_rules::take(&self.data, id, now())?,
            false => String::new(),
        };
        let words = reminder + line.lead + &words;
        plan.launch
            .system
            .push_str(&prompt::playbooks(line.text, &record));
        let named = roster.named(id, line.text, line.mentions);
        plan.launch.system.push_str(&self.teammates(roster, id));
        plan.launch.system.push_str(&prompt::tagged(&named));
        plan.launch.agents = (self.port, format!("{}{}", engine::uuid(), engine::uuid()));
        if let Some(gate) = &self.mcp_gate {
            let config = pi_app::config_file(&self.data)
                .map_err(|why| refused(StatusCode::INTERNAL_SERVER_ERROR, why))?;
            let results = self.data.join("tool-results").join(thread);
            plan.launch.servers = mcp::given(&config, &record, gate, &results);
        }
        plan.launch.browser = self.browser.mounts(&self.data, &record);
        if plan.launch.browser {
            plan.launch
                .system
                .push_str(browser::TOLD["prompt"].as_str().expect("the file has it"));
        }
        let mut message = match line.work {
            None if !line.unseen && line.goal.is_none() => {
                let mut own = owners_row(line.text, line.answers, line.send_id);
                own.extend(line.row.clone());
                own
            }
            work => work.and_then(|work| work.shown.clone()).unwrap_or_else(|| {
                let mut unseen = row("user", "text", None);
                let asked = earlier.messages.iter().rfind(|one| one["role"] == "user");
                let asked = asked.and_then(|asked| asked["id"].as_str());
                if let Some(asked) = line.goal.map(|goal| &*goal.asked).or(asked) {
                    unseen.insert("id".into(), asked.into());
                }
                unseen
            }),
        };
        let hidden = line.unseen || line.goal.is_some();
        let shown = !hidden && line.work.is_none_or(|work| work.shown.is_some());
        if let Some(run) = line.run {
            plan.launch.system.push_str(&Self::run_prompt(run));
            if line.work.is_none() {
                message.insert("automated".into(), true.into());
            }
        }
        if let Some(waited) = line.waited {
            message.insert("queueId".into(), waited.into());
        }
        let ran_before = ran_last(&history::open_path(&earlier.messages, leaf)).cloned();
        let mut turn = Turn {
            bot: id.to_owned(),
            thread: thread.to_owned(),
            id: engine::uuid(),
            asked: message["id"].as_str().expect("a row has an id").to_owned(),
            words,
            plan,
            run: line.run.cloned(),
            work: line.work.cloned(),
            goal: line.goal.cloned(),
            pictures,
            waits: shown && line.work.is_none(),
            limited: line.limited,
            backup: line.refused.is_some(),
            ran_before,
            fixes: line.fixes.cloned(),
        };
        let at = message["at"].as_u64().expect("a row has a time");
        let cwd = turn.plan.launch.cwd.to_string_lossy().into_owned();
        let from = (&*cwd, turn.plan.moved, turn.plan.summary.as_deref());
        if line.instead_of.is_some() {
            roster.mark_rewound(&self.data, id, thread)?;
        }
        let set = line.goal.map(|goal| &*goal.text).unwrap_or(line.text);
        let first = line.goal.is_none_or(|goal| goal.is_first_turn());
        if line.run.is_none() && line.work.is_none() && !line.unseen && first {
            roster.start_turn(&self.data, id, thread, from, set, at)?;
        } else {
            let own = line.run.filter(|run| run.reports_to.is_some());
            let own = own.map(|run| run.id.as_str());
            roster.start_run(&self.data, id, thread, from, own, at)?;
        }
        if turn.is_owners() {
            let kept = json!({ "turnId": turn.id, "asked": turn.asked });
            roster.answering(&self.data, id, thread, &kept)?;
        }
        if shown {
            match line.instead_of {
                None => drop(self.tell_line(thread, message, line.waited)?),
                Some(replaced) => {
                    message.insert("parentId".into(), replaced["parentId"].clone());
                    let stored = self.messages.append(thread, &message)?;
                    self.said(thread, &stored);
                }
            }
            if turn.waits {
                self.mark(thread, &turn.asked, &[("requestPending", true.into())])?;
            }
        }
        if let Some(switch) = &switch
            && self.tell_backup(thread, switch)?
        {
            turn.ran_before = None;
        }
        let answer = self.messages.message(thread, &turn.asked)?;
        let answer = answer.unwrap_or_else(|| "null".into());
        let answer = RawValue::from_string(answer).map_err(Error::Json)?;

        let running = Running {
            bot: turn.bot.clone(),
            turn: turn.id.clone(),
            instance: turn.plan.instance.clone(),
            asker: Some(Asker {
                bot: turn.bot.clone(),
                thread: turn.thread.clone(),
                turn: turn.id.clone(),
                work: turn.work.as_ref().map(|work| work.id.clone()),
                run: turn.run.clone(),
                asked: set.to_owned(),
                cwd: cwd.clone(),
            }),
            token: turn.plan.launch.agents.1.clone(),
            rule: own.then(|| missed_rules::stated(line.text)).flatten(),
            ..Running::default()
        };
        {
            let mut state = self.turns.state();
            state.running.insert(thread.to_owned(), running);
            state.began.insert(id.to_owned(), now());
        }
        if line.fixes.is_none() {
            self.leave_check(roster, id, thread);
        }
        roster.work(id, thread, true);
        let server = self.clone();
        tokio::task::spawn_blocking(move || server.run(turn));
        self.tell_thread(roster.bot(id).expect("a change keeps the bot"), thread)?;
        Ok(answer)
    }

    /// A Stop that names a turn stops that one only: the next is not what the person saw.
    pub(crate) fn interrupt(self: &Arc<Self>, thread: &str, turn: Option<&str>) -> Reply {
        let named = |running: &Running| turn.is_none_or(|turn| running.turn == turn);
        let other = self
            .turns
            .state()
            .running
            .get(thread)
            .is_some_and(|running| !named(running));
        let goal = !other && self.stop_goal(thread);
        let check = !other && self.checks.stop(thread);
        let mut state = self.turns.state();
        let running = state.running.get_mut(thread);
        let Some(running) = running.filter(|running| named(running)) else {
            if goal || check {
                return reply::json(StatusCode::OK, &json!({ "ok": true }));
            }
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
        self.runtime_of(&turn.plan.instance, &turn.thread, &turn.id, kind, more);
    }

    fn runtime_of(&self, instance: &str, thread: &str, turn: &str, kind: &str, more: Value) {
        let mut event = Map::new();
        static EVENTS: AtomicU64 = AtomicU64::new(0);
        let number = EVENTS.fetch_add(1, Ordering::Relaxed);
        let id = format!("ev-{}-{number}", now() as u64);
        event.insert("eventId".into(), id.into());
        event.insert("provider".into(), "piAgent".into());
        event.insert("providerInstanceId".into(), instance.into());
        event.insert("threadId".into(), thread.into());
        event.insert("turnId".into(), turn.into());
        event.insert("createdAt".into(), iso(now()).into());
        event.insert("type".into(), kind.into());
        if let Value::Object(more) = more {
            event.extend(more);
        }
        self.events
            .tell(&json!({ "kind": "runtime", "event": event }));
    }

    fn run(self: &Arc<Self>, turn: Turn) {
        self.runtime(&turn, "turn.started", json!({}));
        let mut heard = Heard::default();
        let mut session = None;
        let launch = &turn.plan.launch;
        if launch.own_folder {
            let _ = engine::private_dir(&launch.cwd);
        }
        let watched = self.watch_folder(&turn.bot, &turn.thread, &launch.cwd);
        let target = preflight::loopback_target(launch.agent_dir.as_deref(), &launch.provider);
        let target_label = target.as_ref().map(|(host, port)| format!("{host}:{port}"));
        let delay = preflight::retry_delay();
        let mut preflight_retried = false;
        let mut outcome = match &target {
            Some(addr) => {
                match preflight::check_loopback(addr, delay, || self.turns.is_stopped(&turn.thread))
                {
                    LoopbackCheck::Connected | LoopbackCheck::RecoveredAfterRetry => {
                        if let Some(label) = target_label.as_deref() {
                            self.preflight.clear_target(label);
                        }
                        self.memory.turn_starts(&self.data, &turn.bot);
                        let res = self.ask(&turn, &mut heard, &mut session);
                        self.memory.turn_ends(&self.data, &turn.bot, &turn.thread);
                        res
                    }
                    LoopbackCheck::Refused => {
                        preflight_retried = true;
                        let label = target_label.as_deref().unwrap_or("127.0.0.1");
                        Err(format!("ECONNREFUSED: cannot connect to {label}"))
                    }
                    LoopbackCheck::Stopped => Err("stopped".into()),
                }
            }
            None => {
                self.memory.turn_starts(&self.data, &turn.bot);
                let res = self.ask(&turn, &mut heard, &mut session);
                self.memory.turn_ends(&self.data, &turn.bot, &turn.thread);
                res
            }
        };
        if let Err(ref why) = outcome
            && !preflight_retried
            && !heard.has_begun()
            && !heard.retried
            && !self.turns.is_stopped(&turn.thread)
            && preflight::classify(why, now() as i64) == Some(Cause::ConnectionRefused)
            && preflight::wait_interruptible(delay, || self.turns.is_stopped(&turn.thread))
        {
            self.memory.turn_starts(&self.data, &turn.bot);
            outcome = self.ask(&turn, &mut heard, &mut session);
            self.memory.turn_ends(&self.data, &turn.bot, &turn.thread);
        }
        let watched = watched.and_then(|watched| watched.turn_ended(&turn.thread, &turn.id));
        let (stopped, rule) = {
            let mut state = self.turns.state();
            let running = state.running.get_mut(&turn.thread);
            running.map_or((true, None), |running| {
                (running.stopped, running.rule.take())
            })
        };
        let raw_error = outcome.as_ref().err().cloned();
        if let Some(rule) = rule.filter(|_| !stopped && raw_error.is_none()) {
            let said = turn.plan.held.redact(&rule);
            if let Err(error) = missed_rules::keep(&self.data, &turn.bot, &said, now()) {
                eprintln!("omb-server: a rule for {} was not kept: {error}", turn.bot);
            }
        }
        if !stopped && raw_error.is_none() {
            if let Some(label) = target_label.as_deref() {
                self.preflight.clear_target(label);
            }
            self.preflight
                .clear_model(&turn.plan.instance, &launch.provider, &launch.model);
        }
        let model = format!("{}/{}", launch.provider, launch.model);
        let refused = raw_error
            .as_deref()
            .filter(|_| !stopped)
            .is_some_and(|why| {
                self.backups
                    .refused((turn.plan.instance.clone(), model), why)
            });
        let takes_over = refused
            && turn.is_owners()
            && !turn.backup
            && !heard.has_begun()
            && self
                .roster()
                .bot(&turn.bot)
                .and_then(|bot| bot.record().ok())
                .is_some_and(|record| self.backup_for(&record, &turn.thread).is_some());
        let classified = raw_error
            .as_deref()
            .filter(|_| !stopped)
            .and_then(|why| preflight::classify(why, now() as i64));
        let suppress_notify = match (classified, takes_over) {
            (Some(cause), false) => {
                let key = IncidentKey::of(
                    cause,
                    target_label.as_deref(),
                    &turn.plan.instance,
                    &launch.provider,
                    &launch.model,
                );
                !self.preflight.record_failure(key)
            }
            _ => false,
        };
        let shown_error = match (raw_error.as_deref(), classified) {
            (Some(raw), Some(cause)) if !stopped => Some(preflight::format_with_guidance(
                &lines::language(&self.data),
                cause,
                target_label.as_deref(),
                raw,
            )),
            (Some(raw), _) => Some(raw.to_owned()),
            (None, _) => None,
        };
        let calls = heard.counted;
        if turn.goal.is_some() {
            let mut words = std::mem::take(&mut heard.words);
            if stopped {
                goals::drop_cut_mark(&mut words);
            }
            heard.private.push(words);
        }
        let private = heard.private.join("\n");
        let settled = self.settle(
            &turn,
            heard,
            session.as_deref(),
            outcome,
            shown_error.as_deref(),
            stopped,
            takes_over,
            suppress_notify,
        );
        let said = settled.unwrap_or_else(|error| {
            eprintln!("omb-server: storing the turn of {}: {error}", turn.thread);
            let mut roster = self.roster.write().unwrap_or_else(PoisonError::into_inner);
            roster.work(&turn.bot, &turn.thread, false);
            self.turns.state().running.remove(&turn.thread);
            None
        });
        self.browser.turn_ended(&self.data, &turn.thread, &turn.id);
        let said = said.as_deref().unwrap_or_default();
        let error = shown_error.map(|error| turn.plan.held.redact(&error));
        let error = error.as_deref();
        let work = turn.work.as_ref().map_or(&*turn.id, |work| &*work.id);
        self.work_ended(
            work,
            &WorkEnd {
                said,
                stopped,
                error,
                calls,
            },
        );
        if let Some(run) = &turn.run {
            let ended = RunEnd {
                said,
                stopped,
                error,
                hands_on: self.awaits_teammates(Some(work), &turn.id),
                no_retry: classified.is_some(),
                suppress_notify,
            };
            self.run_ended(run, &ended);
        }
        let taken_over = takes_over
            && self.take_over(&turn).unwrap_or_else(|refused| {
                let why = said_by(refused);
                eprintln!("omb-server: no backup took over {}: {why}", turn.thread);
                false
            });
        let again = (turn.is_owners() && error.is_some() && !stopped && !taken_over)
            .then_some(turn.limited + 1);
        if let Err(error) = self.limit_after_turn(&turn.bot, &turn.thread, again) {
            eprintln!(
                "omb-server: {} does not wait for its usage limit: {error}",
                turn.thread
            );
        }
        if let Some(watched) = watched {
            watched.finish();
        }
        self.report_automations();
        self.drain();
        self.start_work();
        let error = error.map(str::to_owned);
        let error = error.or_else(|| stopped.then(|| "it was stopped".to_owned()));
        if let Some(goal) = &turn.goal {
            goal.turn_ended(StepEnd {
                said: private,
                error,
            });
        } else if let Some(check) = &turn.fixes {
            check.turn_ended(StepEnd {
                said: said.to_owned(),
                error,
            });
        } else if let Some(check) = self.checks.begun_by(&turn.thread, &turn.id) {
            self.check_answer(&check);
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
            self.held_roster()
                .opened(
                    &self.data,
                    &turn.bot,
                    &turn.thread,
                    (&turn.plan.instance, &opened),
                )
                .map_err(|error| format!("the session could not be kept: {error}"))?;
            *session = Some(opened);
            let text = match &turn.plan.preamble {
                Some(preamble) => history::after(preamble, &turn.words),
                None => turn.words.clone(),
            };
            let text = format!("{}\n\n{text}", turn.plan.clock);
            let mut usage = pi.prompt(&text, &turn.pictures, |said| {
                self.hear(turn, heard, said)
                    .map_err(|error| format!("the turn could not be stored: {error}"))
            })?;
            let (stopped, delivered, deferred) = self.turns.turn_flags(&turn.thread);
            let work = turn.work.as_ref().map(|work| work.id.as_str());
            if turn.goal.is_none()
                && !stopped
                && !deferred
                && !self.awaits_teammates(work, &turn.id)
            {
                let extra_pgids = pi.tracked_pgids();
                let max_age = pi.started_at().elapsed().as_secs().saturating_add(2);
                let children =
                    unfinished::live_children(pi.id(), &extra_pgids, &pi.mcp_pids(), max_age);
                let empty_reply =
                    heard.words.trim().is_empty() && heard.said.is_none() && !delivered;
                if let Some(signal) = unfinished::Signal::of(children, empty_reply)
                    && !self.turns.is_stopped(&turn.thread)
                {
                    self.keep_words(turn, heard)
                        .map_err(|error| format!("the turn could not be stored: {error}"))?;
                    let nudge = unfinished::nudge_prompt(&signal);
                    let more = pi.prompt(&nudge, &[], |said| {
                        self.hear(turn, heard, said)
                            .map_err(|error| format!("the turn could not be stored: {error}"))
                    })?;
                    usage.merge(more);
                }
            }
            Ok(usage)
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
                if self.goals.is_live(&turn.thread) || turn.goal.is_some() {
                    return Ok(());
                }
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
            Said::Thinking => self.runtime(
                turn,
                "content.delta",
                json!({ "streamKind": "reasoning_text", "delta": "" }),
            ),
            Said::Drafting { call, name } => {
                heard.draft = Draft::of(call, name);
                if let Some(progress) = heard.draft.progress() {
                    self.runtime(turn, "turn.progress", progress);
                }
            }
            Said::Drafted(delta) => {
                if heard.draft.grew(&turn.plan.held, delta)
                    && let Some(progress) = heard.draft.progress()
                {
                    self.runtime(turn, "turn.progress", progress);
                }
            }
            Said::Summarizing(active) => {
                self.runtime(turn, "context.summarizing", json!({ "active": active }));
            }
            Said::Retrying {
                attempt,
                delay,
                why,
            } => {
                heard.retried = true;
                let why = turn.plan.held.redact(why);
                let more =
                    json!({ "attempt": attempt, "delayMs": delay, "reason": cut_at(&why, 200) });
                self.runtime(turn, "turn.retrying", more);
            }
            Said::ToolOutput { call, result } => {
                let Some((step, told)) = heard.commands.get_mut(call) else {
                    return Ok(());
                };
                let output = result["content"][0]["text"].as_str().unwrap_or_default();
                let tail = live_step::tail(&turn.plan.held, output);
                if tail.is_empty() || tail == *told {
                    return Ok(());
                }
                let mut progress = step.clone();
                progress.insert("itemId".into(), call.into());
                progress.insert("tail".into(), json!(tail));
                *told = tail;
                self.runtime(turn, "turn.progress", progress.into());
            }
            Said::ToolStarted { call, name, args } => {
                self.keep_words(turn, heard)?;
                let step = args.and_then(|args| live_step::step(&turn.plan.held, name, args));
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
                if let Some(step) = &step {
                    tool.insert("step".into(), step.clone().into());
                    event["step"] = step.clone().into();
                }
                self.runtime(turn, "item.started", event);
                if let Some(step) = step.filter(|step| step["activity"] == "command") {
                    heard.commands.insert(call.to_owned(), (step, Vec::new()));
                }
                let mut message = row("bot", "activity", None);
                message.insert("tool".into(), tool.clone().into());
                message.insert("turnId".into(), turn.id.as_str().into());
                message.insert("requestMessageId".into(), turn.asked.as_str().into());
                let id = message["id"].as_str().expect("a row has an id").to_owned();
                self.tell_line(&turn.thread, message, None)?;
                heard.calls.insert(call.to_owned(), (id, tool));
            }
            Said::ToolEnded { call, ok, result } => {
                heard.commands.remove(call);
                heard.counted.0 += 1;
                heard.counted.1 += u64::from(ok);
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
            Said::Asked { request, frame } => {
                self.keep_words(turn, heard)?;
                self.turns.mark_delivered(&turn.thread);
                match Question::of(frame, &turn.plan.held) {
                    Some(question) => self.show_question(turn, request, question)?,
                    None => self.approve(turn, request, frame)?,
                }
            }
        }
        Ok(())
    }

    /// At full access, the one level that runs here, nothing pi may do waits for the owner.
    fn approve(&self, turn: &Turn, request: &str, frame: &Value) -> Result<(), Error> {
        let steering = self.turns.steering(&turn.thread).flatten();
        let yes = Some(("confirmed", true.into()));
        if steering.is_some_and(|steering| steering.answer(request, yes).is_ok()) {
            let tool = frame["title"].as_str().unwrap_or("pi");
            let tool = turn.plan.held.redact(cut_at(tool, 120));
            let mut message = row("bot", "activity", None);
            let name = format!("approved {tool} (full access): {tool}");
            message.insert("tool".into(), json!({ "name": name, "ok": true }));
            self.tell_line(&turn.thread, message, None)?;
        }
        Ok(())
    }

    fn show_question(&self, turn: &Turn, request: &str, question: Question) -> Result<(), Error> {
        let (options, questions) = (json!(question.labels()), question.questions());
        let asked = question.text.clone();
        let mut event = json!({
            "requestId": request,
            "requestType": "question",
            "tool": question.text,
            "summary": question.text,
        });
        let mut card = json!({
            "title": "Your bot has a question",
            "subtitle": question.text,
            "options": options,
            "requestId": request,
            "requestType": "question",
        });
        if let Some(questions) = questions {
            card["questionRequest"] = json!({ "version": 1, "questions": questions });
            event["choices"] = options;
            event["questions"] = questions;
        }
        let mut message = row("bot", "options", None);
        message.insert("card".into(), card);
        let card = message["id"].as_str().expect("a row has an id").to_owned();
        let mut roster = self.held_roster();
        {
            let mut state = self.turns.state();
            let running = state.running.get_mut(&turn.thread);
            let running = running.expect("a turn stays listed until it settles");
            let ask = Ask {
                card: card.clone(),
                at: message["at"].as_u64().expect("a row has a time"),
                question,
            };
            running.asks.insert(request.to_owned(), ask);
        }
        self.runtime(turn, "request.opened", event);
        self.tell_line(&turn.thread, message, None)?;
        roster.ask(&turn.bot, &turn.thread, true);
        let bot = roster.bot(&turn.bot).expect("a bot at work is not deleted");
        self.tell_thread(bot, &turn.thread)?;
        if let Some(run) = &turn.run {
            self.run_asks(run, &turn.thread, &card, Some(&asked))?;
        }
        self.notify(News::Question, bot, &turn.thread, &asked, &[])
    }

    /// The one question the turn waits on, when the owner's words answer it as a tap on the card would (`typed` in
    /// server/host/ask-cards.ts). One that opened while they typed is not what they answer.
    fn asked_by_now(&self, thread: &str, sent: &Sent) -> Option<Shown> {
        let attached = ["<attached-image", "<attached-file"];
        let about = !sent.about.row.is_empty();
        if about
            || sent.late
            || sent.answers.is_some()
            || attached.iter().any(|tag| sent.text.contains(tag))
        {
            return None;
        }
        let state = self.turns.state();
        let asks = &state.running.get(thread)?.asks;
        let (request, ask) = asks.iter().next().filter(|_| asks.len() == 1)?;
        (now() as u64 >= ask.at + CARD_SETTLE).then(|| Shown {
            request: request.clone(),
            card: ask.card.clone(),
        })
    }

    /// Tells the running turn what the owner said to its question. False where no turn waits for it.
    fn tell_answer(
        &self,
        roster: &mut Roster,
        thread: &str,
        request: &str,
        behavior: &str,
        words: &str,
    ) -> Result<bool, Error> {
        let (ask, steering, bot, instance, turn, more, run) = {
            let mut state = self.turns.state();
            let Some(running) = state.running.get_mut(thread) else {
                return Ok(false);
            };
            let steering = running.steering.clone().filter(|_| !running.stopped);
            let (Some(steering), Some(ask)) = (steering, running.asks.remove(request)) else {
                return Ok(false);
            };
            let of = (running.bot.clone(), running.instance.clone());
            let more = !running.asks.is_empty();
            (
                ask,
                steering,
                of.0,
                of.1,
                running.turn.clone(),
                more,
                running.asker.as_ref().and_then(|asker| asker.run.clone()),
            )
        };
        let told = if behavior == "deny" {
            None
        } else {
            ask.question.told(words)
        };
        let told = told.map(|told| ("value", told.into()));
        if steering.answer(request, told).is_err() {
            return Ok(false);
        }
        self.runtime_of(
            &instance,
            thread,
            &turn,
            "request.resolved",
            json!({ "requestId": request, "behavior": behavior, "source": "user" }),
        );
        let said = Some(words).filter(|words| behavior == "answer" && !words.is_empty());
        self.settle_card(thread, &ask.card, behavior, said)?;
        if let Some(run) = &run {
            self.run_asks(run, thread, &ask.card, None)?;
        }
        roster.ask(&bot, thread, more);
        self.tell_thread(
            roster.bot(&bot).expect("a bot at work is not deleted"),
            thread,
        )?;
        Ok(true)
    }

    fn settle_card(
        &self,
        thread: &str,
        id: &str,
        answered: &str,
        words: Option<&str>,
    ) -> Result<(), Error> {
        let Some(message) = self.messages.message(thread, id)? else {
            return Ok(());
        };
        let message: Value = stored::lossy(&message)?;
        let mut card = message["card"].clone();
        if let Some(card) = card.as_object_mut() {
            card.insert("answeredBy".into(), json!({ "kind": "loopback" }));
            card.insert("answered".into(), answered.into());
            card.insert("dismissed".into(), false.into());
            if let Some(words) = words {
                card.insert("answeredText".into(), words.into());
            }
        }
        self.mark(thread, id, &[("card", card)])
    }

    /// The owner answers a card (`respond` in server/routes/bot-messages.ts).
    pub(crate) fn respond(self: &Arc<Self>, thread: &str, body: &Value) -> Result<Reply, Refused> {
        let behavior = body["behavior"].as_str().unwrap_or_default();
        if !["allow", "deny", "answer"].contains(&behavior) {
            let why = "behavior must be allow, deny, or answer";
            return Err(refused(StatusCode::BAD_REQUEST, why));
        }
        let request = body["requestId"].as_str().unwrap_or_default();
        let earlier = self.earlier(thread)?;
        let find = |messages: &[Value]| {
            let asked = messages
                .iter()
                .find(|one| one["card"]["requestId"] == *request);
            asked.cloned().filter(|_| !request.is_empty())
        };
        let pending = find(&earlier.messages);
        let owner = self.roster().owner(thread).map(|bot| bot.id().to_owned());
        let Some(owner) = owner else {
            if pending.is_none() {
                let why = "nothing is waiting on an answer in this conversation";
                return Err(refused(StatusCode::NOT_FOUND, why));
            }
            let why = "answering a card in a room is not ported to omb-server";
            return Err(refused(StatusCode::NOT_IMPLEMENTED, why));
        };
        // The copy an automation left in a chat is answered where the question was asked.
        let line = pending.as_ref().map(|pending| &pending["automation"]);
        let origin = line.filter(|line| !line["copyOf"].is_null());
        if let Some(origin) = origin.and_then(|line| line["executionThreadId"].as_str())
            && origin != thread
            && self.roster().owner(origin).is_some()
        {
            let reply = self.respond(origin, body)?;
            let copy = pending.as_ref().expect("a copy was found");
            if let Some(asked) = find(&self.earlier(origin)?.messages)
                && settled(&asked["card"])
            {
                let mut line = copy["automation"].clone();
                if let Some(line) = line.as_object_mut() {
                    line.shift_remove("needsYou");
                }
                let id = copy["id"].as_str().expect("a row has an id");
                self.mark(
                    thread,
                    id,
                    &[("card", asked["card"].clone()), ("automation", line)],
                )?;
            }
            return Ok(reply);
        }
        let card = pending
            .as_ref()
            .map_or(&Value::Null, |pending| &pending["card"]);
        if questions::is_proposal(card) {
            let why = "a card that asks to change something is not ported to omb-server";
            return Err(refused(StatusCode::NOT_IMPLEMENTED, why));
        }
        let words = body["message"].as_str().unwrap_or_default();
        let id = pending.as_ref().and_then(|pending| pending["id"].as_str());
        let stays = !card.is_null() && questions::stays_open(card);
        if stays && (body["dismiss"] == true || words == DISMISSED) {
            if card["answered"] != "answer" || card["dismissed"] == true {
                let why = "answer this question before dismissing it";
                return Err(refused(StatusCode::CONFLICT, why));
            }
            let mut card = card.clone();
            card["dismissed"] = true.into();
            self.mark(thread, id.expect("the card was found"), &[("card", card)])?;
            return Ok(reply::json(
                StatusCode::OK,
                &json!({ "ok": true, "dismissed": true }),
            ));
        }
        let outcome = |outcome: &str| {
            let body = json!({ "ok": true, "outcome": outcome });
            Ok(reply::json(StatusCode::OK, &body))
        };
        let answered = {
            let gate = self.turns.gate(thread);
            let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
            self.tell_answer(&mut self.held_roster(), thread, request, behavior, words)?
        };
        if answered {
            return outcome(match behavior {
                "allow" => "allowed-once",
                "deny" => "rejected",
                _ => "answered",
            });
        }
        if stays && behavior == "answer" {
            let id = id.expect("the card was found");
            return self.answer_late(&owner, thread, request, id, words);
        }
        if !stays && settled(card) {
            return outcome("unavailable");
        }
        if !stays {
            if let Some(id) = id {
                let mut card = card.clone();
                card["answered"] = "unavailable".into();
                card["dismissed"] = true.into();
                self.mark(thread, id, &[("card", card)])?;
            }
            let mut message = row("bot", "activity", None);
            let why = "Couldn't deliver that answer — the request is no longer open, so the action was not run";
            message.insert("tool".into(), json!({ "name": why, "ok": false }));
            self.tell_line(thread, message, None)?;
        }
        outcome("unavailable")
    }

    /// The turn that asked is over, so the answer is the owner's next message (`deliverLateQuestionAnswer` in
    /// server/person-replies.ts).
    fn answer_late(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        request: &str,
        card: &str,
        words: &str,
    ) -> Result<Reply, Refused> {
        let words = words.trim_matches(is_js_space);
        if words.is_empty() {
            let why = "a question answer is required";
            return Err(refused(StatusCode::BAD_REQUEST, why));
        }
        let key = engine::digest(format!("{thread}:{request}"));
        let sent = Sent {
            text: words.to_owned(),
            send_id: Some(format!("late-question-{}", &key[..32])),
            answers: Some(card.into()),
            mentions: None,
            follow_up: FollowUp::Queue,
            goal: false,
            late: true,
            press: None,
            about: About::default(),
        };
        let gate = self.turns.gate(thread);
        let alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        self.deliver(bot, thread, &sent)?;
        drop(alone);
        let waiting = self.waiting()?;
        let queued = waiting
            .iter()
            .any(|one| one.send_id() == sent.send_id.as_deref());
        let asked = self.messages.message(thread, card)?;
        let asked: Value = asked
            .map_or(Ok(Value::Null), |asked| stored::lossy(&asked))
            .map_err(Error::Json)?;
        if !settled(&asked["card"]) {
            self.settle_card(thread, card, "answer", Some(words))?;
        }
        let mut body = json!({ "ok": true, "outcome": "answered", "late": true });
        if queued {
            body["queued"] = true.into();
        }
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// A card nobody waits on, such as a new bot's first question.
    pub(crate) fn put_away_card(
        &self,
        thread: &str,
        id: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let wrong = |why: &str| Err(refused(StatusCode::BAD_REQUEST, why));
        let Some(asked) = body.as_object() else {
            return wrong("body must be a JSON object");
        };
        let message = self.messages.message(thread, id)?;
        let message: Value = message
            .map_or(Ok(Value::Null), |one| stored::lossy(&one))
            .map_err(Error::Json)?;
        let mut card = message["card"].clone();
        if card.is_null() {
            return Err(refused(StatusCode::NOT_FOUND, "no such card"));
        }
        if !card["requestId"].is_null() {
            let why = "request cards must be answered through the approval endpoint";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        let known = ["answered", "dismissed", "threadId"];
        if asked.keys().any(|key| !known.contains(&key.as_str())) {
            return wrong("only answered and dismissed may be changed");
        }
        if asked
            .get("answered")
            .is_some_and(|answered| !answered.is_string())
        {
            return wrong("answered must be a string");
        }
        if asked
            .get("dismissed")
            .is_some_and(|dismissed| !dismissed.is_boolean())
        {
            return wrong("dismissed must be true or false");
        }
        for name in ["answered", "dismissed"] {
            if let Some(value) = asked.get(name) {
                card[name] = value.clone();
            }
        }
        self.mark(thread, id, &[("card", card)])?;
        let shown = self.messages.one(thread, id)?.expect("it was just marked");
        Ok(reply::json(
            StatusCode::OK,
            &json!({ "message": shown.shown }),
        ))
    }

    fn keep_words(&self, turn: &Turn, heard: &mut Heard) -> Result<(), Error> {
        if turn.goal.is_some() {
            let words = std::mem::take(&mut heard.words);
            heard
                .private
                .extend(Some(words).filter(|words| !words.trim().is_empty()));
            return Ok(());
        }
        self.store_words(turn, heard)
    }

    /// Stores the words said so far as a message of their own.
    fn store_words(&self, turn: &Turn, heard: &mut Heard) -> Result<(), Error> {
        let mut words = std::mem::take(&mut heard.words);
        let item = heard.item.take();
        if goals::has_note(&words) {
            words = goals::visible(&words);
        }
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
        message.insert("text".into(), words.as_str().into());
        heard.said = Some(words);
        message.insert("turnId".into(), turn.id.as_str().into());
        message.insert("itemId".into(), item.into());
        message.insert("requestMessageId".into(), turn.asked.as_str().into());
        heard.answer = message["id"].as_str().map(str::to_owned);
        self.tell_line(&turn.thread, message, None)?;
        Ok(())
    }

    pub(crate) fn end_cut_turns(&self) -> Result<(), Error> {
        let mut roster = self.held_roster();
        for (bot, thread, turn) in roster.cut_turns()? {
            let asked = turn["asked"].as_str().unwrap_or_default();
            let id = turn["turnId"].as_str().unwrap_or_default();
            self.tell_line(&thread, cut_row(id, asked), None)?;
            if self.messages.message(&thread, asked)?.is_some() {
                self.mark(&thread, asked, &[("requestPending", false.into())])?;
            }
            roster.cut_told(&self.data, &bot, &thread)?;
            let bot = roster.bot(&bot).expect("a change keeps the bot");
            let why = lines::line(&lines::language(&self.data), CUT, &[]);
            self.notify(News::Failed, bot, &thread, &why, &[])?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        &self,
        turn: &Turn,
        mut heard: Heard,
        session: Option<&str>,
        outcome: Result<Usage, String>,
        shown_error: Option<&str>,
        stopped: bool,
        takes_over: bool,
        suppress_notify: bool,
    ) -> Result<Option<String>, Error> {
        let thread = turn.thread.as_str();
        let mut roster = self.roster.write().unwrap_or_else(PoisonError::into_inner);
        let succeeded = outcome.is_ok() && !stopped;
        let closed = stopped && self.turns.closing();
        let trouble = match &outcome {
            _ if closed => Some(lines::line(&lines::language(&self.data), CUT, &[])),
            Err(why) if !stopped => Some(turn.plan.held.redact(shown_error.unwrap_or(why))),
            _ => None,
        };
        if turn.goal.is_some() {
            heard.words = goals::visible(&heard.private.join("\n"));
        }
        self.store_words(turn, &mut heard)?;
        if let Some(answer) = &heard.answer {
            let ended = [
                ("turnTerminal", true.into()),
                ("turnCompletedAt", (now() as u64).into()),
            ];
            self.mark(thread, answer, &ended)?;
            let mut ended = vec![("turnSucceeded", succeeded.into())];
            if succeeded {
                let launch = &turn.plan.launch;
                let model = format!("{}/{}", launch.provider, launch.model);
                let ran_on = json!({ "instanceId": turn.plan.instance, "model": model });
                if let Some(from) = turn.ran_before.as_ref().filter(|from| **from != ran_on) {
                    ended.push(("modelSwitch", json!({ "from": from, "to": ran_on })));
                }
                ended.push(("ranOn", ran_on));
            }
            self.mark(thread, answer, &ended)?;
        }
        if let Err(why) = &outcome
            && !stopped
        {
            let mut message = row("bot", "activity", None);
            let shown = shown_error.unwrap_or(why);
            let name = turn.plan.held.redact(&format!("error: {shown}"));
            let mut tool = json!({ "name": name, "ok": false });
            if let Some(resets) = usage_limit::resets_at(why, now() as i64) {
                tool["limitResetsAt"] = resets.into();
            }
            message.insert("tool".into(), tool);
            message.insert("turnId".into(), turn.id.as_str().into());
            message.insert("requestMessageId".into(), turn.asked.as_str().into());
            message.insert("turnTerminal".into(), true.into());
            message.insert("turnCompletedAt".into(), (now() as u64).into());
            message.insert("turnSucceeded".into(), succeeded.into());
            self.tell_line(thread, message, None)?;
        }
        if closed {
            self.tell_line(thread, cut_row(&turn.id, &turn.asked), None)?;
        } else if stopped {
            let mut message = row("bot", "activity", None);
            let tool = json!({ "name": "stopped: You stopped this.", "ok": true });
            message.insert("tool".into(), tool);
            message.insert("turnId".into(), turn.id.as_str().into());
            self.tell_line(thread, message, None)?;
        }
        if turn.waits {
            self.mark(thread, &turn.asked, &[("requestPending", false.into())])?;
        }
        let quiet = turn.told_elsewhere();
        let ended = Ended {
            instance: &turn.plan.instance,
            session,
            usage: outcome.as_ref().ok(),
            compacted: false,
            unread: !stopped && !quiet,
            rewind_over: turn.plan.rewound && succeeded,
        };
        let saved = roster.end_turn(&self.data, &turn.bot, thread, &ended);
        let over = self.turns.state().running.remove(thread);
        saved?;
        let asks = over.is_some_and(|over| !over.asks.is_empty());
        if asks {
            roster.ask(&turn.bot, thread, true);
        }
        let goes_on = self
            .waiting()?
            .iter()
            .any(|one| one.thread == thread && one.is_owners());
        let work = turn.work.as_ref().map(|work| work.id.as_str());
        let goes_on = goes_on || takes_over || (!stopped && self.awaits_teammates(work, &turn.id));
        let checked = succeeded
            && turn.is_owners()
            && heard.said.is_some()
            && !asks
            && !goes_on
            && self.begins_check(&mut roster, (&turn.bot, thread), (&turn.id, &turn.asked))?;
        let goes_on = goes_on || checked || turn.fixes.is_some();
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
        let bot = roster.bot(&turn.bot).expect("a change keeps the bot");
        self.tell_thread(bot, thread)?;
        let trouble = trouble
            .as_deref()
            .filter(|_| turn.goal.is_none() && turn.run.is_none());
        let news = news_of(succeeded, trouble, heard.said.as_deref());
        let muted = suppress_notify && matches!(news, Some((News::Failed, _)));
        if let Some((news, detail)) = news.filter(|_| !goes_on && !quiet && !muted) {
            self.notify(news, bot, thread, detail, &[])?;
        }
        Ok(heard.said)
    }
}

fn named<'a>(messages: &'a [Value], id: Option<&Value>) -> Option<&'a Value> {
    let id = id?.as_str()?;
    messages.iter().find(|message| message["id"] == *id)
}

fn news_of<'a>(
    succeeded: bool,
    trouble: Option<&'a str>,
    said: Option<&'a str>,
) -> Option<(News, &'a str)> {
    match trouble {
        Some(why) => Some((News::Failed, why)),
        None => said.filter(|_| succeeded).map(|said| (News::Done, said)),
    }
}

/// Whether the owner has dealt with the card. What a bot answered in their place is still theirs to answer.
/// What the newest finished answer ran on.
fn ran_last<'a>(path: &[&'a Value]) -> Option<&'a Value> {
    let mut ran = path.iter().rev().map(|one| &one["ranOn"]);
    ran.find(|ran| !ran.is_null())
}

fn settled(card: &Value) -> bool {
    let answered = card["answered"]
        .as_str()
        .is_some_and(|said| !said.is_empty());
    (answered && card["answeredBy"]["kind"] != "bot") || card["dismissed"] == true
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
    fn only_an_answer_that_is_whole_is_told_as_done() {
        let (why, said) = (Some("overloaded"), Some("I started"));
        assert!(news_of(true, None, said) == Some((News::Done, "I started")));
        assert!(news_of(false, why, said) == Some((News::Failed, "overloaded")));
        assert!(news_of(false, why, None) == Some((News::Failed, "overloaded")));
        assert!(news_of(false, None, said).is_none());
    }

    #[test]
    fn the_model_before_is_the_open_branchs_newest_finished_answers() {
        let on = |id: &str, parent: &str, model: &str| json!({ "id": id, "parentId": parent, "ranOn": { "model": model } });
        let rows = [
            on("a", "", "x"),
            json!({ "id": "failed", "parentId": "a" }),
            on("elsewhere", "a", "y"),
        ];
        let last = |leaf: &str| {
            let ran = ran_last(&history::open_path(&rows, Some(leaf)));
            ran.map(|ran| ran["model"].clone())
        };
        assert_eq!(last("failed"), Some("x".into()));
        assert_eq!(last("elsewhere"), Some("y".into()));
        assert_eq!(last("gone"), None);
    }

    #[test]
    fn a_time_reads_as_javascript_writes_it() {
        assert_eq!(iso(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_797_916_465_419.0), "2026-12-22T05:14:25.419Z");
    }
}
