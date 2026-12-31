//! A goal the owner sets in a chat (server/group-goal-run.ts, server/host/one-on-one-goals.ts and
//! server/host/goal-cards.ts): the bot works on it alone, turn after turn, until it says how the goal stands. What it
//! says is private to this file: the conversation shows its words without the note they end with.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hyper::StatusCode;
use omb_gate::json::{cut_at, is_js_space};
use serde_json::{Map, Value, json};

use crate::check_work::{self, Judged};
use crate::engine::uuid;
use crate::held::Held;
use crate::lines;
use crate::messages::Error;
use crate::notifications::News;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;
use crate::sessions::now;
use crate::stored;
use crate::turns::{Line, row};

const MOST_TURNS: u64 = 13;
const MOST_MISSES: u64 = 3;
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
const LOOK_AGAIN: Duration = Duration::from_millis(500);
const OPEN: &str = "<openmaus-goal>";
const CLOSES: [&str; 2] = ["</openmaus-goal>", "<\\/openmaus-goal>"];
const CUT: &str = "OpenMyBot restarted before this goal finished.";

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// The words without the notes to this file, and without a note that was cut.
pub fn visible(said: &str) -> String {
    let mut shown = said.to_owned();
    loop {
        let close = CLOSES
            .iter()
            .filter_map(|close| Some((shown.find(close)?, close.len())))
            .min();
        let Some((at, long)) = close else {
            break;
        };
        let from = shown[..at].rfind(OPEN).unwrap_or(at);
        shown.replace_range(from..at + long, "");
    }
    if let Some(open) = shown.find(OPEN) {
        shown.truncate(open);
    }
    trimmed(&shown).to_owned()
}

/// Takes off the start of a note's opening mark that a stopped reply ends with.
pub fn drop_cut_mark(said: &mut String) {
    if let Some(at) = said.rfind('<')
        && OPEN.starts_with(&said[at..])
    {
        said.truncate(at);
    }
}

pub fn has_note(said: &str) -> bool {
    said.contains("openmaus-goal>")
}

#[derive(Debug, PartialEq)]
enum Decision {
    Continue { next: String, instruction: String },
    Over { status: String, detail: String },
}

/// The JSON object `text` starts with, when it is whole.
fn leading_object(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(is_js_space);
    if !text.starts_with('{') {
        return None;
    }
    let (mut depth, mut quoted, mut escaped) = (0, false, false);
    for (at, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[..=at]);
                }
            }
            _ => {}
        }
    }
    None
}

/// What a note says. One that is followed by another contradicts itself and says nothing.
fn read_note(note: &str) -> Option<Decision> {
    let note = note.trim_start_matches(is_js_space);
    let object = leading_object(note)?;
    let rest = &note[object.len()..];
    let another = [OPEN, "{"].iter().chain(&CLOSES);
    if another.into_iter().any(|mark| rest.contains(mark)) {
        return None;
    }
    let said: Value = stored::lossy(object).ok()?;
    let word = |name: &str, max| {
        let word = cut_at(trimmed(said[name].as_str().unwrap_or_default()), max);
        Some(word.to_owned()).filter(|word| !word.is_empty())
    };
    match said["status"].as_str()? {
        "continue" => Some(Decision::Continue {
            next: word("next", 100)?,
            instruction: word("instruction", 2_000)?,
        }),
        status @ ("completed" | "needs-input" | "blocked") => Some(Decision::Over {
            status: status.to_owned(),
            detail: word("detail", 500)?,
        }),
        _ => None,
    }
}

/// The last whole note counts, so an example quoted earlier steers nothing. One without an end counts only when it is
/// the only one and starts its line.
fn decision(said: &str) -> Option<Decision> {
    let close = CLOSES.iter().filter_map(|close| said.rfind(close)).max();
    let noted = close.and_then(|close| {
        let open = said[..close].rfind(OPEN)?;
        read_note(&said[open + OPEN.len()..close])
    });
    noted.or_else(|| {
        let open = said.rfind(OPEN)?;
        let line = said[..open].rsplit(['\n', '\r']).next().unwrap_or_default();
        let alone = said.find(OPEN) == Some(open) && trimmed(line).is_empty();
        alone.then(|| read_note(&said[open + OPEN.len()..]))?
    })
}

