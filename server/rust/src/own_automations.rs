//! Automations and later looks a bot sets up itself: the tools `trigger`, `trigger_info`, `delete_trigger` and
//! `check_back` (server/trigger-tools.ts, server/host/check-backs.ts and server/host/check-back-time.ts). Security: a
//! turn an outside event started, or that a teammate handed on, sets up nothing, so no message from elsewhere can make
//! a bot act again later.

use std::sync::Arc;

use jiff::civil::{Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, Zoned};
use omb_gate::json::cut_at;
use serde_json::{Map, Value, json};

use crate::engine::uuid;
use crate::lines;
use crate::messages::Error;
use crate::routes::{Refused, Server};
use crate::routines::text;
use crate::runner::Automation;
use crate::sessions::now;
use crate::stored;
use crate::teammates::Asker;
use crate::turns::{Line, iso, row};
use crate::webhooks::Webhook;

const FILE: &str = "check-backs.json";
const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
const LATE: i64 = 2 * MINUTE;
const PER_CHAT: usize = 10;
const PER_BOT: usize = 50;
const TRIES: u64 = 60;
const DAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];
const WHEN: &str = "when: \"in 2 hours\", \"tomorrow 9am\", \"Friday 16:00\", or an exact time such as 2026-11-21T09:00:00+01:00.";
const SCHEDULES: &str = "Supported schedules: {\"type\":\"once\",\"at\":\"2026-09-01T09:00:00+05:30\"}, {\"type\":\"weekly\",\"time\":\"09:00\",\"weekdays\":[\"monday\",\"friday\"]}, {\"type\":\"daily\",\"time\":\"09:00\"}, {\"type\":\"interval\",\"every_minutes\":15,\"weekdays\":[\"monday\"],\"window_start\":\"09:00\",\"window_end\":\"17:00\"}, or {\"type\":\"cron\",\"expression\":\"0 9 1 * *\",\"timeZone\":\"Asia/Kolkata\"}.";
const THEIRS: &str = "Only the person's own request in this chat can set this up; work handed on by a bot, an automation or an outside event can't. Say in your reply what should be set up.";

fn weekday(said: &str) -> Option<i64> {
    let said = said.trim().to_lowercase();
    let long = said.len() >= 3;
    let at = DAYS
        .iter()
        .position(|day| *day == said || (long && said.len() <= 5 && day.starts_with(&*said)));
    at.map(|at| at as i64)
}

fn instant(said: &Value, name: &str) -> Result<Option<i64>, String> {
    match said {
        Value::Null => Ok(None),
        Value::Number(at) => Ok(at.as_i64()),
        said => {
            let at = said
                .as_str()
                .and_then(|said| said.trim().parse::<Timestamp>().ok());
            at.map(|at| Some(at.as_millisecond())).ok_or(format!("\"{name}\" must be an RFC3339 date-time with an explicit timezone offset. {SCHEDULES}"))
        }
    }
}

/// The schedule as a model says it, as an automation keeps it (`normalizeScheduleInput`).
fn schedule(asked: &Value) -> Result<Value, String> {
    let parsed: Value;
    let asked = match asked {
        Value::String(said) => {
            parsed = serde_json::from_str(said).map_err(|_| {
                format!("The schedule must be a JSON object, not text. {SCHEDULES}")
            })?;
            &parsed
        }
        other => other,
    };
    if !asked.is_object() {
        return Err(format!("The schedule must be a JSON object. {SCHEDULES}"));
    }
    let days = |all: bool| -> Result<Value, String> {
        match &asked["weekdays"] {
            Value::Array(days) if !days.is_empty() => {
                let days = days.iter().map(|day| {
                    weekday(day.as_str().unwrap_or_default()).ok_or(format!(
                        "Unsupported weekday {day}. Use full names: monday to sunday."
                    ))
                });
                Ok(json!(days.collect::<Result<Vec<i64>, _>>()?))
            }
            _ if all => Ok(json!([0, 1, 2, 3, 4, 5, 6])),
            _ => Ok(Value::Null),
        }
    };
    match text(asked, "type").trim().to_lowercase().as_str() {
        "once" => {
            let at = instant(&asked["at"], "at")?
                .ok_or(format!("A once schedule needs \"at\". {SCHEDULES}"))?;
            Ok(json!({ "type": "once", "at": at }))
        }
        kind @ ("daily" | "weekly") => {
            if kind == "weekly" && asked["weekdays"].as_array().is_none_or(Vec::is_empty) {
                return Err("A weekly schedule needs \"weekdays\", for example [\"monday\",\"friday\"], or use {\"type\":\"daily\"} to run every day.".into());
            }
            Ok(
                json!({ "type": "daily", "time": text(asked, "time").trim(), "weekdays": days(true)? }),
            )
        }
        "cron" => Ok(
            json!({ "type": "cron", "expression": asked["expression"], "timeZone": asked["timeZone"] }),
        ),
        "interval" => {
            let either = |a: &str, b: &str| {
                if asked[a].is_null() {
                    asked[b].clone()
                } else {
                    asked[a].clone()
                }
            };
            let mut kept = json!({ "type": "interval", "everyMinutes": either("every_minutes", "everyMinutes") });
            kept["anchorAt"] = instant(&either("starts_at", "anchorAt"), "starts_at")?
                .unwrap_or(now() as i64)
                .into();
            let days = days(false)?;
            if asked["every_day"] == true || !days.is_null() {
                kept["weekdays"] = days;
            }
            let (start, end) = (&asked["window_start"], &asked["window_end"]);
            if asked["all_day"] == true {
                kept["window"] = Value::Null;
            } else if !start.is_null() || !end.is_null() {
                kept["window"] = json!({ "start": start, "end": end });
            }
            if asked["never_ends"] == true {
                kept["endsAt"] = Value::Null;
            } else if let Some(ends) = instant(&either("ends_at", "endsAt"), "ends_at")? {
                kept["endsAt"] = ends.into();
            }
            Ok(kept)
        }
        other => Err(format!("Unknown schedule type \"{other}\". {SCHEDULES}")),
    }
}

