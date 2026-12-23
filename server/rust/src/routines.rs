//! routines.json as the runs of its automations change it (server/routines.ts): what is due, what is skipped and why,
//! and what a run that ended leaves. Rows this server does not know how to run are kept as they are.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space};
use regress::Regex;
use serde_json::{Map, Value, json};

use crate::automations;
use crate::engine::uuid;
use crate::lines;
use crate::messages::Error;
use crate::schedule::Schedule;
use crate::sessions::now;
use crate::stored;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const MAX_RUNS: usize = 2_000;
const EVENT_WINDOW: i64 = 7 * 24 * HOUR;
const LINE_MAX: usize = 500;
const OUTPUT_MAX: usize = 2_000;
/// An occurrence found later than this runs only if it is the newest; the newest past `CATCH_UP` is missed.
const LATE: i64 = 2 * MINUTE;
const CATCH_UP: i64 = 12 * HOUR;
const STAGGER: i64 = 15_000;
const RETRY: i64 = 15_000;
const RESTART_STAGGER: i64 = 30_000;
const HELD_UP: i64 = 30 * MINUTE;
const BUSY_WAIT: i64 = HOUR;
const FAILURES_BEFORE_SPACING: usize = 3;
const FIRST_SPACING: i64 = HOUR;
const LATER_SPACING: i64 = 4 * HOUR;
const RUN_LIMIT: i64 = 180;
const SUPERSEDED: &str = "Stopped waiting: the next scheduled run of this routine started instead";
const RESTARTED: &str = "OpenMyBot restarted while this routine was running";
/// `ROUTINE_HANDOFF_WAIT` in packages/phone-protocol/src/routines.ts.
const HANDED: &str = "Waiting for work it handed on to finish";
const DELETED_BOT: &str = "The assigned bot no longer exists";

/// The conversations and the engine of a bot, as they were when a pass began.
#[derive(Default)]
pub struct BotView {
    pub runs_here: bool,
    pub at_limit: bool,
    pub main: Option<String>,
    /// Every conversation, and whether an automation may report there.
    pub threads: HashMap<String, bool>,
}

pub type View = HashMap<String, BotView>;

impl BotView {
    pub fn takes(&self, thread: &Value) -> bool {
        thread
            .as_str()
            .is_some_and(|thread| self.threads.get(thread) == Some(&true))
    }
}

pub struct Book {
    file: Map<String, Value>,
    pub routines: Vec<Value>,
    pub runs: Vec<Value>,
    pub now: i64,
    touched: Vec<Touched>,
}

#[derive(PartialEq)]
enum Touched {
    Routine(String),
    Run(String),
    Deleted(String),
}

/// What the owner hears of runs that did not work out.
pub struct Trouble {
    pub run: Value,
    pub detail: String,
}

pub fn text<'a>(row: &'a Value, name: &str) -> &'a str {
    row[name].as_str().unwrap_or_default()
}

fn time(row: &Value, name: &str) -> Option<i64> {
    row[name].as_f64().map(|at| at as i64)
}

fn ended_at(run: &Value) -> i64 {
    time(run, "finishedAt")
        .or(time(run, "createdAt"))
        .unwrap_or(0)
}

pub fn active(run: &Value) -> bool {
    ["queued", "running", "waiting"].contains(&text(run, "status"))
}

fn started(run: &Value) -> bool {
    ["running", "waiting"].contains(&text(run, "status"))
}

pub fn trigger(run: &Value) -> &str {
    match run["triggerSource"].as_str() {
        Some(trigger) => trigger,
        None if run["manual"] == true => "manual",
        None => "schedule",
    }
}

fn unset(row: &mut Value, names: &[&str]) {
    if let Some(row) = row.as_object_mut() {
        names.iter().for_each(|name| drop(row.shift_remove(*name)));
    }
}

/// One of the fixed lines of a run, with what a client needs to word it in its own language.
fn say(run: &mut Value, field: &str, key: &str, params: Value) {
    static LINES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("routine_lines.json")).expect("part of this program")
    });
    let words = |value: &Value| match value {
        Value::String(said) => LINES.get(said).unwrap_or(said).clone(),
        other => other.to_string(),
    };
    let named = |name: &str| params.get(name).map(words);
    let line = lines::fill(&LINES[key], named);
    run[field] = cut_at(&line, LINE_MAX).into();
    run[&format!("{field}Code")] = key.into();
    match params.as_object().is_some_and(Map::is_empty) {
        true => unset(run, &[&format!("{field}Params")]),
        false => run[&format!("{field}Params")] = params,
    }
}

fn say_plain(run: &mut Value, field: &str, line: &str) {
    unset(run, &[&format!("{field}Code"), &format!("{field}Params")]);
    run[field] = cut_at(line, LINE_MAX).into();
}

/// Why this server leaves the automation alone; the Node server runs it.
pub fn unported(routine: &Value, view: &View) -> Option<&'static str> {
    let set = |name: &str| !matches!(&routine[name], Value::Null | Value::Bool(false));
    let listed = |name: &str| {
        routine[name]
            .as_array()
            .is_some_and(|list| !list.is_empty())
    };
    Some(match () {
        () if set("script") => "it runs a script",
        () if listed("checks") => "it checks connected apps first",
        () if text(routine, "target") == "room-goal" => "it is a room's goal",
        () if text(routine, "runOn") == "cloud" => "it runs on a cloud computer",
        () if listed("botIds") => "it runs for several bots",
        () if set("computer") || set("useLentComputer") => "it works on another computer",
        () if set("access") => "it is limited to reading and drafts",
        () if set("deliver") => "it reports to the daily brief",
        () if routine["schedule"]["type"] == "limit_reset" => "it waits for a usage limit",
        () if view
            .get(text(routine, "botId"))
            .is_some_and(|bot| !bot.runs_here) =>
        {
            "its bot does not run on Pi"
        }
        () => return None,
    })
}