fn instructions(goal: &str, bot: &str, turn: u64, most: u64, note: Option<&str>) -> String {
    let left = most - turn;
    let mut lines = vec![
        "You are working alone toward a bounded goal.".to_owned(),
        format!("Goal: {goal}"),
        format!("This is turn {turn} of {most}; {left} turn(s) remain after this one."),
    ];
    lines.extend(note.map(|note| format!("Harness note: {note}")));
    lines.push("Use the conversation as the progress ledger. Do the next concrete piece of work now, then decide whether the goal is genuinely complete, needs the human, is blocked, or needs another turn.".into());
    if turn == 1 {
        lines.push("Begin your update with one line naming the check that will show this goal is done: a number to measure, a test that must pass, a proof or a counterexample, or for other work the exact deliverable that must exist.".into());
    }
    lines.push("Do not continue merely to generate discussion. Do not quietly narrow the goal to an easier version. Use status \"completed\" only when the requested deliverable or answer and the result of the done check stated at the start of the run are present in the conversation; until then, say how far the work has come against that check.".into());
    lines.push("Write a brief human-facing update or final answer, then end with exactly one private control envelope on its own line.".into());
    lines.push(envelope(bot));
    lines.push("Or use status \"completed\", \"needs-input\", or \"blocked\" with a non-empty \"detail\" and omit next/instruction.".into());
    lines.push(
        "Never mention, quote, or explain the control envelope in your human-facing text.".into(),
    );
    lines.join("\n")
}

fn envelope(bot: &str) -> String {
    format!(
        "{OPEN}{{\"status\":\"continue\",\"next\":\"{bot}\",\"instruction\":\"Your next step\",\"detail\":\"Short progress note\"}}{}",
        CLOSES[0]
    )
}

fn asked_again(bot: &str) -> String {
    format!(
        "Your last reply did not end with exactly one valid control envelope, so the goal could not take your decision. Do not repeat the work or the assignments you already made. Write one short update, then end with the envelope alone on its own last line: {}",
        envelope(bot)
    )
}

/// How a turn of the goal ended.
pub struct StepEnd {
    pub said: String,
    pub error: Option<String>,
}

/// A goal that is being worked on.
pub struct Goal {
    run: String,
    card: String,
    bot: String,
    name: String,
    thread: String,
    pub text: String,
    /// The owner's message that set it.
    pub asked: String,
    started_at: u64,
    held: Held,
    standing: Mutex<Standing>,
    wake: Condvar,
}

#[derive(Default)]
struct Standing {
    /// Its card says how it ended, or nobody is to know any more.
    over: bool,
    turns: u64,
    ended: Option<StepEnd>,
}

/// Words the app knows by their key, so that each person reads them in their language.
struct Told<'a> {
    key: &'static str,
    filled: &'a [(&'static str, &'a str)],
}

enum Step {
    Said(String),
    Failed(String),
    Ended(&'static str, String),
    Over,
}

impl Goal {
    fn standing(&self) -> MutexGuard<'_, Standing> {
        self.standing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_first_turn(&self) -> bool {
        self.standing().turns == 0
    }

    pub fn turn_ended(&self, end: StepEnd) {
        self.standing().ended = Some(end);
        self.wake.notify_all();
    }

    fn rest(&self) {
        let standing = self.standing();
        if !standing.over && standing.ended.is_none() {
            drop(self.wake.wait_timeout(standing, LOOK_AGAIN));
        }
    }

    fn card(&self, status: &str, turns: u64, detail: &str) -> Value {
        json!({
            "runId": self.run,
            "goal": self.held.redact(&self.text),
            "status": status,
            "coordinatorBotId": self.bot,
            "coordinatorName": self.held.redact(&self.name),
            "turnCount": turns,
            "maxTurns": MOST_TURNS,
            "detail": detail,
            "startedAt": self.started_at,
        })
    }
}

/// By conversation.
#[derive(Default)]
pub struct Goals(Mutex<HashMap<String, Arc<Goal>>>);

impl Goals {
    fn live(&self) -> MutexGuard<'_, HashMap<String, Arc<Goal>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_live(&self, thread: &str) -> bool {
        self.live().contains_key(thread)
    }
}

