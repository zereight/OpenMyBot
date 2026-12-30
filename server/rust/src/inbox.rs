//! What waits on the person and what bots sent them (server/host/place-inbox.ts, server/host/person-waits.ts and
//! shared/person-wait.ts), on a computer of one's own. An ask is the open card itself, read where it was asked. Lines
//! are only read, marked and dropped here: nothing this server runs files one yet.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use omb_gate::json::{cut_at, is_js_space, utf16_len};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::messages::{Error, Messages};
use crate::roster::{Bot, Roster, Spot};
use crate::sessions::now;
use crate::stored;

const FILE: &str = "place-inbox.json";
const MAX_LINES: usize = 2_000;
const MAX_SEEN_ASKS: usize = 2_000;
const DAY: f64 = 24.0 * 60.0 * 60_000.0;
const KEEP: f64 = 30.0 * DAY;
const NEEDS_YOU: f64 = 7.0 * DAY;
const VIEW_ROWS: usize = 200;
const TEXT_MAX: usize = 4_000;

const OPEN_CARDS: &str = "SELECT thread_id, id, at, json, rowid FROM messages
    WHERE kind IN ('activity', 'digest', 'options') AND kind = 'options'
    AND json_extract(json, '$.card.requestId') IS NOT NULL AND json_extract(json, '$.card.answered') IS NULL
    AND coalesce(json_extract(json, '$.card.dismissed'), 0) = 0 AND coalesce(json_extract(json, '$.card.expired'), 0) = 0
    AND json_extract(json, '$.helperIntro') IS NULL AND json_extract(json, '$.inbox') IS NULL ORDER BY at";
const MAY_WAIT: &str = "SELECT DISTINCT thread_id FROM messages WHERE kind IN ('secret', 'signin', 'connector') AND at >= ?1
    UNION SELECT DISTINCT thread_id FROM messages WHERE kind = 'text' AND json_extract(json, '$.automation.needsYou') IS NOT NULL AND json_extract(json, '$.automation.copyOf') IS NULL AND at >= ?1
    UNION SELECT DISTINCT thread_id FROM messages WHERE kind IN ('activity', 'digest', 'options') AND kind = 'options' AND at >= ?1
    AND json_extract(json, '$.card.requestId') IS NOT NULL AND json_extract(json, '$.card.answered') IS NULL AND coalesce(json_extract(json, '$.card.dismissed'), 0) = 0";

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Line {
    id: String,
    bot_id: String,
    thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<String>,
    kind: String,
    from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    working_for: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The guest whose conversation this is: it is theirs, not the owner's.
    guest: Option<String>,
    text: String,
    at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    until_reply: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    version: u8,
    lines: Vec<Line>,
    seen_asks: Vec<String>,
}

impl Line {
    fn is_owners(&self) -> bool {
        self.guest.is_none()
    }
}

impl Kept {
    fn line(&mut self, id: &str) -> Option<&mut Line> {
        let mut own = self.lines.iter_mut().filter(|line| line.is_owners());
        own.find(|line| line.id == id)
    }

    fn read(data: &Path) -> Result<Self, Error> {
        let Some(text) = stored::read(data, FILE)? else {
            return Ok(Self {
                version: 1,
                lines: Vec::new(),
                seen_asks: Vec::new(),
            });
        };
        let mut kept: Self = stored::lossy(&text)?;
        kept.lines.retain(|line| {
            let elsewhere = line.job.as_ref().is_some_and(|job| *job != line.thread_id);
            !(line.kind == "result" && line.working_for.is_some() && elsewhere)
        });
        Ok(kept)
    }

    pub fn forget(&mut self, threads: &[&str]) -> bool {
        let before = self.lines.len();
        self.lines
            .retain(|line| !threads.contains(&&*line.thread_id));
        self.lines.len() != before
    }
}