pub(crate) fn said_by(refused: Refused) -> String {
    match refused {
        Refused::Asked(_, why) => why,
        Refused::Told(_, body) => text(&body, "error").to_owned(),
        Refused::Failed(error) => {
            eprintln!("omb-server: a bot's automation was not kept: {error}");
            "the automation could not be kept".into()
        }
    }
}

fn span(said: &str) -> Option<i64> {
    let said = said
        .replace("from now", " ")
        .replace(" and ", " ")
        .replace(',', " ");
    let mut words = said.split_whitespace().peekable();
    let mut total = 0.0;
    while let Some(word) = words.next() {
        let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let count = match word {
            "a" | "an" => 1.0,
            "half" => {
                words.next_if(|word| ["a", "an"].contains(word));
                0.5
            }
            _ => digits.parse::<f64>().ok()?,
        };
        let glued = if ["a", "an", "half"].contains(&word) {
            ""
        } else {
            &word[digits.len()..]
        };
        let unit = if glued.is_empty() {
            words.next()?
        } else {
            glued
        };
        let long = match unit.trim_end_matches('s') {
            "m" | "min" | "minute" => MINUTE,
            "h" | "hr" | "hour" => 60 * MINUTE,
            "d" | "day" => DAY,
            "w" | "wk" | "week" => 7 * DAY,
            "" | "sec" | "second" => 1_000,
            _ => return None,
        };
        total += count * long as f64;
    }
    (total > 0.0).then_some(total as i64)
}

fn clock(said: &str) -> Option<Time> {
    let named = [
        ("noon", 12),
        ("midday", 12),
        ("midnight", 0),
        ("morning", 9),
        ("afternoon", 14),
        ("evening", 18),
        ("tonight", 20),
    ];
    if let Some((_, hour)) = named.iter().find(|(name, _)| *name == said) {
        return Time::new(*hour, 0, 0, 0).ok();
    }
    let (digits, half) = match said.strip_suffix("am").or(said.strip_suffix("a.m.")) {
        Some(digits) => (digits, Some(0)),
        None => match said.strip_suffix("pm").or(said.strip_suffix("p.m.")) {
            Some(digits) => (digits, Some(12)),
            None => (said, None),
        },
    };
    let (hour, minute) = digits
        .trim()
        .split_once(':')
        .unwrap_or((digits.trim(), "0"));
    let (hour, minute): (i8, i8) = (hour.parse().ok()?, minute.parse().ok()?);
    let hour = match half {
        Some(half) if (1..=12).contains(&hour) => hour % 12 + half,
        Some(_) => return None,
        None => hour,
    };
    Time::new(hour, minute, 0, 0).ok()
}