/// A failure's words without what changes from one run to the next (server/routine-outcomes.ts).
fn shape(why: &str) -> String {
    static PATTERNS: LazyLock<[(Regex, &str); 5]> = LazyLock::new(|| {
        [
            (
                r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?",
                "<time>",
            ),
            (r"(?:\b[A-Za-z]:)?(?:[\\/][\w.@~+-]+){2,}[\\/]?", "<path>"),
            (
                r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
                "<id>",
            ),
            (
                r"\b[a-z]{2,8}_[A-Za-z0-9]{8,}\b|\b(?=[0-9a-f]*\d)(?=[0-9a-f]*[a-f])[0-9a-f]{12,}\b",
                "<id>",
            ),
            (r"(?<![\w.-])\d{4,}(?![\w-]|\.\d)", "#"),
        ]
        .map(|(pattern, with)| (Regex::new(pattern).expect("the pattern is fixed"), with))
    });
    let mut shape = why.to_owned();
    for (pattern, with) in &*PATTERNS {
        shape = pattern.replace_all(&shape, with);
    }
    let words: Vec<&str> = shape.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

impl Book {
    pub fn read(data: &Path) -> Result<Self, Error> {
        let kept = stored::read(data, "routines.json")?;
        let mut file: Map<String, Value> = match kept {
            Some(kept) => stored::lossy(&kept)?,
            None => json!({ "version": 1, "frozenResultsCleared": true, "routines": [], "runs": [], "noStartOffsChecked": true, "oneConversationDefaulted": true })
                .as_object()
                .cloned()
                .expect("it was just written"),
        };
        let mut rows = |name: &str| match file.get_mut(name).map(Value::take) {
            Some(Value::Array(rows)) => rows,
            _ => Vec::new(),
        };
        Ok(Self {
            routines: rows("routines"),
            runs: rows("runs"),
            file,
            now: now() as i64,
            touched: Vec::new(),
        })
    }

    pub fn changed(&self) -> bool {
        !self.touched.is_empty()
    }

    /// Saves it whole, and returns what every open window is told.
    pub fn save(mut self, data: &Path, view: &View) -> Result<Vec<Value>, Error> {
        self.evict();
        let shown = |rows: &[Value], id: &str| {
            let row = rows.iter().rfind(|row| text(row, "id") == id)?;
            Some(row.clone())
        };
        let mut told: Vec<Value> = Vec::new();
        for touched in &self.touched {
            let event = match touched {
                Touched::Run(id) => {
                    shown(&self.runs, id).map(|run| json!({ "kind": "routine.run", "run": run }))
                }
                Touched::Routine(id) => shown(&self.routines, id)
                    .map(|routine| self.with_health(&routine, view))
                    .transpose()?
                    .map(|routine| json!({ "kind": "routine", "routine": routine })),
                Touched::Deleted(id) => Some(json!({ "kind": "routine.deleted", "routineId": id })),
            };
            told.extend(event);
        }
        self.file.insert("routines".into(), self.routines.into());
        self.file.insert("runs".into(), self.runs.into());
        stored::write(data, "routines.json", &serde_json::to_string(&self.file)?)?;
        Ok(told)
    }

    pub fn with_health(&self, routine: &Value, view: &View) -> Result<Value, Error> {
        automations::one(routine, &self.runs, unported(routine, view))
    }

    /// The oldest ended runs of whichever automation has the most (server/routine-run-history.ts).
    fn evict(&mut self) {
        while self.runs.len() > MAX_RUNS {
            let mut held: Vec<(&str, usize)> = Vec::new();
            for run in self.runs.iter().filter(|run| !active(run)) {
                let id = text(run, "routineId");
                match held.iter_mut().find(|(known, _)| *known == id) {
                    Some((_, count)) => *count += 1,
                    None => held.push((id, 1)),
                }
            }
            let most = held.iter().map(|(_, count)| *count).max();
            let Some((most, _)) = held.iter().find(|(_, count)| Some(*count) == most) else {
                return;
            };
            let oldest = |run: &Value| text(run, "routineId") == *most && !active(run);
            let at = self.runs.iter().position(oldest);
            self.runs.remove(at.expect("it was just counted"));
        }
    }

    fn touch(&mut self, touched: Touched) {
        if !self.touched.contains(&touched) {
            self.touched.push(touched);
        }
    }

    pub fn routine(&self, id: &str) -> Option<&Value> {
        self.routines
            .iter()
            .find(|routine| text(routine, "id") == id)
    }

    pub fn edit_routine(&mut self, id: &str) -> Option<&mut Value> {
        let at = self
            .routines
            .iter()
            .position(|routine| text(routine, "id") == id)?;
        self.touch(Touched::Routine(id.to_owned()));
        Some(&mut self.routines[at])
    }

    pub fn run(&self, id: &str) -> Option<&Value> {
        self.runs.iter().rfind(|run| text(run, "id") == id)
    }

    pub fn edit_run(&mut self, id: &str) -> Option<&mut Value> {
        let at = self.runs.iter().rposition(|run| text(run, "id") == id)?;
        self.touch(Touched::Run(id.to_owned()));
        Some(&mut self.runs[at])
    }

    pub fn add_routine(&mut self, routine: Value) {
        self.touch(Touched::Routine(text(&routine, "id").to_owned()));
        self.routines.insert(0, routine);
    }

    pub fn add_run(&mut self, run: Value) {
        self.touch(Touched::Run(text(&run, "id").to_owned()));
        self.runs.push(run);
    }

    /// The automation goes, and what of it had not started or waited; returns the conversations whose turn stops.
    pub fn remove_routine(&mut self, id: &str) -> Option<Vec<String>> {
        let at = self
            .routines
            .iter()
            .position(|routine| text(routine, "id") == id)?;
        self.routines.remove(at);
        let seen = self.now;
        for run in self
            .runs
            .iter_mut()
            .filter(|run| text(run, "routineId") == id)
        {
            let problem = ["failed", "missed"].contains(&text(run, "status"));
            if problem && run["seenAt"].as_f64().unwrap_or(0.0) == 0.0 {
                run["seenAt"] = seen.into();
            }
        }
        let stopped = self.let_go(id, "deleted");
        self.touch(Touched::Deleted(id.to_owned()));
        Some(stopped)
    }

    /// Runs that had not started, or waited for the owner, end with the change to their automation.
    pub fn let_go(&mut self, routine: &str, change: &str) -> Vec<String> {
        let mut stopped = Vec::new();
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|run| text(run, "routineId") == routine)
            .filter(|run| ["queued", "waiting"].contains(&text(run, "status")))
            .map(|run| text(run, "id").to_owned())
            .collect();
        let now = self.now;
        for id in ids {
            let run = self.edit_run(&id).expect("it was just found");
            if run["status"] == "waiting" {
                let why = format!("The routine was {change} while this run waited for you");
                run["error"] = why.into();
                stopped.extend(run["threadId"].as_str().map(str::to_owned));
            } else if change == "paused" {
                run["error"] = "The routine was paused before this run started".into();
            }
            run["status"] = "cancelled".into();
            run["finishedAt"] = now.into();
            unset(run, &["attention"]);
        }
        stopped
    }

    /// Where the runs report: the chat chosen for them, else the one they last reported to, else the bot's main one
    /// (server/automation-destinations.ts).
    fn results(&mut self, routine: &Value, view: &View) -> Option<String> {
        let bot = view.get(text(routine, "botId"))?;
        let named = |thread: &Value| thread.as_str().map(str::to_owned);
        if bot.takes(&routine["resultsThreadId"]) {
            return named(&routine["resultsThreadId"]);
        }
        if routine["resultsThreadId"].is_null() {
            let id = text(routine, "id");
            let posted = self.runs.iter().rev().find(|run| {
                text(run, "routineId") == id
                    && run["botId"] == routine["botId"]
                    && run["report"]["state"] == "posted"
            });
            let last = match &routine["lastReportedThreadId"] {
                Value::Null => posted.map_or(&Value::Null, |run| &run["report"]["threadId"]),
                last => last,
            };
            if bot.takes(last) {
                return named(last);
            }
        } else if let Some(kept) = self.edit_routine(text(routine, "id")) {
            unset(kept, &["resultsThreadId"]);
            kept["updatedAt"] = (time(kept, "updatedAt").unwrap_or(0) + 1).into();
        }
        bot.main.clone()
    }

    fn row(&mut self, routine: &Value, due: i64, trigger: &str, view: &View) -> Value {
        let results = self.results(routine, view);
        let mut run = json!({
            "id": uuid(),
            "routineId": routine["id"],
            "routineName": routine["name"],
            "prompt": routine["prompt"],
            "durationMinutes": routine["durationMinutes"],
        });
        for name in ["timeoutMinutes", "pushLine"] {
            if !routine[name].is_null() {
                run[name] = routine[name].clone();
            }
        }
        let attachments = &routine["attachments"];
        run["attachments"] = match attachments {
            Value::Array(_) => attachments.clone(),
            _ => json!([]),
        };
        run["target"] = "bot".into();
        run["botId"] = routine["botId"].clone();
        run["runOn"] = "maus".into();
        if routine["sameConversation"] == true {
            run["sameConversation"] = true.into();
        }
        run["scheduledFor"] = due.into();
        run["status"] = "queued".into();
        run["manual"] = (trigger == "manual").into();
        run["triggerSource"] = trigger.into();
        if !routine["sourceThreadId"].is_null() {
            run["sourceThreadId"] = routine["sourceThreadId"].clone();
        }
        if let Some(results) = results {
            run["resultsThreadId"] = results.into();
        }
        run["createdAt"] = self.now.into();
        run
    }

    /// The run an outside event already started, however often it is sent.
    pub fn received(&self, webhook: &str, delivery: &str) -> Option<String> {
        let known = |of: &&Value| of["webhookId"] == *webhook && of["deliveryId"] == *delivery;
        let receipts = self
            .file
            .get("webhookRunReceipts")
            .and_then(Value::as_array);
        let since = self.now - EVENT_WINDOW;
        let mut receipts = receipts.into_iter().flatten();
        let receipt = receipts.find(|one| known(one) && time(one, "acceptedAt") >= Some(since));
        let run = || self.runs.iter().find(|run| known(run) && active(run));
        receipt
            .map(|receipt| text(receipt, "runId").to_owned())
            .or_else(|| run().map(|run| text(run, "id").to_owned()))
    }

    /// An outside event's run, kept with the receipt that makes sending it again start nothing.
    pub fn accept(&mut self, run: Value) {
        let since = self.now - EVENT_WINDOW;
        let receipts = self
            .file
            .entry("webhookRunReceipts")
            .or_insert_with(|| json!([]));
        if let Some(receipts) = receipts.as_array_mut() {
            receipts.retain(|one| time(one, "acceptedAt") >= Some(since));
            receipts.push(json!({
                "webhookId": run["webhookId"],
                "deliveryId": run["deliveryId"],
                "runId": run["id"],
                "acceptedAt": self.now,
            }));
        }
        self.add_run(run);
    }

    /// The owner starts one now.
    pub fn run_now(&mut self, id: &str, view: &View) -> Option<Value> {
        let routine = self.routine(id)?.clone();
        let run = self.row(&routine, self.now, "manual", view);
        self.add_run(run.clone());
        Some(run)
    }

    /// Runs the last process left unfinished: each starts once more, one after another, or ends.
    pub fn recover(&mut self) -> Vec<Trouble> {
        let cut: Vec<String> = self
            .runs
            .iter()
            .filter(|run| started(run) && text(run, "target") == "bot")
            .filter(|run| run["status"] == "running" || run["attention"] != HANDED)
            .map(|run| text(run, "id").to_owned())
            .collect();
        let (now, mut lost) = (self.now, Vec::new());
        for (at, id) in cut.iter().enumerate() {
            let run = self.edit_run(id).expect("it was just found");
            unset(run, &["asked"]);
            if run["retried"].is_null() {
                run["status"] = "queued".into();
                run["retried"] = "restarted".into();
                run["retryAt"] = (now + RETRY + at as i64 * RESTART_STAGGER).into();
                let key = "routines.server.retryAfterRestart";
                say(run, "attention", key, json!({}));
                unset(run, &["error"]);
            } else {
                lost.extend(self.fail(id, RESTARTED, false));
            }
        }
        lost
    }

    /// Automations set to run when the app opens: at most once in half an hour, however often it is opened.
    pub fn at_start(&mut self, view: &View) {
        const GAP: i64 = 30 * MINUTE;
        let last = self.file.get("startupLaunchId").and_then(Value::as_str);
        let last = last.and_then(|last| last.strip_prefix("at:")?.parse::<i64>().ok());
        if last.is_some_and(|last| (last..last + GAP).contains(&self.now)) {
            return;
        }
        let flagged: Vec<Value> = self
            .routines
            .iter()
            .filter(|routine| routine["enabled"] == true && routine["runOnStartup"] == true)
            .filter(|routine| routine["schedule"]["type"] != "once")
            .filter(|routine| unported(routine, view).is_none())
            .filter(|routine| time(routine, "nextRunAt").is_none_or(|next| next > self.now))
            .filter(|routine| self.behind(text(routine, "id")).is_none())
            .cloned()
            .collect();
        if flagged.is_empty() {
            return;
        }
        let marker = format!("at:{}", self.now);
        self.file.insert("startupLaunchId".into(), marker.into());
        for routine in flagged {
            let run = self.row(&routine, self.now, "startup", view);
            self.add_run(run);
        }
    }

    /// The unfinished run an occurrence is skipped behind (`blockingRun` in server/routine-skips.ts).
    fn behind(&self, routine: &str) -> Option<&Value> {
        let own = |run: &&Value| text(run, "routineId") == routine && active(run);
        let runs = || self.runs.iter().filter(own);
        let waits = |run: &&Value| run["status"] == "waiting" && !run["waitingSince"].is_null();
        let waiting = runs().find(waits);
        waiting
            .or_else(|| runs().find(|run| run["status"] != "queued"))
            .or_else(|| runs().next())
    }

    /// The automation's ended runs, newest first.
    fn outcomes(&self, routine: &str) -> Vec<&Value> {
        let ended = |run: &&Value| ["failed", "completed"].contains(&text(run, "status"));
        let own = self.runs.iter().rev();
        let own = own.filter(|run| text(run, "routineId") == routine);
        let mut outcomes: Vec<&Value> = own.filter(ended).collect();
        outcomes.sort_by_key(|run| std::cmp::Reverse((ended_at(run), time(run, "createdAt"))));
        outcomes
    }

    /// The newest runs in a row that started and failed since the automation last changed.
    fn failures(&self, routine: &Value) -> Vec<&Value> {
        let changed = time(routine, "updatedAt").unwrap_or(0);
        self.outcomes(text(routine, "id"))
            .into_iter()
            .take_while(|run| {
                run["status"] == "failed"
                    && time(run, "createdAt").unwrap_or(0) >= changed
                    && run["ownerCause"].is_null()
            })
            .filter(|run| !run["startedAt"].is_null())
            .collect()
    }

    /// Until when an automation that keeps failing waits, and the run that is counted from.
    fn spaced(&self, routine: &Value) -> Option<(i64, String)> {
        let failed = self.failures(routine);
        let last = failed.first()?;
        let wait = match failed.len() {
            0..FAILURES_BEFORE_SPACING => return None,
            FAILURES_BEFORE_SPACING => FIRST_SPACING,
            _ => LATER_SPACING,
        };
        Some((ended_at(last) + wait, text(last, "id").to_owned()))
    }

    /// Makes the runs that are due, and moves each automation to its next time. Returns the missed ones the owner hears
    /// of, and the conversations of waiting runs that gave way.
    pub fn due(&mut self, view: &View) -> (Vec<Trouble>, Vec<String>) {
        let now = self.now;
        let (mut missed, mut stopped, mut late) = (Vec::new(), Vec::new(), 0);
        let due: Vec<Value> = self
            .routines
            .iter()
            .filter(|routine| routine["enabled"] == true)
            .filter(|routine| time(routine, "nextRunAt").is_some_and(|next| next <= now))
            .filter(|routine| view.contains_key(text(routine, "botId")))
            .filter(|routine| unported(routine, view).is_none())
            .cloned()
            .collect();
        for routine in due {
            let Ok((_, schedule)) = Schedule::read(&routine["schedule"], now) else {
                continue;
            };
            let id = text(&routine, "id").to_owned();
            let first = time(&routine, "nextRunAt").expect("it was just read");
            let stale: Vec<String> = self
                .runs
                .iter()
                .filter(|run| text(run, "routineId") == id && run["status"] == "waiting")
                .filter(|run| run["attention"] != HANDED)
                .filter(|run| time(run, "waitingSince").is_some_and(|at| at <= first - HELD_UP))
                .map(|run| text(run, "id").to_owned())
                .collect();
            for id in stale {
                stopped.extend(self.cancel(&id, Some(SUPERSEDED)));
            }
            let is_late = now - first > LATE;
            let (latest, count, before) = if is_late {
                schedule.passed(first, now)
            } else {
                (first, 1, first)
            };
            let why = "routines.server.part.computerOff";
            let down = |run: &mut Value, count: u64, last: i64, told: bool| {
                let key = match (count, told) {
                    (2.., _) => "routines.server.missedMany",
                    (_, false) => "routines.server.missedOne",
                    (_, true) => "routines.server.missedTooLate",
                };
                let params = match key {
                    "routines.server.missedMany" => json!({ "count": count, "why": why }),
                    "routines.server.missedOne" => json!({ "why": why }),
                    _ => json!({ "why": why, "hours": CATCH_UP / HOUR }),
                };
                run["status"] = "missed".into();
                run["finishedAt"] = now.into();
                say(run, "error", key, params);
                if !told {
                    run["seenAt"] = now.into();
                }
                if count > 1 || !told {
                    run["skipped"] = json!({ "count": count, "firstAt": first, "lastAt": last, "behind": format!("down:computer:{now}") });
                    if told {
                        run["skipped"]["told"] = true.into();
                    }
                }
            };
            let waits = self.behind(&id).map(|run| {
                let status = text(run, "status");
                let since = time(run, "waitingSince").filter(|_| status == "waiting");
                let why = match status {
                    "queued" => "routines.server.part.notStarted",
                    "waiting" if since.is_some() => "routines.server.part.stillWaiting",
                    _ => "routines.server.part.stillRunning",
                };
                (text(run, "id").to_owned(), why, since)
            });
            let queued = self.runs.iter().any(|run| {
                text(run, "routineId") == id
                    && run["status"] == "queued"
                    && trigger(run) == "schedule"
            });
            let waits = waits
                .filter(|_| routine["overlap"] != "queue" || queued)
                .or_else(|| {
                    let (until, last) = self.spaced(&routine)?;
                    let why = "routines.server.part.runsFailed";
                    (until > now).then(|| (format!("failed:{last}"), why, None))
                })
                .filter(|_| !schedule.is_once());
            if now - latest > CATCH_UP {
                let mut run = self.row(&routine, first, "schedule", view);
                down(&mut run, count, latest, true);
                missed.push(Trouble {
                    detail: text(&run, "error").to_owned(),
                    run: run.clone(),
                });
                self.add_run(run);
            } else if let Some((behind, why, since)) = waits {
                self.skip(
                    &routine,
                    (&behind, why, since),
                    (first, latest, count),
                    view,
                )
                .into_iter()
                .for_each(|run| {
                    missed.push(Trouble {
                        detail: text(&run, "error").to_owned(),
                        run,
                    });
                });
            } else {
                if count > 1 {
                    let mut older = self.row(&routine, first, "schedule", view);
                    down(&mut older, count - 1, before, false);
                    self.add_run(older);
                }
                let mut run = self.row(&routine, latest, "schedule", view);
                if is_late {
                    if late % 40 > 0 {
                        run["retryAt"] = (now + late % 40 * STAGGER).into();
                    }
                    late += 1;
                }
                self.add_run(run);
            }
            let next = if schedule.is_once() {
                None
            } else {
                schedule.next(now.max(latest))
            };
            let routine = self.edit_routine(&id).expect("it was just read");
            routine["nextRunAt"] = json!(next);
            if next.is_none() {
                routine["enabled"] = false.into();
                let changed = time(routine, "updatedAt").unwrap_or(0) + 1;
                routine["updatedAt"] = now.max(changed).into();
            }
        }
        (missed, stopped)
    }

    /// Counts occurrences that do not run on the one row of their cause (`recordSkip` in server/routine-skips.ts).
    /// Returns the row the owner is told of.
    fn skip(
        &mut self,
        routine: &Value,
        (behind, why, since): (&str, &str, Option<i64>),
        (first, last, count): (i64, i64, u64),
        view: &View,
    ) -> Option<Value> {
        let now = self.now;
        let known = |run: &Value| {
            run["routineId"] == routine["id"]
                && run["status"] == "missed"
                && run["skipped"]["behind"] == *behind
        };
        let known = self.runs.iter().rfind(|run| known(run));
        let known = known.map(|run| text(run, "id").to_owned());
        let id = match &known {
            Some(id) => id.clone(),
            None => {
                let run = self.row(routine, last, "schedule", view);
                let id = text(&run, "id").to_owned();
                self.add_run(run);
                id
            }
        };
        let kept = self.edit_routine(text(routine, "id")).expect("it is due");
        kept["skippedRuns"] = (kept["skippedRuns"].as_u64().unwrap_or(0) + count).into();
        kept["lastSkippedAt"] = last.into();
        let run = self.edit_run(&id).expect("it was just found or added");
        let before = run["skipped"]["count"].as_u64().unwrap_or(0);
        let from = time(&run["skipped"], "firstAt").unwrap_or(first);
        let told = run["skipped"]["told"] == true;
        let count = before + count;
        run["skipped"] =
            json!({ "count": count, "firstAt": from, "lastAt": last, "behind": behind });
        let tell = !told && since.is_some_and(|since| last >= since + HELD_UP);
        if told || tell {
            run["skipped"]["told"] = true.into();
        }
        run["status"] = "missed".into();
        run["finishedAt"] = now.into();
        if count == 1 {
            say(
                run,
                "error",
                "routines.server.skippedOne",
                json!({ "why": why }),
            );
        } else {
            let params = json!({ "count": count, "why": why });
            say(run, "error", "routines.server.skippedMany", params);
        }
        if tell {
            unset(run, &["seenAt"]);
        } else if known.is_none() {
            run["seenAt"] = now.into();
        }
        tell.then(|| run.clone())
    }

    /// Runs whose turn it is; the rest is marked as held up. `busy` tells whether something runs in a conversation.
    pub fn ready(
        &mut self,
        view: &View,
        busy: impl Fn(&str) -> bool,
    ) -> (Vec<Value>, Vec<Trouble>) {
        let (now, mut ready, mut lost) = (self.now, Vec::<Value>::new(), Vec::new());
        let queued: Vec<Value> = self
            .runs
            .iter()
            .filter(|run| run["status"] == "queued" && text(run, "target") != "room-goal")
            .filter(|run| time(run, "retryAt").is_none_or(|at| at <= now))
            .cloned()
            .collect();
        for run in queued {
            let id = text(&run, "id").to_owned();
            let from_schedule = trigger(&run) == "schedule";
            let Some(bot) = view.get(text(&run, "botId")) else {
                lost.extend(self.fail(&id, DELETED_BOT, false));
                continue;
            };
            let routine = self.routine(text(&run, "routineId")).cloned();
            if let Some(routine) = &routine
                && unported(routine, view).is_some()
                && from_schedule
            {
                continue;
            }
            let read = routine.as_ref().filter(|_| from_schedule);
            let schedule = read.and_then(|routine| Schedule::read(&routine["schedule"], now).ok());
            if let Some((_, schedule)) = &schedule
                && let Some((latest, may)) = schedule.may_start(now)
            {
                if latest > time(&run, "scheduledFor") {
                    self.edit_run(&id).expect("it is queued")["scheduledFor"] = json!(latest);
                }
                if !may {
                    if schedule.next(now).is_none() {
                        let why = "The routine ended before this scheduled run could start";
                        let run = self.edit_run(&id).expect("it is queued");
                        say_plain(run, "error", why);
                        run["status"] = "missed".into();
                        run["finishedAt"] = now.into();
                    }
                    continue;
                }
            }
            let joins = self.joins(&run, bot);
            let turns = from_schedule || run["sameConversation"] == true;
            let own = |other: &Value| {
                other["routineId"] == run["routineId"] && other["botId"] == run["botId"]
            };
            let held = turns
                && (self.runs.iter().any(|other| own(other) && started(other))
                    || ready.iter().any(own));
            if held || bot.at_limit || joins.as_deref().is_some_and(&busy) {
                let since = time(&run, "deferredAt");
                let row = self.edit_run(&id).expect("it is queued");
                match since {
                    None => row["deferredAt"] = now.into(),
                    Some(since) if from_schedule && !held && now - since >= BUSY_WAIT => {
                        let params = json!({ "minutes": BUSY_WAIT / MINUTE });
                        say(row, "error", "routines.server.busyTooLong", params);
                        row["status"] = "missed".into();
                        row["finishedAt"] = now.into();
                        lost.push(Trouble {
                            detail: text(row, "error").to_owned(),
                            run: row.clone(),
                        });
                    }
                    Some(_) => {}
                }
                continue;
            }
            let mut run = self.run(&id).expect("it is queued").clone();
            if let Some(joins) = joins {
                run["threadId"] = joins.into();
            }
            ready.push(run);
        }
        (ready, lost)
    }

    /// The conversation a run goes on in instead of one of its own.
    fn joins(&self, run: &Value, bot: &BotView) -> Option<String> {
        let there = |thread: &&str| bot.threads.contains_key(*thread);
        if let Some(own) = run["threadId"].as_str() {
            return Some(own.to_owned()).filter(|own| there(&&**own));
        }
        if run["sameConversation"] != true {
            return None;
        }
        let earlier = |other: &&Value| {
            other["id"] != run["id"]
                && other["routineId"] == run["routineId"]
                && other["botId"] == run["botId"]
                && !other["threadId"].is_null()
        };
        let due = |run: &&Value| time(run, "scheduledFor");
        let earlier = self.runs.iter().rev().filter(earlier).max_by_key(due)?;
        earlier["threadId"]
            .as_str()
            .filter(there)
            .map(str::to_owned)
    }

    /// The report the automation's last run left, for one that is told of it (`continuityCarry`).
    pub fn carried(&self, run: &Value) -> Option<(i64, String)> {
        let routine = self.routine(text(run, "routineId"))?;
        let carries = |other: &&&Value| {
            other["status"] == "completed"
                && other["botId"] == run["botId"]
                && other["runOn"] == run["runOn"]
                && !text(other, "output").trim().is_empty()
        };
        let outcomes = self.outcomes(text(run, "routineId"));
        let last = outcomes
            .iter()
            .find(carries)
            .filter(|_| routine["continuity"] == true)?;
        Some((ended_at(last), text(last, "output").trim().to_owned()))
    }

    /// False where the run is no longer waiting to start.
    pub fn begin(&mut self, id: &str, thread: &str) -> bool {
        let now = self.now;
        if self.run(id).is_none_or(|run| run["status"] != "queued") {
            return false;
        }
        let run = self.edit_run(id).expect("it was just found");
        run["threadId"] = thread.into();
        run["startedAt"] = now.into();
        run["status"] = "running".into();
        unset(run, &["attention", "attentionCode", "attentionParams"]);
        true
    }

    /// The run asks the owner, or goes on.
    pub fn asks(&mut self, id: &str, question: Option<&str>) {
        let now = self.now;
        if self.run(id).is_none_or(|run| !started(run)) {
            return;
        }
        let run = self.edit_run(id).expect("it was just found");
        match question {
            Some(question) => {
                run["status"] = "waiting".into();
                run["waitingSince"] = now.into();
                run["attention"] = cut_at(question, LINE_MAX).into();
            }
            None => {
                let waited = time(run, "waitingSince").map_or(0, |since| now - since);
                run["waitedMs"] = (time(run, "waitedMs").unwrap_or(0) + waited).into();
                run["status"] = "running".into();
                unset(run, &["attention", "waitingSince"]);
            }
        }
    }

    /// Its turn is over and its teammates' results are still to come.
    pub fn hands_on(&mut self, id: &str) {
        self.asks(id, Some(HANDED));
    }

    /// The results are back and it works again.
    pub fn goes_on(&mut self, id: &str) {
        if self.run(id).is_some_and(|run| run["status"] == "waiting") {
            self.asks(id, None);
        }
    }

    pub fn complete(&mut self, id: &str, said: &str, worked: Option<u64>) {
        let now = self.now;
        if self.run(id).is_none_or(|run| !started(run)) {
            return;
        }
        let run = self.edit_run(id).expect("it was just found");
        run["status"] = "completed".into();
        run["finishedAt"] = now.into();
        let output = clipped(said.trim_matches(is_js_space));
        if !output.is_empty() {
            run["output"] = output.into();
        }
        if let Some(worked) = worked {
            run["workedMs"] = worked.into();
        }
        unset(run, &["attention", "error", "errorCode", "errorParams"]);
        run["report"] = json!({ "state": "pending" });
    }

    /// The turn failed: once more after a moment, unless it had its second start already or `last` says it is over.
    pub fn failed(&mut self, id: &str, why: &str, said: &str, last: bool) -> Option<Trouble> {
        let now = self.now;
        let run = self.run(id).filter(|run| started(run))?;
        if last {
            return self.fail(id, why, false);
        }
        if !run["retried"].is_null() {
            return self.fail(id, why, true);
        }
        let run = self.edit_run(id).expect("it was just found");
        run["status"] = "queued".into();
        run["retried"] = "failed".into();
        run["retryAt"] = (now + RETRY).into();
        let output = clipped(said.trim_matches(is_js_space));
        if !output.is_empty() {
            run["output"] = output.into();
        }
        let params = json!({ "why": "routines.server.part.failed", "failure": why });
        say(run, "attention", "routines.server.retryAfter", params);
        unset(run, &["error"]);
        None
    }

    /// Ends the run as failed. `None` where the owner heard the same of the run before it.
    pub fn fail(&mut self, id: &str, why: &str, again: bool) -> Option<Trouble> {
        let run = self.edit_run(id)?;
        if again {
            let params = json!({ "failure": why });
            say(run, "error", "routines.server.failedAfterRetry", params);
        } else {
            say_plain(run, "error", why);
        }
        self.end_failed(id);
        self.trouble(id)
    }

    fn end_failed(&mut self, id: &str) {
        let now = self.now;
        let run = self.edit_run(id).expect("the caller found it");
        run["status"] = "failed".into();
        run["finishedAt"] = now.into();
        if !text(run, "output").is_empty() {
            run["partial"] = true.into();
        }
        unset(run, &["attention", "attentionCode", "attentionParams"]);
    }

    /// What the owner is told of a run that just failed, which its chat then says too.
    fn trouble(&mut self, id: &str) -> Option<Trouble> {
        let run = self.run(id)?.clone();
        let detail = self.failure_detail(&run);
        if detail == text(&run, "error") {
            let before = self.outcomes(text(&run, "routineId"));
            let before = before.iter().find(|other| other["id"] != run["id"]);
            let same = before.is_some_and(|before| {
                before["status"] == "failed" && shape(text(before, "error")) == shape(&detail)
            });
            if same {
                return None;
            }
        }
        if !run["threadId"].is_null() {
            let kept = self.edit_run(id).expect("it was just read");
            kept["report"] = json!({ "state": "pending" });
        }
        Some(Trouble { run, detail })
    }

    /// The run's error, and where its automation is slowed down for it, that too.
    pub fn failure_detail(&self, run: &Value) -> String {
        let error = text(run, "error");
        let routine = self.routine(text(run, "routineId"));
        let begins_spacing = routine.is_some_and(|routine| {
            let failed = self.failures(routine);
            routine["enabled"] == true
                && failed.len() == FAILURES_BEFORE_SPACING
                && failed[0]["id"] == run["id"]
        });
        if !begins_spacing {
            return error.to_owned();
        }
        format!(
            "{error} {FAILURES_BEFORE_SPACING} runs in a row failed. It stays on, and tries again less often until a run completes."
        )
    }

    /// Returns the conversation whose turn stops.
    pub fn cancel(&mut self, id: &str, why: Option<&str>) -> Option<String> {
        let now = self.now;
        self.run(id).filter(|run| active(run))?;
        let run = self.edit_run(id).expect("it was just found");
        run["status"] = "cancelled".into();
        run["finishedAt"] = now.into();
        unset(run, &["attention", "attentionCode", "attentionParams"]);
        if let Some(why) = why {
            say_plain(run, "error", why);
        }
        run["threadId"].as_str().map(str::to_owned)
    }

    /// Runs that worked longer than they may.
    pub fn over_limit(
        &mut self,
        worked: impl Fn(&str) -> Option<u64>,
    ) -> (Vec<Trouble>, Vec<String>) {
        let now = self.now;
        let mut over = Vec::new();
        for run in self.runs.iter().filter(|run| run["status"] == "running") {
            let id = text(run, "id");
            let own = time(run, "timeoutMinutes");
            let waited = time(run, "waitedMs").unwrap_or(0);
            let long = match own {
                Some(_) => now - time(run, "startedAt").unwrap_or(now) - waited,
                None => worked(id).unwrap_or(0) as i64 - waited,
            };
            if long >= own.unwrap_or(RUN_LIMIT) * MINUTE {
                over.push((id.to_owned(), own, text(run, "threadId").to_owned()));
            }
        }
        let (mut lost, mut stopped) = (Vec::new(), Vec::new());
        for (id, own, thread) in over {
            let run = self.edit_run(&id).expect("it was just found");
            match own {
                Some(minutes) => {
                    let params = json!({ "minutes": minutes });
                    say(run, "error", "routines.server.overOwnLimit", params);
                }
                None => {
                    let params = json!({ "hours": RUN_LIMIT / 60 });
                    say(run, "error", "routines.server.overLimit", params);
                }
            }
            self.end_failed(&id);
            lost.extend(self.trouble(&id));
            stopped.push(thread);
        }
        (lost, stopped)
    }

    /// When something here next needs a look.
    pub fn next_look(&self, view: &View) -> i64 {
        let due = self
            .routines
            .iter()
            .filter(|routine| routine["enabled"] == true && unported(routine, view).is_none())
            .filter(|routine| view.contains_key(text(routine, "botId")))
            .filter_map(|routine| time(routine, "nextRunAt"));
        let runs = self
            .runs
            .iter()
            .filter_map(|run| match text(run, "status") {
                "queued" if text(run, "target") != "room-goal" => {
                    let soon = self.now + 15_000;
                    Some(time(run, "retryAt").map_or(soon, |at| at.max(self.now + 1_000)))
                }
                "running" => Some(self.now + MINUTE),
                _ => None,
            });
        due.chain(runs).min().unwrap_or(i64::MAX)
    }

    /// Whether the computer should stay awake for an automation (`wakeHoldOf` in server/routine-due.ts).
    pub fn wake_hold(&self, view: &View) -> Value {
        let later = |run: &Value| {
            time(run, "retryAt").is_some_and(|at| at > self.now) && run["status"] == "queued"
        };
        if self.runs.iter().any(|run| active(run) && !later(run)) {
            return json!({ "hold": true, "reason": "running" });
        }
        match self.next_look(view) {
            at if at <= self.now + HOUR => json!({ "hold": true, "reason": "due", "at": at }),
            _ => json!({ "hold": false }),
        }
    }
}

