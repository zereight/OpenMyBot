//! A conversation's stored messages one page at a time, as server/thread-history.ts and server/host/message-pages.ts read
//! them. A row's JSON goes out as it is stored; only the members a page changes are rewritten.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Params, Row, TransactionBehavior, params,
};
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value};

use crate::cjk;
use crate::fields::Fields;
use crate::followups;
use crate::peer;
use crate::stored::Text;

const TOOL_OUTPUT_PREVIEW: usize = 1_000;
const READERS: usize = 8;

pub enum Place {
    Newest,
    Before(String),
    Around(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub messages: Vec<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
    pub active_leaf_id: Option<String>,
}

pub struct Messages {
    writer: Option<Mutex<Connection>>,
    readers: Readers,
}

struct Readers {
    idle: Mutex<Vec<Connection>>,
    returned: Condvar,
}

impl Readers {
    fn borrow(&self) -> Reader<'_> {
        let idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        let mut idle = self
            .returned
            .wait_while(idle, |idle| idle.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        Reader {
            database: idle.pop(),
            from: self,
        }
    }
}

struct Reader<'a> {
    database: Option<Connection>,
    from: &'a Readers,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        let mut idle = self
            .from
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        idle.extend(self.database.take());
        self.from.returned.notify_one();
    }
}

fn connect(file: &Path, mode: OpenFlags) -> Result<Connection, rusqlite::Error> {
    let database = Connection::open_with_flags(file, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    database.execute_batch(
        "PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = 67108864;",
    )?;
    Ok(database)
}

#[derive(Clone)]
struct Stored {
    id: String,
    kind: String,
    json: String,
}

#[derive(Debug)]
pub enum Error {
    /// A write was asked of a server that was not started with the folder's lease.
    NotOwned,
    File(std::io::Error),
    Database(rusqlite::Error),
    Json(serde_json::Error),
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::File(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOwned => to.write_str("this server only reads"),
            Self::File(error) => error.fmt(to),
            Self::Database(error) => error.fmt(to),
            Self::Json(error) => error.fmt(to),
        }
    }
}

impl Messages {
    /// `owned` when this server has the folder's lease, without which it never writes.
    pub fn open(data: &Path, owned: bool) -> Result<Self, String> {
        let entries = fs::read_dir(data).map_err(|error| format!("{}: {error}", data.display()))?;
        for entry in entries {
            let name = entry.map_err(|error| error.to_string())?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("messages-") && name.ends_with(".json") {
                return Err(format!(
                    "{name} is a conversation from before messages.db; open the folder once with the Node server, which moves it in"
                ));
            }
        }
        let file = data.join("messages.db");
        let open = || {
            let writer = owned.then(|| connect(&file, OpenFlags::SQLITE_OPEN_READ_WRITE));
            let readers = (0..READERS)
                .map(|_| connect(&file, OpenFlags::SQLITE_OPEN_READ_ONLY))
                .collect::<Result<_, _>>()?;
            Ok((writer.transpose()?.map(Mutex::new), readers))
        };
        let (writer, idle) =
            open().map_err(|error: rusqlite::Error| format!("{}: {error}", file.display()))?;
        Ok(Self {
            writer,
            readers: Readers {
                idle: Mutex::new(idle),
                returned: Condvar::new(),
            },
        })
    }

    /// `None` when the message a page is asked before or around is not in the conversation.
    pub fn page(&self, thread: &str, place: &Place, limit: usize) -> Result<Option<Page>, Error> {
        self.read(thread, |read| {
            let Some((rows, has_more)) = read.page(place, limit)? else {
                return Ok(None);
            };
            read.shown(rows, has_more).map(Some)
        })
    }

    /// Every message as stored, pictures and whole outputs included.
    pub fn whole(&self, thread: &str) -> Result<Page, Error> {
        self.read(thread, |read| {
            let rows = read.chained(0)?;
            Ok(Page {
                messages: rows
                    .into_iter()
                    .map(|row| RawValue::from_string(row.json))
                    .collect::<Result<_, _>>()?,
                has_more: None,
                active_leaf_id: read.active_leaf()?,
            })
        })
    }