/// Saves what `edit` changed, when it says it changed something. A file that cannot be read is never replaced.
pub fn change(data: &Path, edit: impl FnOnce(&mut Kept) -> bool) -> Result<(), Error> {
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut kept = Kept::read(data)?;
    if !edit(&mut kept) {
        return Ok(());
    }
    let oldest = now() - KEEP;
    kept.lines.retain(|line| line.at > oldest);
    let most = |length: usize, max: usize| length.saturating_sub(max);
    kept.lines.drain(..most(kept.lines.len(), MAX_LINES));
    kept.seen_asks
        .drain(..most(kept.seen_asks.len(), MAX_SEEN_ASKS));
    let text = serde_json::to_string(&kept)?;
    stored::write(data, FILE, &format!("{text}\n"))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `clip` in server/host/text-clip.ts.
fn clip(text: &str) -> String {
    let text = trimmed(text);
    if utf16_len(text) <= TEXT_MAX {
        return text.to_owned();
    }
    let cut = cut_at(text, TEXT_MAX - 1);
    format!("{}…", cut.trim_end_matches(is_js_space))
}

fn first<'a>(values: &[&'a Value]) -> &'a str {
    let said = values.iter().filter_map(|value| value.as_str());
    said.into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

/// `personWait` in shared/person-wait.ts: what kind of answer the row waits for, and the words for it.
pub(crate) fn waits(row: &Value) -> Option<(&'static str, &str)> {
    let any = |card: &Value, names: &[&str]| names.iter().any(|name| truthy(&card[*name]));
    match row["kind"].as_str()? {
        "secret" => {
            let card = &row["secret"];
            let over = ["provided", "dismissed", "superseded", "resumed", "stopped"];
            (truthy(card) && !any(card, &over)).then(|| ("password", first(&[&card["label"]])))
        }
        "signin" => {
            let card = &row["signIn"];
            let over = [
                "done",
                "cancelled",
                "expired",
                "superseded",
                "answeredInChat",
            ];
            let over = over.iter().any(|name| card[*name] == true);
            (truthy(card) && !over && !any(card, &["resumed", "stopped"]))
                .then(|| ("sign-in", first(&[&card["instruction"], &card["site"]])))
        }
        "connector" => {
            let card = &row["connector"];
            let over = ["dismissed", "superseded", "resumed", "stopped"];
            let offer = first(&[&card["resumeKey"]]).starts_with("first-hour-");
            (truthy(card) && card["status"] != "connected" && !any(card, &over) && !offer)
                .then(|| ("connect", first(&[&card["label"]])))
        }
        "options" => {
            let card = &row["card"];
            let settled = [
                "quotaSwitch",
                "teamMemoryRequest",
                "autoApplied",
                "answered",
                "dismissed",
                "expired",
            ];
            if truthy(&row["inbox"]) || !truthy(&card["requestId"]) || any(card, &settled) {
                return None;
            }
            let review = [
                "skillRequest",
                "skillBatch",
                "routineRequest",
                "profileRequest",
                "modelRequest",
                "teamSetupRequest",
                "mcpRequest",
                "lendingLift",
            ];
            let kind = if any(card, &review) {
                "review"
            } else if truthy(&card["tool"]) {
                "approval"
            } else {
                "question"
            };
            Some((kind, first(&[&card["subtitle"], &card["title"]])))
        }
        _ => None,
    }
}

fn person_wrote(row: &Value) -> bool {
    row["role"] == "user"
        && !truthy(&row["peerAsk"])
        && !truthy(&row["relayed"])
        && row["via"] != "api"
        && !truthy(&row["automated"])
}

/// Whether the text tags the bot (`mentionsBot` in shared/person-wait.ts).
pub fn tags(text: &str, name: &str) -> bool {
    let name = trimmed(name).to_lowercase();
    !name.is_empty()
        && text.match_indices('@').any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let opens = before.is_none_or(|c| {
                is_js_space(c) || "(*_~[{<'\"\u{2018}\u{201c}〈《「『【（".contains(c)
            });
            let after = &text[at + 1..];
            let named: String = after.chars().take(name.chars().count()).collect();
            let next = after[named.len()..].chars().next();
            opens
                && named.to_lowercase() == name
                && !next.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
}