/// A span from now, a day and a time here, or an exact time (`parseWhen`).
fn moment(said: &str, now: &Zoned) -> Option<i64> {
    let said = said.trim().to_lowercase();
    let said = said.trim_end_matches(['.', '!']);
    if let Ok(at) = said.to_uppercase().parse::<Timestamp>() {
        return Some(at.as_millisecond());
    }
    if let Some(ahead) = said
        .strip_prefix("in ")
        .or(said.strip_prefix("after "))
        .or(said.ends_with("from now").then_some(said))
    {
        return Some(now.timestamp().as_millisecond() + span(ahead)?);
    }
    let exact = said.replacen(
        't',
        " ",
        usize::from(said.as_bytes().get(10) == Some(&b't')),
    );
    let words: Vec<&str> = exact
        .split_whitespace()
        .filter(|word| !["at", "on", "this"].contains(word))
        .collect();
    let next = words.first() == Some(&"next");
    let words = if next { &words[1..] } else { &words[..] };
    let day = |word: &str| -> Option<Date> {
        let today = now.date();
        match word {
            "today" | "tonight" | "morning" | "afternoon" | "evening" => Some(today),
            "tomorrow" => today.tomorrow().ok(),
            _ => {
                if let Ok(date) = word.parse::<Date>() {
                    return Some(date);
                }
                let wanted = Weekday::from_sunday_zero_offset(weekday(word)? as i8).ok()?;
                let ahead = (0..7).find(|ahead| {
                    today
                        .checked_add(ahead.days())
                        .is_ok_and(|date| date.weekday() == wanted)
                })?;
                today
                    .checked_add((if next && ahead == 0 { 7 } else { ahead }).days())
                    .ok()
            }
        }
    };
    let at = |date: Date, time: Time| {
        let zone = TimeZone::system();
        Some(
            date.to_datetime(time)
                .to_zoned(zone)
                .ok()?
                .timestamp()
                .as_millisecond(),
        )
    };
    let here = now.timestamp().as_millisecond();
    let nine = Time::new(9, 0, 0, 0).ok()?;
    match words {
        [one] => {
            if let Some(time) = clock(one) {
                let first = at(now.date(), time)?;
                return Some(if first > here {
                    first
                } else {
                    at(now.date().tomorrow().ok()?, time)?
                });
            }
            let first = at(day(one)?, nine)?;
            let again = weekday(one).is_some() && first <= here;
            Some(if again {
                at(day(one)?.checked_add(7.days()).ok()?, nine)?
            } else {
                first
            })
        }
        [a, rest @ ..] => {
            let glued = rest.concat();
            let (date, time, word) = match (day(a), clock(&glued)) {
                (Some(date), Some(time)) => (date, time, *a),
                _ => {
                    let (last, first) = words.split_last()?;
                    (day(last)?, clock(&first.concat())?, *last)
                }
            };
            let first = at(date, time)?;
            let again = weekday(word).is_some() && first <= here;
            Some(if again {
                at(date.checked_add(7.days()).ok()?, time)?
            } else {
                first
            })
        }
        [] => None,
    }
}

fn label(at: i64) -> String {
    let at = Timestamp::from_millisecond(at)
        .unwrap_or_default()
        .to_zoned(TimeZone::system());
    at.strftime("%a %-d %b %H:%M").to_string()
}

impl Server {
    pub(crate) fn persons_own(&self, asker: &Asker) -> Result<(), String> {
        match asker.run.is_some()
            || asker.work.as_ref().is_some_and(|work| {
                self.board
                    .get(work)
                    .is_ok_and(|node| node.is_some_and(|node| !node["parentId"].is_null()))
            }) {
            true => Err(THEIRS.into()),
            false => Ok(()),
        }
    }

    /// The bot's own automation the call names.
    fn own_trigger(&self, asker: &Asker, id: &str) -> Result<(Value, bool), String> {
        let view = self.view_of(&self.roster());
        let routine = self.book(&view, |book| {
            let routine = book.routine(id).cloned()?;
            book.with_health(&routine, &view).ok()
        });
        let routine = routine.map_err(|error| said_by(Refused::Failed(error)))?;
        if let Some(routine) = routine.filter(|routine| routine["botId"] == *asker.bot) {
            return Ok((routine, false));
        }
        let webhook = self
            .webhook_of(id)
            .map_err(|error| said_by(Refused::Failed(error)))?;
        let webhook = webhook.filter(|webhook| webhook["botId"] == *asker.bot);
        webhook.map(|webhook| (webhook, true)).ok_or(format!(
            "No automation of yours has the id {id}: take one from trigger_info action=list."
        ))
    }