    /// The rows from `first` on, each naming the row it follows, and where the conversation stands. Of a tool step or a
    /// screen, which nobody said, only its place.
    pub fn since(&self, thread: &str, first: i64) -> Result<(Vec<String>, Option<String>), Error> {
        self.read(thread, |read| {
            let rows = read.chained(first)?.into_iter().map(|row| {
                if !["activity", "screen"].contains(&row.kind.as_str()) {
                    return Ok(row.json);
                }
                #[derive(Deserialize, Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Step {
                    id: String,
                    at: f64,
                    parent_id: Option<String>,
                }
                let step: Step = serde_json::from_str(&row.json)?;
                Ok(serde_json::to_string(&step)?)
            });
            Ok((rows.collect::<Result<_, Error>>()?, read.active_leaf()?))
        })
    }

    /// The first row stored of those sent at `at` or later.
    pub fn first_since(&self, thread: &str, at: f64) -> Result<Option<i64>, Error> {
        self.snapshot(|database| {
            Ok(database
                .prepare_cached("SELECT min(rowid) FROM messages WHERE thread_id = ? AND at >= ?")?
                .query_row(params![thread, at], |row| row.get(0))?)
        })
    }

    /// The newest rows for a client that is not showing the conversation (server/host/snapshot-tail.ts): at least
    /// `floor`, and back far enough that every line it reads from them is the one it would read from `limit` rows.
    pub fn held(
        &self,
        thread: &str,
        floor: usize,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<Page, Error> {
        self.read(thread, |read| {
            let (mut rows, has_more) = read
                .page(&Place::Newest, limit)?
                .expect("the newest page names no message");
            let leaf = read.active_leaf()?;
            let start = first_read(&rows, leaf.as_deref(), cursor)?
                .into_iter()
                .fold(rows.len().saturating_sub(floor), usize::min);
            rows.drain(..start);
            read.shown(rows, has_more || start > 0)
        })
    }

    fn read<T>(
        &self,
        thread: &str,
        reading: impl FnOnce(&Reading<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.snapshot(|database| reading(&Reading { database, thread }))
    }

    pub fn snapshot<T>(
        &self,
        reading: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut reader = self.readers.borrow();
        let database = reader.database.as_mut().expect("held until it is dropped");
        reading(&*database.transaction()?)
    }

    pub fn owned(&self) -> bool {
        self.writer.is_some()
    }

    /// All of `writing` reaches the database, or none of it.
    pub fn write<T>(
        &self,
        writing: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let writer = self.writer.as_ref().ok_or(Error::NotOwned)?;
        let mut database = writer.lock().unwrap_or_else(PoisonError::into_inner);
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let written = writing(&change)?;
        change.commit()?;
        Ok(written)
    }

    /// The message the conversation stands at, when it is there: what reading it reads up to.
    pub fn standing(&self, thread: &str) -> Result<Option<String>, Error> {
        self.read(thread, |read| match read.active_leaf()? {
            Some(leaf) if read.rowid(&leaf)?.is_some() => Ok(Some(leaf)),
            _ => Ok(None),
        })
    }

    /// Goes to the branch `message` is on, to its newest end, and says where that is; `None` when it is not here.
    pub fn go_to(&self, thread: &str, message: &str) -> Result<Option<String>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            at: f64,
            parent_id: Option<String>,
        }
        self.write(|database| {
            let rows = Reading { database, thread }.chained(0)?;
            let Some(mut leaf) = rows
                .iter()
                .map(|row| row.id.as_str())
                .find(|id| *id == message)
            else {
                return Ok(None);
            };
            let mut newest: HashMap<String, (f64, &str)> = HashMap::new();
            for row in &rows {
                let Row { at, parent_id } = serde_json::from_str(&row.json)?;
                let Some(parent) = parent_id else { continue };
                let child = newest.entry(parent).or_insert((at, &row.id));
                if at >= child.0 {
                    *child = (at, &row.id);
                }
            }
            while let Some((_, child)) = newest.get(leaf) {
                leaf = child;
            }
            database.execute(
                "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?)
                 ON CONFLICT(thread_id) DO UPDATE SET active_leaf_id = excluded.active_leaf_id",
                [thread, leaf],
            )?;
            Ok(Some(leaf.to_owned()))
        })
    }

    /// One message, whole and as a page or an event carries it.
    pub fn one(&self, thread: &str, id: &str) -> Result<Option<Message>, Error> {
        self.read(thread, |read| read.one(id)?.map(Message::of).transpose())
    }

    /// Adds a message under the one the conversation stands at. `waited` is its place in the queue, which it leaves.
    pub fn append_next(
        &self,
        thread: &str,
        mut message: Map<String, Value>,
        waited: Option<&str>,
    ) -> Result<Box<RawValue>, Error> {
        self.write(|database| {
            if let Some(waited) = waited {
                followups::take(database, waited)?;
            }
            let read = Reading { database, thread };
            let parent = match read.active_leaf()? {
                Some(leaf) if read.rowid(&leaf)?.is_some() => Some(leaf),
                _ => None,
            };
            message.insert("parentId".into(), parent.into());
            add(database, thread, &message)
        })
    }

    /// Fills a new conversation, which then stands at the last line.
    pub fn import(&self, thread: &str, lines: &[Map<String, Value>]) -> Result<(), Error> {
        self.write(|database| {
            for line in lines {
                add(database, thread, line)?;
            }
            Ok(())
        })
    }

    /// Adds a message under its own `parentId`.
    pub fn append(
        &self,
        thread: &str,
        message: &Map<String, Value>,
    ) -> Result<Box<RawValue>, Error> {
        self.write(|database| add(database, thread, message))
    }

    /// Sets members of a stored message. Of those the row's other columns repeat, only its text may be one.
    pub fn mark(
        &self,
        thread: &str,
        id: &str,
        members: &[(&'static str, Value)],
    ) -> Result<Message, Error> {
        self.write(|database| {
            let mut row = Reading { database, thread }
                .one(id)?
                .expect("the caller stored the message");
            let mut message: Fields = serde_json::from_str(&row.json)?;
            for (name, value) in members {
                message.put(name, value);
            }
            row.json = serde_json::to_string(&message)?;
            database
                .prepare_cached("UPDATE messages SET json = ? WHERE thread_id = ? AND id = ?")?
                .execute([&row.json, thread, id])?;
            if let Some((_, text)) = members.iter().find(|(name, _)| *name == "text") {
                let text = text.as_str();
                database.execute(
                    "UPDATE messages SET text = ?, search_text = ? WHERE thread_id = ? AND id = ?",
                    params![text, text.and_then(cjk::search_text), thread, id],
                )?;
            }
            Message::of(row)
        })
    }

    /// Replaces what people felt about a message, which none of the row's other columns repeats.
    pub fn felt(&self, thread: &str, id: &str, reactions: &[Reaction]) -> Result<Message, Error> {
        self.write(|database| {
            let mut row = Reading { database, thread }
                .one(id)?
                .expect("the caller found the message");
            let mut message: Fields = serde_json::from_str(&row.json)?;
            if reactions.is_empty() {
                message.remove("reactions");
            } else {
                message.put("reactions", &reactions);
            }
            row.json = serde_json::to_string(&message)?;
            database
                .prepare_cached("UPDATE messages SET json = ? WHERE thread_id = ? AND id = ?")?
                .execute([&row.json, thread, id])?;
            Message::of(row)
        })
    }

    /// Whether nothing answered since the owner marked the conversation unread at `held` (server/host/room-reads.ts).
    pub fn still_held(&self, thread: &str, held: &str) -> Result<bool, Error> {
        self.read(thread, |read| {
            let rows = read.chained(0)?;
            let leaf = read.active_leaf()?;
            let lines = lines(&rows)?;
            let path = branch(&rows, &lines, leaf.as_deref()).1.unwrap_or_default();
            let at = path.iter().copied().find(|row| rows[*row].id == held);
            if !held.is_empty() && at.is_none() {
                return Ok(false);
            }
            let reply = |row: usize| {
                let working = ["activity", "screen", "digest", "compaction"];
                lines[row].role == "bot" && !working.contains(&rows[row].kind.as_str())
            };
            Ok(!path
                .iter()
                .any(|row| reply(*row) && at.is_none_or(|at| *row > at)))
        })
    }

    /// One message as stored.
    pub fn message(&self, thread: &str, id: &str) -> Result<Option<String>, Error> {
        self.snapshot(|database| {
            Ok(database
                .prepare_cached("SELECT json FROM messages WHERE thread_id = ? AND id = ?")?
                .query_row([thread, id], |row| row.get(0))
                .optional()?)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    #[serde(default)]
    role: String,
    text: Option<Text>,
    parent_id: Option<String>,
    peer_ask: Option<peer::Ask>,
    tool: Option<IgnoredAny>,
}

fn lines(rows: &[Stored]) -> Result<Vec<Line>, Error> {
    let lines = rows.iter().map(|row| serde_json::from_str(&row.json));
    Ok(lines.collect::<Result<_, _>>()?)
}

/// Where the leaf is in `rows`, and the rows above it down to it; neither when `rows` does not have it.
fn branch(
    rows: &[Stored],
    lines: &[Line],
    leaf: Option<&str>,
) -> (Option<usize>, Option<Vec<usize>>) {
    let at: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (row.id.as_str(), index))
        .collect();
    let leaf = leaf.and_then(|leaf| at.get(leaf).copied());
    let path = leaf.map(|leaf| {
        let above = |row: &usize| at.get(lines[*row].parent_id.as_deref()?).copied();
        let mut path: Vec<_> = std::iter::successors(Some(leaf), above).collect();
        path.reverse();
        path
    });
    (leaf, path)
}

/// Where in `rows` each line lies that a client reads from a conversation it is not showing.
fn first_read(
    rows: &[Stored],
    leaf: Option<&str>,
    cursor: Option<&str>,
) -> Result<Vec<usize>, Error> {
    let lines = lines(rows)?;
    let (leaf, branch) = branch(rows, &lines, leaf);
    let branch = branch.unwrap_or_else(|| (0..rows.len()).collect());
    let receipt = |row: usize| {
        matches!(
            rows[row].kind.as_str(),
            "digest" | "compaction" | "call" | "subagent"
        )
    };
    let user = |row: usize| lines[row].role == "user";
    let previewable = |row: usize| !receipt(row) && rows[row].kind != "screen";
    let person = |row: usize| {
        user(row)
            && !peer::wrote(
                lines[row].peer_ask.as_ref(),
                lines[row].text.as_ref().map_or("", |text| &text.0),
            )
    };
    let on_branch =
        |test: &dyn Fn(usize) -> bool| branch.iter().rev().copied().find(|row| test(*row));
    let anywhere = |test: &dyn Fn(usize) -> bool| (0..rows.len()).rev().find(|row| test(*row));
    let shown: HashSet<usize> = branch.iter().copied().collect();
    let parents: HashSet<&str> = lines
        .iter()
        .filter_map(|line| line.parent_id.as_deref())
        .collect();
    let read = [
        on_branch(&previewable),
        on_branch(&|row| user(row) || (previewable(row) && rows[row].kind != "activity")),
        on_branch(&person).max(on_branch(&|row| Some(rows[row].id.as_str()) == cursor)),
        anywhere(&user),
        anywhere(&|row| rows[row].kind == "activity" && lines[row].tool.is_some()),
        anywhere(&|row| !receipt(row)),
        on_branch(&|row| !receipt(row)),
        leaf,
    ];
    let other_ends = (0..rows.len())
        .filter(|row| !shown.contains(row) && !parents.contains(rows[*row].id.as_str()));
    Ok(read.into_iter().flatten().chain(other_ends).collect())
}

pub struct Message {
    pub whole: Box<RawValue>,
    pub shown: Box<RawValue>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: Box<RawValue>,
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<Box<RawValue>>,
}

impl Reaction {
    pub fn of_owner(emoji: &str, at: u64) -> Self {
        Self {
            emoji: to_raw_value(emoji).expect("text is plain JSON"),
            by: "user".into(),
            name: None,
            at: Some(to_raw_value(&at).expect("a number is plain JSON")),
        }
    }
}

impl Message {
    fn of(row: Stored) -> Result<Self, Error> {
        Ok(Self {
            whole: RawValue::from_string(row.json.clone())?,
            shown: row.shown()?,
        })
    }
}

struct Reading<'a> {
    database: &'a Connection,
    thread: &'a str,
}

type Rows = (Vec<Stored>, bool);

impl Reading<'_> {
    fn shown(&self, rows: Vec<Stored>, has_more: bool) -> Result<Page, Error> {
        Ok(Page {
            messages: rows
                .into_iter()
                .map(Stored::shown)
                .collect::<Result<_, _>>()?,
            has_more: Some(has_more),
            active_leaf_id: self.active_leaf()?,
        })
    }

    fn page(&self, place: &Place, limit: usize) -> Result<Option<Rows>, Error> {
        let near = match place {
            Place::Newest => self.before(i64::MAX, limit)?,
            Place::Before(id) => match self.rowid(id)? {
                Some(row) => self.before(row, limit)?,
                None => return Ok(None),
            },
            Place::Around(id) => match self.rowid(id)? {
                Some(row) => {
                    let (mut rows, earlier) = self.before(row, limit)?;
                    rows.extend(self.rows(
                        "SELECT id, kind, json FROM messages WHERE thread_id = ? AND rowid >= ? ORDER BY rowid LIMIT ?",
                        params![self.thread, row, limit.max(1) as i64],
                    )?);
                    (rows, earlier)
                }
                None => return Ok(None),
            },
        };
        let mut whole = near;
        for row in &whole.0 {
            if !row.names_parent()? {
                whole = (self.chained(0)?, false);
                break;
            }
        }
        let (rows, earlier) = whole;
        let at = |id: &str| rows.iter().position(|row| row.id == id);
        let (start, stop) = match place {
            Place::Newest => (rows.len().saturating_sub(limit), rows.len()),
            Place::Before(id) => {
                let stop = at(id).unwrap_or(rows.len());
                (stop.saturating_sub(limit), stop)
            }
            Place::Around(id) => {
                let index = at(id).expect("the page around a message holds it");
                let start = if limit == 0 {
                    index + 1
                } else {
                    index
                        .saturating_sub((limit - 1) / 2)
                        .min(rows.len().saturating_sub(limit))
                };
                (start, (start + limit).min(rows.len()))
            }
        };
        let kept = rows.into_iter().take(stop).skip(start).collect();
        Ok(Some((kept, start > 0 || earlier)))
    }

    fn rows(&self, query: &str, values: impl Params) -> Result<Vec<Stored>, Error> {
        let stored = |row: &Row<'_>| {
            Ok(Stored {
                id: row.get(0)?,
                kind: row.get(1)?,
                json: row.get(2)?,
            })
        };
        let mut query = self.database.prepare_cached(query)?;
        let rows = query.query_map(values, stored)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Up to `limit` rows before `row`, oldest first, and whether there are more.
    fn before(&self, row: i64, limit: usize) -> Result<Rows, Error> {
        let mut rows = self.rows(
            "SELECT id, kind, json FROM messages WHERE thread_id = ? AND rowid < ? ORDER BY rowid DESC LIMIT ?",
            params![self.thread, row, limit as i64 + 1],
        )?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        rows.reverse();
        Ok((rows, more))
    }

    fn one(&self, id: &str) -> Result<Option<Stored>, Error> {
        let row = self
            .rows(
                "SELECT id, kind, json FROM messages WHERE thread_id = ? AND id = ?",
                [self.thread, id],
            )?
            .pop();
        match row {
            Some(row) if !row.names_parent()? => {
                Ok(self.chained(0)?.into_iter().find(|row| row.id == id))
            }
            row => Ok(row),
        }
    }

    fn rowid(&self, id: &str) -> Result<Option<i64>, Error> {
        Ok(self
            .database
            .prepare_cached("SELECT rowid FROM messages WHERE thread_id = ? AND id = ?")?
            .query_row([self.thread, id], |row| row.get(0))
            .optional()?)
    }

    /// The conversation from row `first` on, with each row stored without a parent following the row before it.
    fn chained(&self, first: i64) -> Result<Vec<Stored>, Error> {
        let mut rows = self.rows(
            "SELECT id, kind, json FROM messages WHERE thread_id = ? AND rowid >= ? ORDER BY rowid",
            params![self.thread, first],
        )?;
        let mut previous = None;
        for row in &mut rows {
            if !row.names_parent()? {
                let parent = serde_json::to_string(&previous)?;
                let end = row.json.rfind('}').expect("a message is a JSON object");
                row.json
                    .replace_range(end.., &format!(",\"parentId\":{parent}}}"));
            }
            previous = Some(row.id.clone());
        }
        Ok(rows)
    }

    fn active_leaf(&self) -> Result<Option<String>, Error> {
        let newest = self
            .database
            .prepare_cached(
                "SELECT id FROM messages WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1",
            )?
            .query_row([self.thread], |row| row.get(0))
            .optional()?;
        if newest.is_none() {
            return Ok(None);
        }
        let stored: Option<Option<String>> = self
            .database
            .prepare_cached("SELECT active_leaf_id FROM thread_state WHERE thread_id = ?")?
            .query_row([self.thread], |row| row.get(0))
            .optional()?;
        Ok(stored.flatten().filter(|leaf| !leaf.is_empty()).or(newest))
    }
}

impl Stored {
    /// Reads no further than the member itself, which is among a row's first.
    fn names_parent(&self) -> Result<bool, Error> {
        struct Parent<'a>(&'a mut bool);
        impl<'de> Visitor<'de> for Parent<'_> {
            type Value = ();
            fn expecting(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
                to.write_str("a message")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(name) = map.next_key::<String>()? {
                    if name == "parentId" {
                        *self.0 = true;
                        return Ok(());
                    }
                    map.next_value::<IgnoredAny>()?;
                }
                Ok(())
            }
        }
        let mut named = false;
        let read =
            serde_json::Deserializer::from_str(&self.json).deserialize_map(Parent(&mut named));
        if !named {
            read?;
        }
        Ok(named)
    }

    /// As a page carries it: a screen without its picture, a plain tool step with a preview of its output.
    fn shown(self) -> Result<Box<RawValue>, Error> {
        let changed = match self.kind.as_str() {
            "screen" => without_picture(&self.json)?,
            "activity" if self.json.len() > TOOL_OUTPUT_PREVIEW => clipped(&self.json)?,
            _ => None,
        };
        Ok(match changed {
            Some(changed) => changed,
            None => RawValue::from_string(self.json)?,
        })
    }
}