/// The questions on the branch the person has written past (`overtakenQuestions` in shared/person-wait.ts).
fn overtaken(path: &[&Value], room: bool) -> HashSet<String> {
    let mut passed = HashSet::new();
    let (mut replied, mut texts) = (HashSet::new(), Vec::new());
    let (mut since, mut spoken) = (HashSet::new(), HashSet::new());
    let mut wrote = false;
    for row in path.iter().rev() {
        if person_wrote(row) {
            wrote = true;
            replied.extend(row["replyToId"].as_str());
            texts.extend(row["text"].as_str());
            spoken.extend(since.drain());
            continue;
        }
        let from = row["from"]["botId"].as_str();
        let actor = if row["kind"] == "digest" {
            let by = row["digest"]["botId"].as_str().or(from);
            by.filter(|_| row["turnSucceeded"] == true)
        } else {
            from.filter(|_| row["role"] == "bot" && row["kind"] == "text")
        };
        since.extend(actor);
        if waits(row).is_some_and(|(kind, _)| kind == "question") {
            let id = row["id"].as_str().unwrap_or_default();
            let name = row["from"]["name"].as_str();
            let answered = replied.contains(id)
                || from.is_some_and(|from| spoken.contains(from))
                || name.is_some_and(|name| texts.iter().any(|text| tags(text, name)));
            if if room { answered } else { wrote } {
                passed.insert(id.to_owned());
            }
        }
    }
    passed
}

fn at(row: &Value) -> f64 {
    row["at"].as_f64().unwrap_or(0.0)
}

fn routine_report(row: &Value) -> bool {
    let line = &row["automation"];
    row["role"] == "bot" && row["kind"] == "text" && !line.is_null() && line["copyOf"].is_null()
}

/// The newest routine's question nobody wrote past, unless the routine reported again since (`restingRoutineAsk`).
fn routine_ask<'a>(path: &[&'a Value], since: f64) -> Option<(&'a Value, String)> {
    let mut settled = HashSet::new();
    for row in path.iter().rev() {
        if at(row) < since || person_wrote(row) {
            return None;
        }
        if !routine_report(row) {
            continue;
        }
        let line = &row["automation"];
        let routine = line["routineId"].as_str();
        if line["needsYou"] != true {
            settled.insert(routine);
        } else if !settled.contains(&routine) {
            let text = trimmed(row["text"].as_str().unwrap_or_default());
            let asked = line["question"].as_str();
            return Some((
                row,
                asked.map_or_else(|| last_paragraph(text), str::to_owned),
            ));
        }
    }
    None
}

fn last_paragraph(text: &str) -> String {
    let mut start = 0;
    for (index, _) in text.match_indices('\n') {
        let rest = &text[index + 1..];
        let blank = rest.trim_start_matches(is_js_space);
        if rest[..rest.len() - blank.len()].contains('\n') {
            start = text.len() - blank.len();
        }
    }
    trimmed(&text[start..]).to_owned()
}

/// What the conversation rests on, and the words for it (`restsOn` in server/host/person-waits.ts).
fn rests_on<'a>(path: &[&'a Value], room: bool) -> Option<(&'a Value, String)> {
    let since = now() - NEEDS_YOU;
    let passed = overtaken(path, room);
    let card = path.iter().rev().find_map(|row| {
        let (kind, label) = waits(row)?;
        let id = row["id"].as_str().unwrap_or_default();
        (kind != "approval" && !passed.contains(id)).then(|| (*row, label.to_owned()))
    });
    let card = card.filter(|(row, _)| at(row) > since);
    let ask = routine_ask(path, since);
    match (card, ask) {
        (Some(card), Some(ask)) if at(card.0) < at(ask.0) => Some(ask),
        (card, ask) => card.or(ask),
    }
}

struct Conversation {
    rows: Vec<Value>,
    leaf: Option<String>,
}

impl Conversation {
    /// Its rows from `first` on: nothing before a row says whether that row still waits.
    fn read(messages: &Messages, thread: &str, first: i64) -> Result<Self, Error> {
        let (rows, leaf) = messages.since(thread, first)?;
        let rows = rows.iter().map(|row| stored::lossy(row));
        Ok(Self {
            rows: rows.collect::<Result<_, _>>()?,
            leaf,
        })
    }