impl Server {
    /// The owner sets a goal. Called with the conversation's gate held.
    pub(crate) fn set_goal(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        goal: &str,
        send_id: Option<&str>,
    ) -> Result<Reply, Refused> {
        if self.goals.is_live(thread) {
            let why = "A goal is already running in this chat. Stop it before starting another.";
            return Err(Refused::Told(
                StatusCode::CONFLICT,
                json!({ "error": why, "errorKey": "serverError.goal.alreadyRunning" }),
            ));
        }
        let (color, name) = {
            let roster = self.roster();
            let bot = roster.bot(bot).filter(|bot| bot.has(thread).is_some());
            let bot = bot.ok_or_else(|| missing("no such conversation"))?;
            (bot.record()?["color"].clone(), bot.name())
        };
        let held = Held::read(&self.data).map_err(|why| {
            Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                format!("the Vault cannot be read: {why}"),
            )
        })?;
        let mut message = row("user", "text", None);
        message.insert("text".into(), goal.into());
        message.insert("channelMode".into(), "goal".into());
        if let Some(send) = send_id {
            message.insert("sendId".into(), send.into());
        }
        let mut card = row("bot", "goal.run", None);
        let word = |of: &Map<String, Value>, name: &str| {
            let word = of[name].as_str().expect("a row has an id");
            word.to_owned()
        };
        let goal = Goal {
            run: format!("goal-{}", uuid()),
            card: word(&card, "id"),
            bot: bot.to_owned(),
            name,
            thread: thread.to_owned(),
            text: goal.to_owned(),
            asked: word(&message, "id"),
            started_at: now() as u64,
            held,
            standing: Mutex::default(),
            wake: Condvar::new(),
        };
        let language = lines::language(&self.data);
        let line = |key, filled: (&str, &str)| lines::line(&language, key, &[filled]);
        let detail = line("server.teammates.goalCoordinating", ("bot", &goal.name));
        card.insert(
            "text".into(),
            line("server.teammates.goal.working", ("detail", &detail)).into(),
        );
        card.insert(
            "from".into(),
            json!({ "botId": bot, "name": goal.name, "color": color }),
        );
        card.insert("goalRun".into(), goal.card("working", 0, &detail));
        let stored = self.tell_line(thread, message, None)?;
        self.tell_line(thread, card, None)?;
        let goal = Arc::new(goal);
        self.goals.live().insert(thread.to_owned(), goal.clone());
        let server = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Some((status, detail)) = server.work_toward(&goal) {
                server.end_goal(&goal, status, &detail);
            }
            let mut live = server.goals.live();
            if live
                .get(&goal.thread)
                .is_some_and(|other| Arc::ptr_eq(other, &goal))
            {
                live.remove(&goal.thread);
            }
        });
        Ok(reply::json(
            StatusCode::ACCEPTED,
            &json!({ "ok": true, "threadId": thread, "message": stored }),
        ))
    }

    /// Ends the goal of a conversation on its card. The turn it is in is the caller's to stop.
    pub(crate) fn stop_goal(&self, thread: &str) -> bool {
        let goal = self.goals.live().remove(thread);
        goal.is_some_and(|goal| {
            self.end_goal(&goal, "stopped", "Stopped by you.");
            true
        })
    }

    /// The conversation goes, its card with it.
    pub(crate) fn forget_goal(&self, thread: &str) {
        if let Some(goal) = self.goals.live().remove(thread) {
            goal.standing().over = true;
            goal.wake.notify_all();
        }
    }

    /// Works until the goal has an end, which is `None` where somebody else gave it one.
    fn work_toward(self: &Arc<Self>, goal: &Arc<Goal>) -> Option<(&'static str, String)> {
        let name = &goal.name;
        let mut note = None;
        let mut misses = 0;
        let (mut checked, mut report) = (0, None);
        let mut given: HashMap<String, u64> = HashMap::new();
        loop {
            let turn = goal.standing().turns + 1;
            if turn > MOST_TURNS {
                return Some((
                    "limit-reached",
                    format!(
                        "Paused at the {MOST_TURNS}-turn safety limit. Send the goal again to continue with a fresh bounded run."
                    ),
                ));
            }
            let words = instructions(&goal.text, &goal.bot, turn, MOST_TURNS, note.as_deref());
            let mut step = self.step(goal, &words);
            if let Step::Failed(_) = step {
                let filled = [
                    ("name", &**name),
                    ("why", "chat.notice.part.providerFailed"),
                ];
                self.show_goal(
                    goal,
                    &Told {
                        key: "chat.notice.goalRetry",
                        filled: &filled,
                    },
                );
                step = self.step(goal, &words);
            }
            let said = match step {
                Step::Said(said) => said,
                Step::Over => return None,
                Step::Ended(status, detail) => return Some((status, detail)),
                Step::Failed(why) => {
                    let why = cut_at(trimmed(&why), 120);
                    let why = if why.is_empty() {
                        String::new()
                    } else {
                        format!(" — {why}")
                    };
                    return Some((
                        "failed",
                        format!("{name} could not complete the coordination step{why}."),
                    ));
                }
            };
            let (next, instruction) = match decision(&said) {
                Some(Decision::Over { status, detail }) => {
                    let status = ["completed", "needs-input", "blocked"]
                        .into_iter()
                        .find(|known| *known == status);
                    let status = status.expect("a note says one of these");
                    if status != "completed" || !self.checks_work(&goal.bot, &goal.thread) {
                        return Some((status, detail));
                    }
                    checked += 1;
                    let last = checked >= check_work::ROUNDS || turn >= MOST_TURNS;
                    let judged = self.judge(
                        (&goal.bot, &goal.thread, &goal.asked),
                        (checked, last, report.as_deref()),
                        check_work::ONE_CHECK,
                        || !goal.standing().over && !self.turns.closing(),
                    );
                    if goal.standing().over || self.turns.closing() {
                        return None;
                    }
                    let (told, back) = match judged {
                        Judged::Over(told) => (told, None),
                        Judged::Back(told, checker) => (told, Some(checker)),
                    };
                    let round = back.as_ref().map(|_| checked);
                    if let Err(error) = self.tell_check(&goal.thread, &told, round) {
                        eprintln!(
                            "omb-server: a check of {} was not told: {error}",
                            goal.thread
                        );
                    }
                    let Some(checker) = back else {
                        return Some(match told.report.is_empty() {
                            true => (status, detail),
                            false => ("blocked", told.line(self)),
                        });
                    };
                    note = Some(check_work::fix_words(&checker, &told.report));
                    report = Some(told.report);
                    continue;
                }
                Some(Decision::Continue { next, instruction }) => (next, instruction),
                None => {
                    misses += 1;
                    if misses >= MOST_MISSES || turn >= MOST_TURNS {
                        let replies = if misses == 1 { "reply" } else { "replies" };
                        return Some((
                            "blocked",
                            format!(
                                "{name} did not provide a valid next-step decision after {misses} {replies}."
                            ),
                        ));
                    }
                    self.show_goal_words(goal, &format!(
                        "{name}'s reply did not end with a valid control envelope. Asking again ({misses}/{MOST_MISSES})."
                    ), &[]);
                    note = Some(asked_again(&goal.bot));
                    continue;
                }
            };
            misses = 0;
            let next = trimmed(&next).trim_start_matches('@').to_lowercase();
            if next != goal.bot.to_lowercase() && next != name.to_lowercase() {
                return Some((
                    "blocked",
                    format!(
                        "{name} selected a teammate who is not an active member of this channel."
                    ),
                ));
            }
            let words: Vec<&str> = instruction.split(is_js_space).collect();
            let words: Vec<&str> = words.into_iter().filter(|word| !word.is_empty()).collect();
            let times = given.entry(words.join(" ").to_lowercase()).or_default();
            *times += 1;
            if *times >= 3 {
                return Some((
                    "blocked",
                    "The team repeated the same assignment three times without resolving the goal."
                        .into(),
                ));
            }
            note = Some(format!("Your next step: {instruction}"));
        }
    }

    /// One turn, once the conversation is free and no teammate it handed work to is still at it.
    fn step(self: &Arc<Self>, goal: &Arc<Goal>, words: &str) -> Step {
        let started = Instant::now();
        let turns = loop {
            if goal.standing().over || self.turns.closing() {
                return Step::Over;
            }
            match self.start_step(goal, words) {
                Ok(Some(turns)) => break turns,
                Ok(None) => {}
                Err(Refused::Asked(StatusCode::NOT_FOUND, why)) => {
                    return Step::Ended("blocked", why);
                }
                Err(Refused::Asked(_, why)) => return Step::Failed(why),
                Err(Refused::Failed(error)) => return Step::Failed(error.to_string()),
                Err(Refused::Told(..)) => unreachable!("a turn is refused in words"),
            }
            if started.elapsed() >= LONGEST_WAIT {
                let minutes = LONGEST_WAIT.as_secs() / 60;
                let busy = format!(
                    "{} stayed busy for {minutes} minutes — send the goal again when they are free.",
                    goal.name
                );
                return Step::Ended("blocked", busy);
            }
            let filled = [("name", &*goal.name)];
            self.show_goal(
                goal,
                &Told {
                    key: "chat.notice.goalWaiting",
                    filled: &filled,
                },
            );
            goal.rest();
        };
        let (turn, most) = (turns.to_string(), MOST_TURNS.to_string());
        let filled = [("name", &*goal.name), ("turn", &turn), ("max", &most)];
        self.show_goal(
            goal,
            &Told {
                key: "chat.notice.goalWorking",
                filled: &filled,
            },
        );
        loop {
            let ended = {
                let mut standing = goal.standing();
                if standing.over {
                    return Step::Over;
                }
                standing.ended.take()
            };
            if let Some(ended) = ended {
                return match ended.error {
                    _ if self.turns.closing() => Step::Over,
                    Some(why) => Step::Failed(why),
                    None => Step::Said(ended.said),
                };
            }
            goal.rest();
        }
    }

    /// Starts a turn and says which it is; `None` while the conversation is not free.
    fn start_step(self: &Arc<Self>, goal: &Arc<Goal>, words: &str) -> Result<Option<u64>, Refused> {
        let gate = self.turns.gate(&goal.thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        let here = roster
            .bot(&goal.bot)
            .and_then(|bot| bot.has(&goal.thread))
            .is_some();
        if !here {
            return Err(missing(&format!("{} is not available.", goal.name)));
        }
        let waits = |node: &Value| ["waiting", "resume"].contains(&text(node, "status"));
        if self.turns.is_running(&goal.thread)
            || self.at_limit(&goal.bot)?
            || self.board.live_in(&goal.thread)?.iter().any(waits)
            || self.owner_waits(&goal.thread)?
        {
            return Ok(None);
        }
        let line = Line {
            goal: Some(goal),
            ..Line::of(words)
        };
        let earlier = self.earlier(&goal.thread)?;
        self.start(&mut roster, &goal.bot, &goal.thread, &line, earlier)?;
        let (over, turns) = {
            let mut standing = goal.standing();
            standing.turns += 1;
            (standing.over, standing.turns)
        };
        if over {
            // Stopped while its turn was starting, which the Stop could not see yet.
            drop(roster);
            self.interrupt(&goal.thread, None);
        }
        Ok(Some(turns))
    }

    fn show_goal(&self, goal: &Goal, told: &Told<'_>) {
        let words: Vec<(&str, String)> = told
            .filled
            .iter()
            .map(|(name, value)| {
                let value = match value.starts_with("chat.notice.") {
                    true => lines::line("en", value, &[]),
                    false => goal.held.redact(value),
                };
                (*name, value)
            })
            .collect();
        let words: Vec<(&str, &str)> = words
            .iter()
            .map(|(name, value)| (*name, &**value))
            .collect();
        let params = told
            .filled
            .iter()
            .map(|(name, value)| ((*name).to_owned(), goal.held.redact(value).into()));
        let codes = [
            ("detailCode", told.key.into()),
            ("detailParams", params.collect::<Map<_, _>>().into()),
        ];
        self.show_goal_words(goal, &lines::line("en", told.key, &words), &codes);
    }

    fn show_goal_words(&self, goal: &Goal, detail: &str, codes: &[(&str, Value)]) {
        let standing = goal.standing();
        if !standing.over {
            let detail = goal.held.redact(trimmed(detail));
            let mut card = goal.card("working", standing.turns, cut_at(&detail, 500));
            for (name, value) in codes {
                card[*name] = value.clone();
            }
            self.tell_goal(&goal.thread, &goal.card, card);
        }
    }

    fn end_goal(&self, goal: &Goal, status: &str, detail: &str) {
        let mut standing = goal.standing();
        if standing.over {
            return;
        }
        standing.over = true;
        let detail = goal.held.redact(trimmed(detail));
        let mut card = goal.card(status, standing.turns, cut_at(&detail, 500));
        card["finishedAt"] = (now() as u64).into();
        self.tell_goal(&goal.thread, &goal.card, card);
        goal.wake.notify_all();
        drop(standing);
        if status == "failed"
            && let Some(bot) = self.roster().bot(&goal.bot)
            && let Err(error) = self.notify(News::Failed, bot, &goal.thread, &detail, &[])
        {
            eprintln!(
                "omb-server: the owner was not told that the goal of {} failed: {error}",
                goal.thread
            );
        }
    }

    fn tell_goal(&self, thread: &str, id: &str, card: Value) {
        let state = match text(&card, "status") {
            "working" => "server.teammates.goal.working",
            "completed" => "server.teammates.goal.completed",
            "needs-input" => "server.teammates.goal.needsInput",
            "blocked" => "server.teammates.goal.blocked",
            "limit-reached" => "server.teammates.goal.limitReached",
            "stopped" => "server.teammates.goal.stopped",
            _ => "server.teammates.goal.failed",
        };
        let detail = [text(&card, "detail"), text(&card, "goal")];
        let detail = detail.into_iter().find(|said| !said.is_empty());
        let detail = [("detail", detail.unwrap_or_default())];
        let said = lines::line(&lines::language(&self.data), state, &detail);
        let told = match self.messages.message(thread, id) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => self.mark(thread, id, &[("text", said.into()), ("goalRun", card)]),
            Err(error) => Err(error),
        };
        if let Err(error) = told {
            eprintln!("omb-server: the goal of {thread} was not shown: {error}");
        }
    }

    /// A goal that was being worked on when the server went has ended.
    pub(crate) fn end_cut_goals(&self) -> Result<(), Error> {
        let working = "SELECT thread_id, id, json_extract(json, '$.goalRun') FROM messages
             WHERE kind = 'goal.run' AND json_extract(json, '$.goalRun.status') = 'working'";
        let cut: Vec<(String, String, String)> = self.messages.snapshot(|database| {
            let mut query = database.prepare(working)?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })?;
        for (thread, id, card) in cut {
            if self.roster().owner(&thread).is_none() {
                continue;
            }
            let mut card: Value = stored::lossy(&card)?;
            card["status"] = "failed".into();
            card["detail"] = CUT.into();
            card["finishedAt"] = (now() as u64).into();
            for name in ["detailCode", "detailParams"] {
                card.as_object_mut().map(|card| card.shift_remove(name));
            }
            self.tell_goal(&thread, &id, card);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_stopped_inside_the_opening_mark_shows_none_of_it() {
        for (said, left) in [
            ("half\n<openmaus-g", "half\n"),
            ("a < b", "a < b"),
            ("half", "half"),
        ] {
            let mut said = said.to_owned();
            drop_cut_mark(&mut said);
            assert_eq!(said, left);
        }
    }

    #[test]
    fn a_reply_is_read_as_the_node_server_reads_it() {
        let vectors: Value = serde_json::from_str(include_str!("goals.vectors.json")).unwrap();
        for case in vectors["replies"].as_array().unwrap() {
            let said = case["said"].as_str().unwrap();
            assert_eq!(visible(said), case["visible"], "{said}");
            let read = match decision(said) {
                None => Value::Null,
                Some(Decision::Continue { next, instruction }) => {
                    json!({ "status": "continue", "next": next, "instruction": instruction })
                }
                Some(Decision::Over { status, detail }) => {
                    json!({ "status": status, "detail": detail })
                }
            };
            assert_eq!(read, case["decision"], "{said}");
        }
        for case in vectors["turns"].as_array().unwrap() {
            let turn = case["turn"].as_u64().unwrap();
            let said = instructions("Ship it", "bot-1", turn, 13, case["note"].as_str());
            assert_eq!(said, case["words"]);
        }
        assert_eq!(asked_again("bot-1"), vectors["again"]);
    }
}