fn without_picture(json: &str) -> Result<Option<Box<RawValue>>, Error> {
    let mut message: Fields = serde_json::from_str(json)?;
    if !message.truthy("png") {
        return Ok(None);
    }
    message.remove("png");
    message.set("hasImage", to_raw_value(&true)?);
    Ok(Some(to_raw_value(&message)?))
}

fn clipped(json: &str) -> Result<Option<Box<RawValue>>, Error> {
    let mut message: Fields = serde_json::from_str(json)?;
    if !message.truthy("tool")
        || ["relay", "roomRequest", "comm", "threadRef"]
            .into_iter()
            .any(|key| message.truthy(key))
    {
        return Ok(None);
    }
    let mut tool: Fields =
        serde_json::from_str(message.get("tool").expect("a truthy member is there"))?;
    let Some(preview) = tool.get("output").and_then(preview) else {
        return Ok(None);
    };
    tool.set("output", RawValue::from_string(preview)?);
    tool.set("clipped", to_raw_value(&true)?);
    let tool = to_raw_value(&tool)?;
    message.set("tool", tool);
    Ok(Some(to_raw_value(&message)?))
}

/// The JSON string cut to the preview's length in UTF-16 units, never ending on half a surrogate pair; `None` when it is
/// no longer than that. JSON.stringify escapes a surrogate only when it stands alone.
fn preview(string: &str) -> Option<String> {
    let text = string.strip_prefix('"')?.strip_suffix('"')?;
    let (mut units, mut at, mut cut) = (0, 0, None);
    let mut lone_high = None;
    while let Some(character) = text[at..].chars().next() {
        let (length, width) = match text.as_bytes().get(at + 1) {
            Some(b'u') if character == '\\' => (6, 1),
            _ if character == '\\' => (2, 1),
            _ => (character.len_utf8(), character.len_utf16()),
        };
        if cut.is_none() && units + width > TOOL_OUTPUT_PREVIEW {
            let ends_on_high =
                units == TOOL_OUTPUT_PREVIEW && lone_high.is_some_and(|high| high + 6 == at);
            cut = Some(if ends_on_high { at - 6 } else { at });
        }
        if length == 6
            && u16::from_str_radix(&text[at + 2..at + 6], 16)
                .is_ok_and(|unit| (0xd800..0xdc00).contains(&unit))
        {
            lone_high = Some(at);
        }
        units += width;
        at += length;
        if let Some(cut) = cut {
            return Some(format!("\"{}\"", &text[..cut]));
        }
    }
    None
}

