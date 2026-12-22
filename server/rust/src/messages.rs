//! A conversation's stored messages one page at a time, as server/thread-history.ts and server/host/message-pages.ts read
//! them. A row's JSON goes out as it is stored; only the members a page changes are rewritten.

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, Row, params};
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::{RawValue, to_raw_value};

const TOOL_OUTPUT_PREVIEW: usize = 1_000;

pub enum Place {
    Newest,
    Before(String),
    Around(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    messages: Vec<Box<RawValue>>,
    has_more: bool,
    active_leaf_id: Option<String>,
}

pub struct Messages(Mutex<Connection>);

struct Stored {
    id: String,
    kind: String,
    json: String,
}

#[derive(Debug)]
pub enum Error {
    Database(rusqlite::Error),
    Json(serde_json::Error),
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
            Self::Database(error) => error.fmt(to),
            Self::Json(error) => error.fmt(to),
        }
    }
}

impl Messages {
    pub fn open(data: &Path) -> Result<Self, String> {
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
        let read_only = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Connection::open_with_flags(&file, read_only)
            .map(|database| Self(Mutex::new(database)))
            .map_err(|error| format!("{}: {error}", file.display()))
    }

    /// `None` when the message a page is asked before or around is not in the conversation.
    pub fn page(&self, thread: &str, place: &Place, limit: usize) -> Result<Option<Page>, Error> {
        let mut database = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = database.transaction()?;
        let read = Reading {
            database: &snapshot,
            thread,
        };
        let Some((rows, has_more)) = read.page(place, limit)? else {
            return Ok(None);
        };
        Ok(Some(Page {
            messages: rows
                .into_iter()
                .map(Stored::shown)
                .collect::<Result<_, _>>()?,
            has_more,
            active_leaf_id: read.active_leaf()?,
        }))
    }
}

struct Reading<'a> {
    database: &'a Connection,
    thread: &'a str,
}

type Rows = (Vec<Stored>, bool);

impl Reading<'_> {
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
                whole = (self.chained()?, false);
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

    fn rowid(&self, id: &str) -> Result<Option<i64>, Error> {
        Ok(self
            .database
            .prepare_cached("SELECT rowid FROM messages WHERE thread_id = ? AND id = ?")?
            .query_row([self.thread, id], |row| row.get(0))
            .optional()?)
    }

    /// The whole conversation, with each row stored without a parent following the row before it.
    fn chained(&self) -> Result<Vec<Stored>, Error> {
        let mut rows = self.rows(
            "SELECT id, kind, json FROM messages WHERE thread_id = ? ORDER BY rowid",
            [self.thread],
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
    fn names_parent(&self) -> Result<bool, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Peek {
            #[serde(default, deserialize_with = "present")]
            parent_id: bool,
        }
        fn present<'de, D: Deserializer<'de>>(from: D) -> Result<bool, D::Error> {
            IgnoredAny::deserialize(from).map(|_| true)
        }
        Ok(serde_json::from_str::<Peek>(&self.json)?.parent_id)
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
    message.0.retain(|(key, _)| key != "png");
    let yes = to_raw_value(&true)?;
    message.set("hasImage", &yes);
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
    let (preview, yes) = (RawValue::from_string(preview)?, to_raw_value(&true)?);
    tool.set("output", &preview);
    tool.set("clipped", &yes);
    let tool = to_raw_value(&tool)?;
    message.set("tool", &tool);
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

/// A JSON object's members in their order, each value as written.
struct Fields<'a>(Vec<(String, &'a RawValue)>);

impl<'a> Fields<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.get())
    }

    fn truthy(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|value| !matches!(value, "null" | "false" | "0" | "-0" | "\"\""))
    }

    fn set(&mut self, key: &str, value: &'a RawValue) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some((_, old)) => *old = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }
}

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Fields<'de>;
            fn expecting(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
                to.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Fields(members))
            }
        }
        from.deserialize_map(Members)
    }
}

impl Serialize for Fields<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut map = to.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(rows: &[(&str, &str, &str)], leaf: Option<&str>) -> Messages {
        let database = Connection::open_in_memory().unwrap();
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
        Messages(Mutex::new(database))
    }

    fn told(messages: &Messages, place: &Place, limit: usize) -> String {
        serde_json::to_string(&messages.page("t", place, limit).unwrap()).unwrap()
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