/// A reply cut for the run's row, with the question it ends on kept (`clipRunOutput` in server/routine-lines.ts).
fn clipped(said: &str) -> String {
    use omb_gate::json::utf16_len;
    if utf16_len(said) <= OUTPUT_MAX {
        return said.to_owned();
    }
    let closing = said
        .match_indices('\n')
        .map(|(at, _)| &said[at + 1..])
        .rfind(|rest| {
            let mut lines = rest.lines().filter(|line| !line.trim().is_empty());
            let asks = lines
                .next()
                .is_some_and(|line| starts_with(line, "needs input:"));
            let default = lines.next();
            asks && default.is_none_or(|line| starts_with(line, "default:"))
                && lines.next().is_none()
        })
        .map(str::trim);
    match closing {
        None => cut_at(said, OUTPUT_MAX).to_owned(),
        Some(closing) if utf16_len(closing) + 3 >= OUTPUT_MAX => {
            format!("{}…", cut_at(closing, OUTPUT_MAX - 1))
        }
        Some(closing) => {
            let room = OUTPUT_MAX - utf16_len(closing) - 3;
            format!("{}\n…\n{closing}", cut_at(said, room).trim_end())
        }
    }
}

fn starts_with(line: &str, word: &str) -> bool {
    line.trim_start()
        .get(..word.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(word))
}