/// Stores the message and stands the conversation on it (server/message-db.ts). Returns it as stored.
fn add(
    database: &Connection,
    thread: &str,
    message: &Map<String, Value>,
) -> Result<Box<RawValue>, Error> {
    let json = serde_json::to_string(message)?;
    let field = |name: &str| message.get(name).and_then(Value::as_str);
    let id = field("id").expect("a new message has an id");
    let text = field("text");
    let at = message.get("at").and_then(Value::as_u64);
    database.execute(
        "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            thread,
            id,
            at.map(|at| at as i64),
            field("role"),
            field("kind"),
            text,
            json,
            text.and_then(cjk::search_text),
        ],
    )?;
    database.execute(
        "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?)
         ON CONFLICT(thread_id) DO UPDATE SET active_leaf_id = excluded.active_leaf_id",
        [thread, id],
    )?;
    Ok(RawValue::from_string(json)?)
}

/// The memory files of a deleted bot the search knows (`deleteBotMemoryFiles` in server/message-db.ts).
pub fn delete_memory_rows(database: &Connection, bot: &str) -> Result<(), Error> {
    let there = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'memory_files'";
    let there: i64 = database.query_row(there, [], |row| row.get(0))?;
    if there > 0 {
        database.execute("DELETE FROM memory_files WHERE bot_id = ?", [bot])?;
    }
    Ok(())
}