    fn path(&self) -> Vec<&Value> {
        let by_id: HashMap<&str, &Value> = self
            .rows
            .iter()
            .filter_map(|row| Some((row["id"].as_str()?, row)))
            .collect();
        let mut path = Vec::new();
        let mut at = self.leaf.as_deref().and_then(|id| by_id.get(id));
        while let Some(row) = at.filter(|_| path.len() < self.rows.len()) {
            path.push(*row);
            at = row["parentId"].as_str().and_then(|id| by_id.get(id));
        }
        path.reverse();
        path
    }
}

fn ask(roster: &Roster, spots: &HashMap<&str, Spot>, thread: &str, row: &Value) -> Option<Value> {
    let spot = spots.get(thread)?;
    let from = row["from"]["botId"].as_str();
    let bot = from.filter(|id| roster.bot(id).is_some()).or(spot.bot)?;
    let id = &row["id"];
    let mut origin = json!({ "botId": bot, "threadId": thread, "title": spot.title });
    if let Some(group) = &spot.group {
        origin["groupId"] = group.as_str().into();
    }
    origin["messageId"] = id.clone();
    let name = roster.bot(bot)?.name();
    Some(
        json!({ "id": id, "kind": "ask", "tab": "needs-you", "from": { "name": name, "botId": bot }, "origin": origin }),
    )
}

/// Every open ask, with the original a routine's copy of a question was made from.
fn asks(
    messages: &Messages,
    roster: &Roster,
    spots: &HashMap<&str, Spot>,
    seen: &[String],
) -> Result<Vec<(Value, Option<String>)>, Error> {
    type Card = (String, String, f64, String, i64);
    let (cards, waiting) = messages.snapshot(|database| {
        let mut cards = database.prepare_cached(OPEN_CARDS)?;
        let cards = cards.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        let cards = cards.collect::<Result<Vec<Card>, _>>()?;
        let mut waiting = database.prepare_cached(MAY_WAIT)?;
        let waiting = waiting.query_map([now() - NEEDS_YOU], |row| row.get(0))?;
        Ok((cards, waiting.collect::<Result<Vec<String>, _>>()?))
    })?;
    let open = |thread: &str| spots.get(thread).is_some_and(|spot| !spot.closed);
    let room = |thread: &str| spots.get(thread).is_some_and(|spot| spot.group.is_some());
    let mut first: HashMap<String, i64> = HashMap::new();
    for (thread, .., row) in &cards {
        let first = first.entry(thread.clone()).or_insert(*row);
        *first = (*first).min(*row);
    }
    let mut passed: HashMap<String, HashSet<String>> = HashMap::new();
    let mut listed: Vec<(String, Value, Option<String>)> = Vec::new();
    for (thread, id, sent, json, _) in cards {
        let row: Value = stored::lossy(&json)?;
        let Some((_, words)) = waits(&row).filter(|_| open(&thread)) else {
            continue;
        };
        if !passed.contains_key(&thread) {
            let said = Conversation::read(messages, &thread, first[&thread])?;
            passed.insert(thread.clone(), overtaken(&said.path(), room(&thread)));
        }
        if passed[&thread].contains(&id) {
            continue;
        }
        let Some(mut line) = ask(roster, spots, &thread, &row) else {
            continue;
        };
        line["text"] = clip(words).into();
        line["at"] = json!(sent as i64);
        line["unread"] = (!seen.contains(&id)).into();
        line["card"] = row["card"].clone();
        let copy = row["automation"]["copyOf"].as_str().map(str::to_owned);
        let key = format!("{thread}\0{}", row["card"]["requestId"]);
        match listed.iter_mut().find(|(known, ..)| *known == key) {
            Some(known) => *known = (key, line, copy),
            None => listed.push((key, line, copy)),
        }
    }
    let known: HashSet<Value> = listed
        .iter()
        .map(|(_, line, _)| line["id"].clone())
        .collect();
    let mut resting = Vec::new();
    for thread in waiting.iter().filter(|thread| open(thread)) {
        let Some(first) = messages.first_since(thread, now() - NEEDS_YOU)? else {
            continue;
        };
        let said = Conversation::read(messages, thread, first)?;
        let path = said.path();
        let Some((row, words)) = rests_on(&path, room(thread)) else {
            continue;
        };
        let card = &row["card"];
        if known.contains(&row["id"]) || (row["kind"] == "options" && !truthy(&card["requestId"])) {
            continue;
        }
        let Some(mut line) = ask(roster, spots, thread, row) else {
            continue;
        };
        line["text"] = clip(&words).into();
        line["at"] = row["at"].clone();
        line["unread"] = (!seen.iter().any(|id| row["id"] == **id)).into();
        for name in ["card", "secret", "signIn", "connector"] {
            if truthy(&row[name]) && (name != "card" || row["kind"] == "options") {
                line[name] = row[name].clone();
            }
        }
        resting.push(line);
    }
    resting.sort_by(|a, b| at(b).total_cmp(&at(a)));
    let listed = listed.into_iter().map(|(_, line, copy)| (line, copy));
    Ok(listed
        .chain(resting.into_iter().map(|line| (line, None)))
        .collect())
}