/// The question a reply ends on (`needsInputQuestion` in server/runtime-coordinator.ts).
pub fn question(said: &str) -> Option<(String, String)> {
    const NOTHING: [&str; 27] = [
        "none",
        "nothing",
        "n/a",
        "nil",
        "-",
        "—",
        "无",
        "無",
        "没有",
        "沒有",
        "无需",
        "暂无",
        "なし",
        "없음",
        "нет",
        "ninguna",
        "ninguno",
        "nada",
        "aucune",
        "aucun",
        "rien",
        "keine",
        "nichts",
        "nenhuma",
        "nenhum",
        "không",
        "ไม่มี",
    ];
    let lines: Vec<&str> = said.split('\n').collect();
    let filled = |to: usize| lines[..to].iter().rposition(|line| !line.trim().is_empty());
    let last = filled(lines.len())?;
    let at = if starts_with(lines[last], "default:") {
        filled(last)?
    } else {
        last
    };
    let line = lines[at].trim();
    if !starts_with(line, "needs input:") {
        return None;
    }
    let asked = line["needs input:".len()..].trim();
    let bare = asked
        .trim_end_matches(['.', '!', '。', '！'])
        .to_lowercase();
    if NOTHING.contains(&&*bare) {
        return None;
    }
    let after = &lines[at + 1..];
    let question = [&[asked], after].concat().join("\n").trim().to_owned();
    let told = [&lines[..at], &[asked], after].concat().join("\n");
    (!question.is_empty()).then(|| (question, told.trim().to_owned()))
}