    fn told_trigger(kept: &Value, webhook: bool, whole: bool) -> Value {
        let at = |name: &str| kept[name].as_f64().map(iso);
        let mut told = json!({
            "trigger_id": kept["id"],
            "name": kept["name"],
            "when": if webhook { "webhook" } else { "schedule" },
            "enabled": kept["enabled"],
        });
        if webhook {
            told["lastReceivedAt"] = json!(at("lastReceivedAt"));
            told["deliveries"] = kept["deliveryCount"].clone();
        } else {
            told["schedule"] = kept["schedule"].clone();
            told["nextRunAt"] = json!(at("nextRunAt"));
            for name in ["warning", "failureStreak", "weekRuns"] {
                if !kept[name].is_null() {
                    told[name] = kept[name].clone();
                }
            }
        }
        if whole {
            told["instructions"] = kept["prompt"].clone();
        }
        told
    }

    pub(crate) fn trigger_info(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        match text(asked, "action") {
            "events" => return Ok("This app connects no other apps, so no app_event automation can be set up here. A schedule or a webhook works.".into()),
            "script" => return Ok("This app runs no scripts for automations. Give the instructions to the bot instead, and have it reply NOTHING NEW when there is nothing to say.".into()),
            _ => {}
        }
        if !matches!(&asked["for_bot_id"], Value::Null) && asked["for_bot_id"] != *asker.bot {
            return Err("In this app a bot sees and changes only its own automations.".into());
        }
        let failed = |error: Error| said_by(Refused::Failed(error));
        let zone = crate::sessions::time_zone().unwrap_or_else(|| "UTC".into());
        let here = json!({ "currentTime": iso(now()), "localTime": Zoned::now().strftime("%A %Y-%m-%d %H:%M").to_string(), "timeZone": zone });
        let id = text(asked, "trigger_id").trim();
        if !id.is_empty() {
            let (kept, webhook) = self.own_trigger(asker, id)?;
            let mut told = Self::told_trigger(&kept, webhook, true);
            let view = self.view_of(&self.roster());
            let runs = self.book(&view, |book| {
                let own = book.runs.iter().rev().filter(|run| run["routineId"] == *id);
                own.take(10).map(|run| json!({ "status": run["status"], "at": run["createdAt"].as_f64().map(iso), "error": run["error"], "output": run["output"].as_str().map(|said| cut_at(said, 300)) })).collect::<Vec<_>>()
            });
            told["lastRuns"] = json!(runs.map_err(failed)?);
            if webhook && asked["include_address"] == true {
                self.persons_own(asker)?;
                told["address"] = self.address_of(id).map_err(failed)?.unwrap_or("This address was made before addresses were kept: the person can replace it on the automation's card.".into());
            }
            return Ok(json!({ "trigger": told, "clock": here }).to_string());
        }
        let view = self.view_of(&self.roster());
        let mut own = self
            .book(&view, |book| {
                let own = book
                    .routines
                    .iter()
                    .filter(|routine| routine["botId"] == *asker.bot);
                own.filter_map(|routine| book.with_health(routine, &view).ok())
                    .map(|routine| Self::told_trigger(&routine, false, false))
                    .collect::<Vec<_>>()
            })
            .map_err(failed)?;
        let webhooks = self.webhooks_of(&asker.bot).map_err(failed)?;
        own.extend(
            webhooks
                .iter()
                .map(|webhook| Self::told_trigger(webhook, true, false)),
        );
        Ok(json!({ "triggers": own, "clock": here }).to_string())
    }