/// Whether the person wrote there after the bot's message reached them, or in a room replied to it.
fn answered(database: &Connection, line: &Line) -> Result<bool, Error> {
    if line.kind != "message" {
        return Ok(false);
    }
    let newest = "SELECT at, json FROM messages WHERE thread_id = ? ORDER BY rowid DESC";
    let mut newest = database.prepare_cached(newest)?;
    let mut newest = newest.query([&line.thread_id])?;
    while let Some(row) = newest.next()? {
        if row.get::<_, f64>(0)? < line.at {
            break;
        }
        let row: Value = stored::lossy(row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?)?;
        if row["role"] == "user"
            && !truthy(&row["peerAsk"])
            && !truthy(&row["relayed"])
            && row["via"] != "api"
            && (line.until_reply != Some(true) || row["replyToId"] == *line.id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn news(database: &Connection, title: &str, line: &Line, done: bool) -> Result<Value, Error> {
    let mut row = json!({
        "id": line.id, "kind": line.kind, "tab": if done { "done" } else { "info" },
        "from": { "name": line.from, "botId": line.bot_id },
    });
    if let Some(other) = &line.working_for {
        row["workingFor"] = other.clone();
    }
    let mut origin = json!({ "botId": line.bot_id, "threadId": line.thread_id, "title": title });
    if let Some(group) = &line.group_id {
        origin["groupId"] = group.as_str().into();
    }
    let newest = "SELECT id FROM messages WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1";
    let newest = || {
        let mut newest = database.prepare_cached(newest)?;
        newest
            .query_row([&line.thread_id], |row| row.get::<_, String>(0))
            .optional()
    };
    let focus = if line.kind == "message" {
        Some(line.id.clone())
    } else {
        newest()?
    };
    if let Some(focus) = focus {
        origin["messageId"] = focus.into();
    }
    row["origin"] = origin;
    row["text"] = clip(&line.text).into();
    row["at"] = json!(line.at as i64);
    row["unread"] = (line.seen != Some(true)).into();
    if line.kind == "message" {
        row["replies"] = true.into();
    }
    Ok(row)
}

/// Every line of the inbox, open asks first, with the original a routine's copy of a question was made from.
fn rows(
    data: &Path,
    messages: &Messages,
    roster: &Roster,
) -> Result<Vec<(Value, Option<String>)>, Error> {
    let mut kept = Kept::read(data)?;
    kept.lines.retain(Line::is_owners);
    let spots = roster.spots()?;
    let mut rows = asks(messages, roster, &spots, &kept.seen_asks)?;
    messages.snapshot(|database| {
        for line in &kept.lines {
            let read = line.kind == "result" && line.seen == Some(true);
            let done = line.done == Some(true) || read || answered(database, line)?;
            let title = match spots.get(&*line.thread_id) {
                Some(spot) => spot.title.clone(),
                None => roster.bot(&line.bot_id).map_or_else(String::new, Bot::name),
            };
            rows.push((news(database, &title, line, done)?, None));
        }
        Ok(())
    })?;
    Ok(rows)
}

/// The inbox as its panel lists it: what is still active first, then what is settled, newest first in each.
pub fn view(data: &Path, messages: &Messages, roster: &Roster) -> Result<Value, Error> {
    let mut rows = rows(data, messages, roster)?;
    rows.sort_by(|(a, _), (b, _)| {
        let done = (a["tab"] == "done").cmp(&(b["tab"] == "done"));
        done.then(at(b).total_cmp(&at(a)))
    });
    rows.truncate(VIEW_ROWS);
    let shown: HashSet<String> = rows
        .iter()
        .filter_map(|(row, _)| row["id"].as_str().map(str::to_owned))
        .collect();
    rows.retain(|(_, copy)| copy.as_ref().is_none_or(|of| !shown.contains(of)));
    let rows: Vec<Value> = rows.into_iter().map(|(row, _)| row).collect();
    Ok(json!({ "botId": null, "threadId": null, "rows": rows, "anchor": null }))
}

/// How many lines wait on the person (`countsForYou` in packages/phone-protocol/src/inbox-reason.ts).
pub fn count(view: &Value) -> usize {
    let rows = view["rows"].as_array().into_iter().flatten();
    rows.filter(|row| {
        let unread = row["tab"] == "info" && row["unread"] == true;
        row["kind"] != "result" && (row["tab"] == "needs-you" || unread)
    })
    .count()
}

pub enum Marked {
    Done,
    Unknown,
    /// It waits on an answer, so it is not the person's to put away.
    Ask,
    /// A routine's question in words, which is let go where it was asked.
    LetGo {
        thread: String,
        automation: Value,
    },
}

fn open_ask(
    data: &Path,
    messages: &Messages,
    roster: &Roster,
    id: &str,
) -> Result<Option<Value>, Error> {
    let seen = Kept::read(data)?.seen_asks;
    let asks = asks(messages, roster, &roster.spots()?, &seen)?;
    let found = asks.into_iter().find(|(row, _)| row["id"] == id);
    Ok(found.map(|(row, _)| row))
}

/// The person read the line or the open ask, or marked it unread again. False where the inbox has no such line.
pub fn mark_read(
    data: &Path,
    messages: &Messages,
    roster: &Roster,
    id: &str,
    read: bool,
) -> Result<bool, Error> {
    let mut found = false;
    change(data, |kept| {
        kept.line(id).is_some_and(|line| {
            found = true;
            let changed = (line.seen == Some(true)) != read;
            line.seen = Some(read);
            changed
        })
    })?;
    if found || open_ask(data, messages, roster, id)?.is_none() {
        return Ok(found);
    }
    change(data, |kept| {
        let was = kept.seen_asks.iter().any(|seen| seen == id);
        kept.seen_asks.retain(|seen| read || seen != id);
        if read && !was {
            kept.seen_asks.push(id.to_owned());
        }
        was != read
    })?;
    Ok(true)
}

pub fn mark_all_read(data: &Path, messages: &Messages, roster: &Roster) -> Result<(), Error> {
    let open = asks(messages, roster, &roster.spots()?, &[])?;
    change(data, |kept| {
        let mut changed = false;
        for line in kept.lines.iter_mut().filter(|line| line.is_owners()) {
            changed |= line.seen != Some(true);
            line.seen = Some(true);
        }
        for (row, _) in &open {
            let id = row["id"].as_str().unwrap_or_default();
            if !kept.seen_asks.iter().any(|seen| seen == id) {
                kept.seen_asks.push(id.to_owned());
                changed = true;
            }
        }
        changed
    })
}

/// The person needs nothing more from the line.
pub fn mark_done(
    data: &Path,
    messages: &Messages,
    roster: &Roster,
    id: &str,
) -> Result<Marked, Error> {
    let mut found = false;
    change(data, |kept| {
        kept.line(id).is_some_and(|line| {
            found = true;
            let changed = line.done != Some(true);
            if changed {
                (line.done, line.seen) = (Some(true), Some(true));
            }
            changed
        })
    })?;
    if found {
        return Ok(Marked::Done);
    }
    let Some(ask) = open_ask(data, messages, roster, id)? else {
        return Ok(Marked::Unknown);
    };
    let thread = ask["origin"]["threadId"].as_str().unwrap_or_default();
    let said = messages.message(thread, id)?;
    let said: Value = said.map_or(Ok(Value::Null), |said| stored::lossy(&said))?;
    let mut automation = said["automation"].clone();
    if said["kind"] != "text" || !truthy(&automation["needsYou"]) || truthy(&automation["copyOf"]) {
        return Ok(Marked::Ask);
    }
    if let Some(automation) = automation.as_object_mut() {
        automation.shift_remove("needsYou");
    }
    Ok(Marked::LetGo {
        thread: thread.to_owned(),
        automation,
    })
}

/// The person opened the conversation, so what waited there is read.
pub fn seen(data: &Path, thread: &str) -> Result<(), Error> {
    change(data, |kept| {
        let mut changed = false;
        let own = kept.lines.iter_mut().filter(|line| line.is_owners());
        for line in own.filter(|line| line.thread_id == thread) {
            changed |= line.seen != Some(true);
            line.seen = Some(true);
        }
        changed
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: &str, more: Value) -> Value {
        let card = json!({ "requestId": id, "title": "T", "subtitle": "Which?" });
        let mut row = json!({ "id": id, "at": 1, "role": "bot", "kind": "options", "card": card });
        for (name, value) in more.as_object().unwrap() {
            row[name] = value.clone();
        }
        row
    }

    #[test]
    fn only_an_open_card_waits() {
        let kind = |row: Value| waits(&row).map(|(kind, _)| kind);
        let card = |more: Value| {
            let mut row = question("q", json!({}));
            for (name, value) in more.as_object().unwrap() {
                row["card"][name] = value.clone();
            }
            kind(row)
        };
        assert_eq!(card(json!({})), Some("question"));
        assert_eq!(card(json!({ "tool": "Bash" })), Some("approval"));
        assert_eq!(card(json!({ "skillRequest": {} })), Some("review"));
        for over in [
            "answered",
            "dismissed",
            "expired",
            "quotaSwitch",
            "autoApplied",
        ] {
            assert_eq!(card(json!({ over: true })), None, "{over}");
        }
        assert_eq!(kind(question("q", json!({ "inbox": {} }))), None);
        let secret = |card: Value| kind(json!({ "kind": "secret", "secret": card }));
        assert_eq!(secret(json!({ "label": "Key" })), Some("password"));
        assert_eq!(secret(json!({ "label": "Key", "provided": true })), None);
    }

    #[test]
    fn in_a_room_only_an_answer_to_the_bot_passes_its_question() {
        let asked = question("q", json!({ "from": { "botId": "a", "name": "Ann" } }));
        let passed = |room: bool, said: Value| {
            let mut line = json!({ "id": "u", "role": "user", "kind": "text" });
            for (name, value) in said.as_object().unwrap() {
                line[name] = value.clone();
            }
            !overtaken(&[&asked, &line], room).is_empty()
        };
        assert!(passed(false, json!({ "text": "ok" })));
        assert!(!passed(false, json!({ "text": "ok", "relayed": true })));
        assert!(!passed(true, json!({ "text": "ok" })));
        assert!(passed(true, json!({ "text": "ok", "replyToId": "q" })));
        assert!(passed(true, json!({ "text": "yes (@ann)" })));
        for other in ["@Annie", "a@ann", "Ann"] {
            assert!(!passed(true, json!({ "text": other })), "{other}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_replaced() {
        let data = std::env::temp_dir().join(format!("omb-inbox-{}", crate::engine::uuid()));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(FILE), "{ half").unwrap();
        assert!(change(&data, |_| true).is_err());
        assert_eq!(std::fs::read_to_string(data.join(FILE)).unwrap(), "{ half");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_last_paragraph_is_what_a_report_asks() {
        assert_eq!(last_paragraph("One.\n\nTwo.\n \nAsk\nme?"), "Ask\nme?");
        assert_eq!(last_paragraph("Ask?"), "Ask?");
    }
}
