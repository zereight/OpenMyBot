//! Search over every conversation (server/message-search-query.ts and `GET /api/search`). It scans the whole table, so it
//! reads through a connection of its own and holds up no write.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use hyper::StatusCode;
use omb_gate::json::is_js_space;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value as Column;
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::{Value, json};

use crate::history;
use crate::messages::Error;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;

const BEFORE: usize = 60;
const AFTER: usize = 90;

type Units = Vec<u16>;

fn units(text: &str) -> Units {
    text.encode_utf16().collect()
}

/// Where the lowercase `needle` stands in `said`, in UTF-16 units as the app counts them.
fn span(said: &str, needle: &str) -> Option<(usize, usize)> {
    let (needle, folded) = (units(needle), units(&said.to_lowercase()));
    let hit = folded
        .windows(needle.len().max(1))
        .position(|part| part == needle)?;
    let (mut at, mut folded_at, mut start) = (0, 0, None);
    for c in said.chars() {
        let next = at + c.len_utf16();
        let long: usize = c.to_lowercase().map(char::len_utf16).sum();
        if start.is_none() && hit < folded_at + long {
            start = Some(at);
        }
        if hit + needle.len() <= folded_at + long {
            return start.map(|start| (start, next - start));
        }
        (at, folded_at) = (next, folded_at + long);
    }
    None
}

fn one_line(said: &str) -> String {
    let words = said.split(is_js_space).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// The words around the hit, and where it is in them.
fn snippet(said: &str, needle: &str) -> (String, usize, usize) {
    let (hit, long) = span(said, needle).unwrap_or((0, 0));
    let whole = units(said);
    let splits = |at: usize| {
        let high = at.checked_sub(1).and_then(|at| whole.get(at));
        let low = whole.get(at);
        high.is_some_and(|unit| (0xd800..0xdc00).contains(unit))
            && low.is_some_and(|unit| (0xdc00..0xe000).contains(unit))
    };
    let start = hit.saturating_sub(BEFORE);
    let start = start - usize::from(splits(start));
    let end = (hit + long + AFTER).min(whole.len());
    let end = end + usize::from(splits(end));
    let head = if start > 0 { "…" } else { "" };
    let tail = if end < whole.len() { "…" } else { "" };
    let body = one_line(&String::from_utf16_lossy(&whole[start..end]));
    let shown = format!("{head}{body}{tail}");
    let folded = needle.split(is_js_space).filter(|word| !word.is_empty());
    let folded = folded.collect::<Vec<_>>().join(" ");
    let (at, long) = span(&shown, &folded).unwrap_or((usize::from(start > 0), 0));
    (shown, at, long)
}

struct Hit {
    thread: String,
    id: String,
    at: i64,
    role: String,
    kind: String,
    said: String,
    from: Option<String>,
}

fn hits(data: &Path, needle: &str, thread: Option<&str>, limit: usize) -> Result<Vec<Hit>, Error> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let database = Connection::open_with_flags(data.join("messages.db"), flags)?;
    let lower = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    let needle = needle.to_owned();
    // SQLite's own lower() folds ASCII only.
    database.create_scalar_function("holds", 1, lower, move |said| {
        let said = said.get_raw(0).as_str_or_null().ok().flatten();
        Ok(said.is_some_and(|said| said.to_lowercase().contains(&needle)))
    })?;
    let scope = thread.map_or("", |_| "thread_id = ? AND ");
    let query = format!(
        "SELECT thread_id, id, at, role, kind, CASE kind WHEN 'text' THEN text ELSE json_extract(json, '$.tool.name') END,
           json_extract(json, '$.from.name') FROM messages
         WHERE {scope}((kind = 'text' AND holds(text)) OR (kind = 'activity' AND holds(json_extract(json, '$.tool.name'))))
         ORDER BY at DESC LIMIT ?"
    );
    let mut values: Vec<Column> = thread
        .map(|thread| thread.to_owned().into())
        .into_iter()
        .collect();
    values.push((limit as i64).into());
    let mut query = database.prepare(&query)?;
    let rows = query.query_map(params_from_iter(values), |row| {
        Ok(Hit {
            thread: row.get(0)?,
            id: row.get(1)?,
            at: row.get(2)?,
            role: row.get(3)?,
            kind: row.get(4)?,
            said: row.get(5)?,
            from: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

impl Server {
    pub(crate) fn search(
        &self,
        asked: &str,
        thread: Option<&str>,
        limit: usize,
    ) -> Result<Reply, Refused> {
        /// A conversation's owner, for each that the app shows.
        struct Place {
            owner: (&'static str, String),
            name: Value,
            title: Value,
        }
        let mut places: HashMap<String, Place> = HashMap::new();
        {
            let roster = self.roster();
            let bots = roster.bots.iter().map(|bot| ("botId", bot.record()));
            let rooms = roster.rooms.iter().map(|room| ("groupId", room.record()));
            for (kind, record) in bots.chain(rooms) {
                let record = record?;
                let place = |title: &Value| Place {
                    owner: (kind, text(&record, "id").to_owned()),
                    name: record["name"].clone(),
                    title: title.clone(),
                };
                for task in record["tasks"].as_array().into_iter().flatten() {
                    places.insert(text(task, "threadId").to_owned(), place(&task["title"]));
                }
                let own = text(&record, "threadId").to_owned();
                places.entry(own).or_insert_with(|| place(&Value::Null));
            }
        }
        if thread.is_some_and(|thread| !places.contains_key(thread)) {
            return Err(missing("no such conversation"));
        }
        let needle = asked.trim_matches(is_js_space).to_lowercase();
        let found = match needle.is_empty() {
            true => Vec::new(),
            false => hits(&self.data, &needle, thread, limit)?,
        };
        let mut open: HashMap<String, HashSet<String>> = HashMap::new();
        let mut shown = Vec::new();
        for hit in found {
            let Some(place) = places.get(&hit.thread) else {
                continue;
            };
            if !open.contains_key(&hit.thread) {
                let earlier = self.earlier(&hit.thread)?;
                let path = history::open_path(&earlier.messages, earlier.leaf.as_deref());
                let path = path.iter().map(|one| text(one, "id").to_owned());
                open.insert(hit.thread.clone(), path.collect());
            }
            let (snippet, start, long) = snippet(&hit.said, &needle);
            let mut row = json!({
                "threadId": hit.thread, "messageId": hit.id, "at": hit.at, "role": hit.role, "kind": hit.kind,
                "snippet": snippet, "matchStart": start, "matchLength": long,
            });
            if let Some(from) = hit.from.filter(|from| !from.is_empty()) {
                row["from"] = from.into();
            }
            row[place.owner.0] = place.owner.1.as_str().into();
            row["name"] = place.name.clone();
            if !place.title.is_null() {
                row["task"] = place.title.clone();
            }
            row["onActivePath"] = open[&hit.thread].contains(&hit.id).into();
            shown.push(row);
        }
        Ok(reply::json(StatusCode::OK, &json!({ "hits": shown })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hit_is_cut_out_as_the_node_server_cuts_it() {
        let cases: Value = serde_json::from_str(include_str!("search.vectors.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let (said, asked) = (text(case, "text"), text(case, "asked"));
            let (shown, start, long) = snippet(said, &asked.trim().to_lowercase());
            let read = json!({ "snippet": shown, "start": start, "length": long });
            assert_eq!(read, case["hit"], "{asked:?} in {said:?}");
        }
    }
}