    pub(crate) fn trigger(
        self: &Arc<Self>,
        asker: &Asker,
        asked: &Value,
    ) -> Result<String, String> {
        self.persons_own(asker)?;
        if !asked["for_bot_id"].is_null() && asked["for_bot_id"] != *asker.bot {
            return Err("In this app a bot sets up only its own automations: hand this to that bot with coordinate_bots, or tell the person to ask it.".into());
        }
        let action = text(asked, "action");
        let id = text(asked, "trigger_id").trim().to_owned();
        for (name, why) in [
            ("script", "scripts"),
            ("event", "events of connected apps"),
            ("app", "events of connected apps"),
        ] {
            if !asked[name].is_null() {
                return Err(format!(
                    "This app runs no {why} for automations. {SCHEDULES}"
                ));
            }
        }
        if asked["run_on"] == "box" {
            return Err("This app starts no cloud computer: leave run_on out.".into());
        }
        let mut body = Map::new();
        for (from, to) in [
            ("name", "name"),
            ("instructions", "prompt"),
            ("timeout_minutes", "timeoutMinutes"),
            ("same_conversation", "sameConversation"),
            ("continuity", "continuity"),
            ("overlap", "overlap"),
            ("run_on_startup", "runOnStartup"),
            ("webhook_event_types", "eventTypes"),
            ("webhook_payload_filter", "payloadFilter"),
        ] {
            if !asked[from].is_null() {
                body.insert(to.into(), asked[from].clone());
            }
        }
        if asked["clear_timeout"] == true {
            body.insert("timeoutMinutes".into(), Value::Null);
        }
        let done = |what: &str, kept: &Value, webhook: bool| json!({ "outcome": what, "trigger": Self::told_trigger(kept, webhook, false), "clock": { "localTime": Zoned::now().strftime("%A %Y-%m-%d %H:%M").to_string(), "timeZone": crate::sessions::time_zone() } });
        if action == "create" {
            body.insert("botId".into(), asker.bot.as_str().into());
            if body.get("name").is_none_or(Value::is_null) {
                let first = text(asked, "instructions")
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or_default();
                body.insert("name".into(), cut_at(first, 60).into());
            }
            return match text(asked, "when") {
                "webhook" => {
                    let id = self.new_webhook(&Value::Object(body)).map_err(said_by)?;
                    let (kept, _) = self.own_trigger(asker, &id)?;
                    let mut told = done("created", &kept, true);
                    let address = self
                        .address_of(&id)
                        .map_err(|error| said_by(Refused::Failed(error)))?;
                    told["address"] = json!(address);
                    told["note"] = "Paste the address into the setup of the app that sends to this automation, and nowhere else: never repeat it in chat, notes or messages to other bots. It is on this computer, so only apps running on it can reach it.".into();
                    Ok(told.to_string())
                }
                "" | "schedule" => {
                    body.insert("schedule".into(), schedule(&asked["schedule"])?);
                    let view = self.view_of(&self.roster());
                    let mut routine = self
                        .cleaned(&view, &Value::Object(body), None)
                        .map_err(said_by)?;
                    routine["sourceThreadId"] = asker.thread.as_str().into();
                    let kept = self.book(&view, |book| {
                        book.add_routine(routine.clone());
                        book.with_health(&routine, &view)
                    });
                    let kept = kept
                        .and_then(|kept| kept)
                        .map_err(|error| said_by(Refused::Failed(error)))?;
                    self.runner.look();
                    Ok(done("created", &kept, false).to_string())
                }
                other => Err(format!(
                    "This app cannot start an automation on {other}. Use when=schedule or when=webhook. {SCHEDULES}"
                )),
            };
        }
        let (before, webhook) = self.own_trigger(asker, &id)?;
        match action {
            "pause" => drop(body.insert("enabled".into(), false.into())),
            "resume" => drop(body.insert("enabled".into(), true.into())),
            "update" => {
                if !asked["schedule"].is_null() {
                    let mut said = schedule(&asked["schedule"])?;
                    // An interval that names no start keeps the one it had.
                    let kept = &before["schedule"];
                    if said["type"] == "interval"
                        && kept["type"] == "interval"
                        && asked["schedule"]["starts_at"].is_null()
                    {
                        said["anchorAt"] = kept["anchorAt"].clone();
                    }
                    body.insert("schedule".into(), said);
                }
                if body.is_empty() {
                    return Err(
                        "Say what to change: name, instructions, schedule or one of the options."
                            .into(),
                    );
                }
            }
            "run_now" => {}
            _ => return Err("action is create, update, pause, resume or run_now".into()),
        }
        let body = Value::Object(body);
        let changed = match (action, webhook) {
            ("run_now", false) => {
                let view = self.view_of(&self.roster());
                self.change_automation(&view, &Automation::RunNow(id.clone()), &body)
                    .map(drop)
            }
            ("run_now", true) => {
                let test =
                    json!({ "event": "openmaus.test", "message": "A test the person asked for" });
                self.change_webhook(&Webhook::Test(id.clone()), &test)
                    .map(drop)
            }
            (_, false) => {
                let view = self.view_of(&self.roster());
                self.change_automation(&view, &Automation::Edit(id.clone()), &body)
                    .map(drop)
            }
            (_, true) => self
                .change_webhook(&Webhook::Edit(id.clone()), &body)
                .map(drop),
        };
        changed.map_err(said_by)?;
        let (kept, _) = self.own_trigger(asker, &id)?;
        let what = match action {
            "run_now" => "started: its result is reported like any run's",
            "pause" => "paused",
            "resume" => "resumed",
            _ => "updated",
        };
        Ok(done(what, &kept, webhook).to_string())
    }

    pub(crate) fn delete_trigger(
        self: &Arc<Self>,
        asker: &Asker,
        asked: &Value,
    ) -> Result<String, String> {
        self.persons_own(asker)?;
        let id = text(asked, "trigger_id").trim().to_owned();
        let (kept, webhook) = self.own_trigger(asker, &id)?;
        let nothing = json!({});
        let gone = match webhook {
            true => self.change_webhook(&Webhook::Delete(id), &nothing),
            false => {
                let view = self.view_of(&self.roster());
                self.change_automation(&view, &Automation::Delete(id), &nothing)
            }
        };
        gone.map_err(said_by)?;
        Ok(format!(
            "Deleted the automation \"{}\".",
            text(&kept, "name")
        ))
    }