pub fn quiet(said: &str) -> bool {
    static QUIET: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
            r#"^[\s*_`"'.!-]*nothing new[\s*_`"'.!-]*$"#,
            r#"^[\s`]*\{\s*"quiet"\s*:\s*true\s*\}[\s`]*$"#,
        ]
        .map(|pattern| Regex::with_flags(pattern, "i").expect("the pattern is fixed"))
    });
    let last = said.trim().lines().last().unwrap_or_default();
    last.is_empty() || QUIET.iter().any(|quiet| quiet.find(last).is_some())
}

/// What the owner may set of an automation, cleaned (`sanitizeInput` in server/routine-input.ts), and when it runs.
pub fn clean(
    asked: &Value,
    now: i64,
    creating: bool,
) -> Result<(Map<String, Value>, Schedule), String> {
    let no = |why: &str| Err(why.to_owned());
    let words = |name: &str, max| {
        let words = match &asked[name] {
            Value::String(said) => said.trim_matches(is_js_space).to_owned(),
            _ => String::new(),
        };
        cut_at(&words, max).to_owned()
    };
    let (name, prompt, bot) = (
        words("name", 80),
        words("prompt", 20_000),
        words("botId", 200),
    );
    if name.is_empty() {
        return no("Give the routine a name");
    }
    if prompt.is_empty() {
        return no("Tell the bot what to do");
    }
    if bot.is_empty() {
        return no("Choose a bot");
    }
    if !["bot", "room-goal"].contains(&asked["target"].as_str().unwrap_or("bot")) {
        return no("Choose a valid routine target");
    }
    if !["maus", "cloud"].contains(&asked["runOn"].as_str().unwrap_or("maus")) {
        return no("Choose where this routine runs");
    }
    let attachments = match &asked["attachments"] {
        Value::Null => json!([]),
        Value::Array(files) if files.len() > 50 => return no("Add no more than 50 attachments"),
        Value::Array(files) => {
            let mut kept: Vec<Value> = Vec::new();
            for file in files {
                let part = |name: &str, max| {
                    let part = file[name].as_str().map(str::trim)?;
                    let fits = !part.is_empty() && part.len() <= max && !part.contains('\0');
                    fits.then(|| part.to_owned())
                };
                let kind = file["kind"]
                    .as_str()
                    .filter(|kind| ["file", "image"].contains(kind));
                let size = file["size"].as_f64().filter(|size| *size >= 0.0);
                let (Some(id), Some(kind), Some(name), Some(path), Some(_)) = (
                    part("id", 200),
                    kind,
                    part("name", 255),
                    part("path", 4_096),
                    size,
                ) else {
                    return no("Choose a valid attachment");
                };
                if kept.iter().any(|known| known["id"] == *id) {
                    return no("Each attachment must be unique");
                }
                let kind = kind.to_owned();
                kept.push(json!({ "id": id, "kind": kind, "name": name, "path": path, "size": file["size"] }));
            }
            kept.into()
        }
        _ => return no("Add no more than 50 attachments"),
    };
    let timeout = match &asked["timeoutMinutes"] {
        Value::Null => None,
        minutes => match minutes
            .as_i64()
            .filter(|minutes| (5..=1_440).contains(minutes))
        {
            Some(minutes) => Some(minutes),
            None => return no("Run limit must be a whole number from 5 to 1440 minutes"),
        },
    };
    if ![Value::Null, "skip".into(), "queue".into()].contains(&asked["overlap"]) {
        return no("Choose skip or queue for overlapping runs");
    }
    let (kept, schedule) = Schedule::read(&asked["schedule"], now)?;
    let same = match &asked["sameConversation"] {
        Value::Null => creating && !schedule.is_once(),
        same => *same == true,
    };
    let minutes = asked["durationMinutes"]
        .as_f64()
        .filter(|minutes| *minutes != 0.0);
    let minutes = minutes.unwrap_or(30.0).round().clamp(5.0, 240.0) as i64;
    let mut cleaned = json!({
        "name": name,
        "prompt": prompt,
        "target": "bot",
        "botId": bot,
        "runOn": "maus",
        "enabled": asked["enabled"] != false,
        "schedule": kept,
        "durationMinutes": minutes,
        "attachments": attachments,
    });
    if let Some(timeout) = timeout {
        cleaned["timeoutMinutes"] = timeout.into();
    }
    let on = |name: &str| asked[name] == true;
    for (name, on) in [
        ("continuity", on("continuity")),
        ("sameConversation", same),
        ("runOnStartup", on("runOnStartup") && !schedule.is_once()),
    ] {
        if on {
            cleaned[name] = true.into();
        }
    }
    if asked["overlap"] == "queue" {
        cleaned["overlap"] = "queue".into();
    }
    if !asked["modelSelection"].is_null() {
        cleaned["modelSelection"] = asked["modelSelection"].clone();
    }
    if let Some(line) = asked["pushLine"].as_str() {
        let line: String = line
            .replace(char::is_control, " ")
            .trim()
            .chars()
            .take(100)
            .collect();
        if line.chars().any(|c| !c.is_whitespace()) {
            cleaned["pushLine"] = line.trim_end().into();
        }
    }
    let Value::Object(cleaned) = cleaned else {
        unreachable!("it was made as one")
    };
    Ok((cleaned, schedule))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_981_000_000;

    fn view() -> View {
        let bot = BotView {
            runs_here: true,
            main: Some("main".into()),
            threads: [("main".to_owned(), true), ("own".to_owned(), false)].into(),
            ..BotView::default()
        };
        [("b".to_owned(), bot)].into()
    }

    fn book(routine: Value, runs: Vec<Value>) -> Book {
        let mut whole = json!({
            "id": "r", "name": "n", "prompt": "p", "target": "bot", "botId": "b", "runOn": "maus",
            "enabled": true, "updatedAt": 1, "nextRunAt": NOW,
            "schedule": { "type": "interval", "everyMinutes": 30, "anchorAt": NOW - 30 * MINUTE },
        });
        for (name, value) in routine.as_object().unwrap() {
            whole[name] = value.clone();
        }
        Book {
            file: Map::new(),
            routines: vec![whole],
            runs,
            now: NOW,
            touched: Vec::new(),
        }
    }

    fn run(id: &str, status: &str, more: Value) -> Value {
        let mut run = json!({ "id": id, "routineId": "r", "botId": "b", "status": status, "createdAt": NOW - HOUR, "scheduledFor": NOW - HOUR });
        for (name, value) in more.as_object().unwrap() {
            run[name] = value.clone();
        }
        run
    }

    #[test]
    fn an_occurrence_behind_a_run_that_goes_on_is_counted_once_per_cause() {
        let mut book = book(json!({}), vec![run("a", "running", json!({}))]);
        book.due(&view());
        assert_eq!(book.runs[1]["status"], "missed");
        assert_eq!(book.runs[1]["skipped"]["behind"], "a");
        assert_eq!(book.routines[0]["nextRunAt"], NOW + 30 * MINUTE);
        book.now += 30 * MINUTE;
        book.due(&view());
        assert_eq!(book.runs.len(), 2);
        assert_eq!(book.runs[1]["skipped"]["count"], 2);
        assert_eq!(
            book.runs[1]["error"],
            "Skipped 2 scheduled runs because the previous run of this routine is still running"
        );
    }

    #[test]
    fn an_automation_that_keeps_failing_is_slowed_down_until_it_changes() {
        let failed = |id| {
            run(
                id,
                "failed",
                json!({ "startedAt": NOW - HOUR, "finishedAt": NOW - 10 * MINUTE }),
            )
        };
        let runs = vec![failed("1"), failed("2"), failed("3")];
        let mut slowed = book(json!({}), runs.clone());
        slowed.due(&view());
        assert_eq!(slowed.runs[3]["skipped"]["behind"], "failed:3");
        let mut changed = book(json!({ "updatedAt": NOW - 1 }), runs);
        changed.due(&view());
        assert_eq!(changed.runs[3]["status"], "queued");
    }

    #[test]
    fn what_this_app_does_not_run_stays_as_it_is_for_the_one_that_does() {
        for kept in [
            json!({ "script": { "code": "" } }),
            json!({ "target": "room-goal" }),
            json!({ "schedule": { "type": "limit_reset" } }),
        ] {
            let mut book = book(kept, vec![]);
            let before = book.routines.clone();
            book.due(&view());
            assert_eq!(book.routines, before);
            assert!(book.runs.is_empty() && !book.changed());
        }
    }

    #[test]
    fn a_run_goes_on_where_its_automation_worked_before() {
        let before = run("a", "completed", json!({ "threadId": "own" }));
        let next = run(
            "b",
            "queued",
            json!({ "sameConversation": true, "manual": true }),
        );
        let mut book = book(json!({ "sameConversation": true }), vec![before, next]);
        let (ready, _) = book.ready(&view(), |_| false);
        assert_eq!(ready[0]["threadId"], "own");
        assert!(book.ready(&view(), |thread| thread == "own").0.is_empty());
    }

    #[test]
    fn a_reply_is_quiet_or_ends_on_a_question() {
        assert!(
            quiet("Checked.\n\n**Nothing new.**") && quiet("x\n`{\"quiet\": true}`") && quiet(" ")
        );
        assert!(!quiet("Nothing new in A, but B failed"));
        let asked = question("Looked.\nNEEDS INPUT: which day?\nDefault: Monday\n");
        let (asked, told) = asked.unwrap();
        assert_eq!(asked, "which day?\nDefault: Monday");
        assert_eq!(told, "Looked.\nwhich day?\nDefault: Monday");
        assert!(question("NEEDS INPUT: none.").is_none() && question("done").is_none());
    }

    #[test]
    fn the_same_failure_is_told_once() {
        assert_eq!(
            shape("exit 1 at /tmp/a/b pid 12345"),
            shape("exit 1 at /tmp/c/d pid 99999")
        );
        assert_ne!(shape("HTTP 401"), shape("HTTP 500"));
    }
}