/// Every row of a conversation (`deleteThreads` in server/message-db.ts).
pub fn delete_rows(database: &Connection, thread: &str) -> Result<(), Error> {
    for table in [
        "chat_followups",
        "messages",
        "thread_state",
        "notification_log",
    ] {
        let there = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?";
        let there: i64 = database.query_row(there, [table], |row| row.get(0))?;
        if there > 0 {
            let delete = format!("DELETE FROM {table} WHERE thread_id = ?");
            database.execute(&delete, [thread])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Kept {
        messages: Messages,
        data: PathBuf,
    }

    impl std::ops::Deref for Kept {
        type Target = Messages;
        fn deref(&self) -> &Messages {
            &self.messages
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.data);
        }
    }

    fn messages(rows: &[(&str, &str, &str)], leaf: Option<&str>) -> Kept {
        let data = std::env::temp_dir().join(format!("omb-messages-{}", crate::engine::uuid()));
        fs::create_dir(&data).unwrap();
        let database = Connection::open(data.join("messages.db")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE messages (thread_id TEXT, id TEXT, kind TEXT, json TEXT, PRIMARY KEY (thread_id, id));
                 CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);",
            )
            .unwrap();
        for (id, kind, json) in rows {
            database
                .execute(
                    "INSERT INTO messages VALUES ('t', ?, ?, ?)",
                    [id, kind, json],
                )
                .unwrap();
        }
        database
            .execute("INSERT INTO thread_state VALUES ('t', ?)", [leaf])
            .unwrap();
        let messages = Messages::open(&data, false).unwrap();
        Kept { messages, data }
    }

    fn told(messages: &Messages, place: &Place, limit: usize) -> String {
        serde_json::to_string(&messages.page("t", place, limit).unwrap()).unwrap()
    }

    #[test]
    fn a_conversation_opens_while_another_read_is_still_going() {
        let messages = std::sync::Arc::new(messages(&[("a", "text", r#"{"id":"a"}"#)], None));
        let (told, opened) = std::sync::mpsc::channel();
        messages
            .snapshot(|_| {
                let messages = messages.clone();
                std::thread::spawn(move || told.send(messages.whole("t").is_ok()));
                assert_eq!(
                    opened.recv_timeout(std::time::Duration::from_secs(5)),
                    Ok(true)
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn a_crowd_of_reads_shares_the_connections_and_all_are_answered() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let messages = messages(&[("a", "text", r#"{"id":"a"}"#)], None);
        let (going, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let read = || {
            messages.snapshot(|_| {
                most.fetch_max(going.fetch_add(1, SeqCst) + 1, SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                going.fetch_sub(1, SeqCst);
                Ok(())
            })
        };
        std::thread::scope(|scope| {
            let reads: Vec<_> = (0..READERS * 5).map(|_| scope.spawn(read)).collect();
            assert!(reads.into_iter().all(|read| read.join().unwrap().is_ok()));
        });
        assert!(most.into_inner() <= READERS);
        assert_eq!(messages.readers.idle.lock().unwrap().len(), READERS);
    }

    #[test]
    fn rows_without_a_parent_follow_the_row_before_them() {
        let messages = messages(
            &[
                ("a", "text", r#"{"id":"a"}"#),
                ("b", "text", r#"{"id":"b"}"#),
                ("c", "text", r#"{"id":"c","parentId":null}"#),
            ],
            None,
        );
        assert_eq!(
            told(&messages, &Place::Newest, 2),
            r#"{"messages":[{"id":"b","parentId":"a"},{"id":"c","parentId":null}],"hasMore":true,"activeLeafId":"c"}"#,
        );
        assert_eq!(
            told(&messages, &Place::Before("b".into()), 5),
            r#"{"messages":[{"id":"a","parentId":null}],"hasMore":false,"activeLeafId":"c"}"#,
        );
    }

    #[test]
    fn reading_on_from_a_row_keeps_places_and_drops_what_nobody_said() {
        let messages = messages(
            &[
                ("a", "text", r#"{"id":"a","at":1}"#),
                (
                    "b",
                    "activity",
                    r#"{"id":"b","at":2,"tool":{"parentId":"x"}}"#,
                ),
                ("c", "text", r#"{"id":"c","at":3,"text":"hi"}"#),
            ],
            None,
        );
        let (rows, leaf) = messages.since("t", 1).unwrap();
        assert_eq!(rows[1], r#"{"id":"b","at":2.0,"parentId":"a"}"#);
        assert_eq!(rows[2], r#"{"id":"c","at":3,"text":"hi","parentId":"b"}"#);
        assert_eq!(leaf.as_deref(), Some("c"));
        assert_eq!(messages.since("t", 3).unwrap().0.len(), 1);
    }

    #[test]
    fn an_empty_conversation_has_no_leaf_and_an_unknown_message_no_page() {
        let messages = messages(&[], Some("gone"));
        assert_eq!(
            told(&messages, &Place::Newest, 5),
            r#"{"messages":[],"hasMore":false,"activeLeafId":null}"#
        );
        assert_eq!(told(&messages, &Place::Before("x".into()), 5), "null");
        assert_eq!(told(&messages, &Place::Around("x".into()), 5), "null");
    }

    #[test]
    fn a_branch_is_followed_to_its_newest_end() {
        let line = |id: &str, at: u32, parent: &str| {
            format!(r#"{{"id":"{id}","at":{at},"parentId":{parent}}}"#)
        };
        let lines = [
            line("a", 1, "null"),
            line("b", 2, r#""a""#),
            line("c", 3, r#""a""#),
            line("d", 3, r#""a""#),
            line("e", 4, r#""b""#),
        ];
        let rows: Vec<_> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .zip(&lines)
            .map(|(id, json)| (id, "text", json.as_str()))
            .collect();
        let mut messages = messages(&rows, Some("e"));
        assert!(matches!(messages.go_to("t", "a"), Err(Error::NotOwned)));
        messages.messages = Messages::open(&messages.data, true).unwrap();
        let go = |to| messages.go_to("t", to).unwrap();
        assert_eq!(go("a").as_deref(), Some("d"));
        assert_eq!(messages.standing("t").unwrap().as_deref(), Some("d"));
        assert_eq!((go("b").as_deref(), go("gone")), (Some("e"), None));
        assert_eq!(messages.standing("t").unwrap().as_deref(), Some("e"));
    }

    #[test]
    fn a_mark_holds_until_a_reply_after_it() {
        let line = |id: &str, role: &str, parent: &str| {
            format!(r#"{{"id":"{id}","role":"{role}","parentId":{parent}}}"#)
        };
        let (a, b) = (line("a", "user", "null"), line("b", "bot", r#""a""#));
        let (c, other) = (line("c", "bot", r#""b""#), line("d", "bot", r#""a""#));
        let rows = [
            ("a", "text", &*a),
            ("b", "text", &*b),
            ("c", "activity", &*c),
            ("d", "text", &*other),
        ];
        let messages = messages(&rows, Some("c"));
        let held = |at| messages.still_held("t", at).unwrap();
        assert!(held("b") && held("c"));
        assert!(!held("a") && !held("") && !held("gone") && !held("d"));
    }

    #[test]
    fn a_long_step_is_cut_in_utf16_units_and_the_rest_stays_as_written() {
        let step = |output: &str| {
            format!(r#"{{"n":1e-7,"tool":{{"output":"{output}","ok":true}},"z":1}}"#)
        };
        let shown = |json: String| clipped(&json).unwrap().map(|json| json.get().to_owned());
        assert_eq!(shown(step(&"x".repeat(1_000))), None);
        for (output, kept) in [
            ("x".repeat(1_001), "x".repeat(1_000)),
            (format!("{}😀", "x".repeat(999)), "x".repeat(999)),
            (format!("{}\\ud83dy", "x".repeat(999)), "x".repeat(999)),
            (
                format!("{}\\n\\ny", "x".repeat(999)),
                format!("{}\\n", "x".repeat(999)),
            ),
        ] {
            let expected = format!(
                r#"{{"n":1e-7,"tool":{{"output":"{kept}","ok":true,"clipped":true}},"z":1}}"#
            );
            assert_eq!(shown(step(&output)), Some(expected));
        }
        assert_eq!(
            shown(step(&"x".repeat(1_001)).replace("\"z\"", "\"relay\"")),
            None
        );
    }

    #[test]
    fn a_screen_goes_out_without_its_picture() {
        let shown = without_picture(r#"{"id":"s","png":"AAAA","at":1}"#)
            .unwrap()
            .unwrap();
        assert_eq!(shown.get(), r#"{"id":"s","at":1,"hasImage":true}"#);
        assert!(without_picture(r#"{"id":"s"}"#).unwrap().is_none());
    }
}