    pub(crate) fn check_backs(&self) -> Result<Vec<Value>, Error> {
        let kept = stored::read(&self.data, FILE)?;
        let kept: Value = kept.map_or(Ok(Value::Null), |kept| stored::lossy(&kept))?;
        Ok(kept["checkBacks"].as_array().cloned().unwrap_or_default())
    }

    pub(crate) fn keep_check_backs(&self, kept: &[Value]) -> Result<(), Error> {
        let kept = json!({ "version": 1, "checkBacks": kept });
        stored::write(&self.data, FILE, &serde_json::to_string_pretty(&kept)?)
    }

    /// The quiet line in the conversation that says how the later look stands.
    pub(crate) fn show_check_back(
        &self,
        record: &Value,
        status: &str,
        more: &[(&str, Value)],
    ) -> Result<Option<String>, Error> {
        let key = match status {
            "pending" => "server.checkBack.pending",
            "started" => "server.checkBack.started",
            "failed" => "server.checkBack.failed",
            _ => "server.checkBack.cancelled",
        };
        let when = label(record["dueAt"].as_i64().unwrap_or(0));
        let name = lines::line(&lines::language(&self.data), key, &[("when", &when)]);
        let tool = json!({ "name": name, "ok": status != "failed" });
        let mut line = json!({ "id": record["id"], "dueAt": record["dueAt"], "status": status, "note": record["note"] });
        if !record["limit"].is_null() {
            line["limit"] = true.into();
        }
        for (name, value) in more {
            line[*name] = value.clone();
        }
        let thread = text(record, "threadId");
        if let Some(shown) = record["lineMessageId"].as_str() {
            if self.messages.message(thread, shown)?.is_some() {
                self.mark(thread, shown, &[("tool", tool), ("checkBack", line)])?;
            }
            return Ok(None);
        }
        let mut message = row("bot", "activity", None);
        message.insert("tool".into(), tool);
        message.insert("checkBack".into(), line);
        let id = message["id"].as_str().map(str::to_owned);
        self.tell_line(thread, message, None)?;
        Ok(id)
    }

    pub(crate) fn check_back(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let failed = |error: Error| said_by(Refused::Failed(error));
        let _alone = self.runner.later();
        let mut kept = self.check_backs().map_err(failed)?;
        let here =
            |record: &Value| record["threadId"] == *asker.thread && record["startingAt"].is_null();
        let listed = |kept: &[Value]| {
            let lines = kept.iter().filter(|record| here(record)).map(|record| {
                format!(
                    "- {} · {} · {}",
                    text(record, "id"),
                    label(record["dueAt"].as_i64().unwrap_or(0)),
                    text(record, "note")
                )
            });
            match lines.collect::<Vec<_>>() {
                lines if lines.is_empty() => {
                    "No check-backs are waiting in this conversation.".to_owned()
                }
                lines => format!(
                    "Check-backs waiting in this conversation:\n{}",
                    lines.join("\n")
                ),
            }
        };
        let given = |name: &str, max| {
            cut_at(
                &text(asked, name)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                max,
            )
            .to_owned()
        };
        let (when, note, cancel) = (
            given("when", 200),
            given("note", 1_000),
            given("cancel", 200),
        );
        if when.is_empty() && note.is_empty() && cancel.is_empty() {
            return Ok(listed(&kept));
        }
        self.persons_own(asker)?;
        if !cancel.is_empty() {
            let (gone, left): (Vec<Value>, Vec<Value>) = kept
                .into_iter()
                .partition(|record| here(record) && (cancel == "all" || record["id"] == *cancel));
            if gone.is_empty() {
                return Err(format!("No check-back here has that id. {}", listed(&left)));
            }
            self.keep_check_backs(&left).map_err(failed)?;
            for record in &gone {
                self.show_check_back(record, "cancelled", &[])
                    .map_err(failed)?;
            }
            return Ok(format!(
                "Cancelled {}. {}",
                if gone.len() == 1 {
                    "it".into()
                } else {
                    format!("{} check-backs", gone.len())
                },
                listed(&left)
            ));
        }
        if when.is_empty() || note.is_empty() {
            return Err(format!("check_back needs both when and note. {WHEN}"));
        }
        let due = moment(&when, &Zoned::now()).ok_or(WHEN)?;
        let at = now() as i64;
        if due - at < MINUTE - 1_000 {
            return Err("That is less than a minute away: do it now in this turn instead.".into());
        }
        if due - at > 90 * DAY {
            return Err("That is more than 90 days away. Pick a time within 90 days, or make a routine with trigger.".into());
        }
        if kept.iter().filter(|record| here(record)).count() >= PER_CHAT
            || kept
                .iter()
                .filter(|record| record["botId"] == *asker.bot)
                .count()
                >= PER_BOT
        {
            return Err(format!(
                "This conversation may have {PER_CHAT} check-backs waiting, and you {PER_BOT} in all. Cancel one first."
            ));
        }
        let zone = crate::sessions::time_zone().unwrap_or_else(|| "UTC".into());
        let mut record = json!({
            "id": uuid(),
            "botId": asker.bot,
            "threadId": asker.thread,
            "note": note,
            "dueAt": due,
            "createdAt": at,
            "zone": zone,
            "origin": { "kind": "user", "request": cut_at(&asker.asked, 400) },
        });
        let condition = given("if", 500);
        if !condition.is_empty() {
            record["condition"] = condition.into();
        }
        if let Some(line) = self
            .show_check_back(&record, "pending", &[])
            .map_err(failed)?
        {
            record["lineMessageId"] = line.into();
        }
        let id = text(&record, "id").to_owned();
        kept.push(record);
        self.keep_check_backs(&kept).map_err(failed)?;
        self.runner.look();
        Ok(format!(
            "You will be woken here at {} ({zone}; {}), check-back id {id}. A quiet line in this chat shows it, with Cancel. Tell the person in one short sentence and end your turn; do not wait or poll.",
            label(due),
            iso(due as f64)
        ))
    }

    /// The owner presses Cancel on the line.
    pub(crate) fn cancel_check_back(&self, id: &str) -> Result<bool, Error> {
        let _alone = self.runner.later();
        let kept = self.check_backs()?;
        let (gone, left): (Vec<Value>, Vec<Value>) = kept
            .into_iter()
            .partition(|record| record["id"] == *id && record["startingAt"].is_null());
        let Some(record) = gone.first() else {
            return Ok(false);
        };
        self.keep_check_backs(&left)?;
        self.show_check_back(record, "cancelled", &[])?;
        Ok(true)
    }

    /// Starts the later looks whose time has come, each at most once, and returns when the next one is due.
    pub(crate) fn look_back(self: &Arc<Self>) -> Result<i64, Error> {
        let _alone = self.runner.later();
        let at = now() as i64;
        let mut kept = self.check_backs()?;
        let mut next = i64::MAX;
        for id in kept
            .iter()
            .map(|record| text(record, "id").to_owned())
            .collect::<Vec<_>>()
        {
            let place = kept
                .iter()
                .position(|record| record["id"] == *id)
                .expect("each is there once");
            let record = kept[place].clone();
            let (bot, thread) = (
                text(&record, "botId").to_owned(),
                text(&record, "threadId").to_owned(),
            );
            let known = self
                .roster()
                .bot(&bot)
                .is_some_and(|bot| bot.has(&thread).is_some());
            if !known {
                kept.remove(place);
                self.keep_check_backs(&kept)?;
                continue;
            }
            if !record["startingAt"].is_null() {
                // Cut while it was starting: never started again.
                kept.remove(place);
                self.keep_check_backs(&kept)?;
                self.show_check_back(
                    &record,
                    "failed",
                    &[(
                        "why",
                        "The app stopped while it was starting this; it was not started again."
                            .into(),
                    )],
                )?;
                continue;
            }
            let due = record["dueAt"].as_i64().unwrap_or(0);
            if due > at {
                next = next.min(due);
                continue;
            }
            kept[place]["startingAt"] = at.into();
            self.keep_check_backs(&kept)?;
            match self.start_look(&bot, &thread, &record, at) {
                Ok(started) => {
                    kept.remove(place);
                    self.keep_check_backs(&kept)?;
                    match started {
                        true => {
                            self.show_check_back(&record, "started", &[("startedAt", at.into())])?
                        }
                        false => self.show_check_back(&record, "cancelled", &[])?,
                    };
                }
                Err(Refused::Failed(error)) => return Err(error),
                Err(refused) => {
                    let busy = matches!(refused, Refused::Asked(hyper::StatusCode::CONFLICT, _));
                    let why = said_by(refused);
                    let tries = record["tries"].as_u64().unwrap_or(0) + u64::from(!busy);
                    if tries >= TRIES || !busy {
                        kept.remove(place);
                        self.show_check_back(
                            &record,
                            "failed",
                            &[("why", cut_at(&why, 200).into())],
                        )?;
                    } else {
                        kept[place]
                            .as_object_mut()
                            .map(|record| record.shift_remove("startingAt"));
                        next = next.min(at + 15_000);
                    }
                    self.keep_check_backs(&kept)?;
                }
            }
        }
        Ok(next)
    }

    /// False where what it waited for is over.
    fn start_look(
        self: &Arc<Self>,
        bot: &str,
        thread: &str,
        record: &Value,
        at: i64,
    ) -> Result<bool, Refused> {
        let gate = self.turns.gate(thread);
        let _alone = gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut roster = self.held_roster();
        if self.turns.is_running(thread) || self.at_limit(bot)? {
            return Err(Refused::Asked(
                hyper::StatusCode::CONFLICT,
                "its conversation was busy".into(),
            ));
        }
        let again = record["limit"]["again"].as_u64();
        if again.is_some() && !self.still_limited(record)? {
            return Ok(false);
        }
        let due = record["dueAt"].as_i64().unwrap_or(0);
        let late = match at - due > LATE {
            true => format!(
                " It was due at {}; this computer was asleep or OpenMyBot was not running, so it runs now, once, late.",
                iso(due as f64)
            ),
            false => String::new(),
        };
        let condition = match text(record, "condition") {
            "" => String::new(),
            condition => format!(
                " Only if this holds: {condition}. If it does not, end with one short line saying nothing was needed."
            ),
        };
        let words = format!(
            "[Check back: at {} you set this to come back now ({}, {}). What to check: {}{condition}{late} Check it now and carry on the work here; tell the person what you found in a sentence or two.]",
            iso(record["createdAt"].as_f64().unwrap_or(0.0)),
            label(due),
            text(record, "zone"),
            text(record, "note")
        );
        let words = again.map_or(words, |_| Self::limit_words(record));
        let line = Line {
            unseen: true,
            limited: again.unwrap_or(0) as u8,
            ..Line::of(&words)
        };
        let earlier = self.earlier(thread)?;
        self.start(&mut roster, bot, thread, &line, earlier)
            .map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_time_reads_as_a_person_says_it() {
        let zone = TimeZone::system();
        let now = "2026-12-23T08:30"
            .parse::<jiff::civil::DateTime>()
            .unwrap()
            .to_zoned(zone.clone())
            .unwrap();
        let said = |words: &str| {
            let at = moment(words, &now)?;
            let at = Timestamp::from_millisecond(at)
                .unwrap()
                .to_zoned(zone.clone());
            Some(at.strftime("%m-%d %H:%M").to_string())
        };
        for (words, wanted) in [
            ("in 2 hours", "12-23 10:30"),
            ("in 1h 30m", "12-23 10:00"),
            ("half an hour from now", "12-23 09:00"),
            ("tomorrow 9am", "12-24 09:00"),
            ("Friday 16:00", "12-25 16:00"),
            ("16:00 on Friday", "12-25 16:00"),
            ("wed 8am", "12-30 08:00"),
            ("next wednesday at 9 am", "12-30 09:00"),
            ("9am", "12-23 09:00"),
            ("7:15", "12-24 07:15"),
            ("tomorrow", "12-24 09:00"),
            ("2026-12-31 18:00", "12-31 18:00"),
        ] {
            assert_eq!(said(words).as_deref(), Some(wanted), "{words}");
        }
        for words in ["", "someday", "in a while", "25:00", "Blursday 9am"] {
            assert_eq!(said(words), None, "{words}");
        }
        assert_eq!(
            moment("2026-12-23T09:00:00+09:00", &now),
            Some(1_797_984_000_000)
        );
    }

    #[test]
    fn a_schedule_is_taken_as_models_write_it() {
        let kept = schedule(&json!(
            r#"{"type":"weekly","time":"09:00","weekdays":["Mon","friday"]}"#
        ))
        .unwrap();
        assert_eq!(
            kept,
            json!({ "type": "daily", "time": "09:00", "weekdays": [1, 5] })
        );
        let kept = schedule(&json!({ "type": "interval", "every_minutes": 15, "starts_at": "2026-12-23T00:00:00Z", "window_start": "09:00", "window_end": "17:00" })).unwrap();
        assert_eq!(kept["window"], json!({ "start": "09:00", "end": "17:00" }));
        assert!(schedule(&json!({ "type": "weekly", "time": "09:00" })).is_err());
        assert!(schedule(&json!({ "type": "hourly" })).is_err());
    }
}
