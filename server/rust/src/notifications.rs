//! What the owner is told outside a conversation (server/notify.ts), and the feed that keeps it.

use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space, utf16_len};
use regress::{Match, Regex};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::engine;
use crate::lines;
use crate::messages::Error;
use crate::roster::Bot;
use crate::routes::Server;
use crate::sessions::now;

const KEPT: usize = 500;
/// The rows of the feed; one past it is no longer listed, so nothing marks or clears it.
const FEED: &str = "SELECT id FROM notification_log ORDER BY at DESC, rowid DESC LIMIT 500";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    id: String,
    at: i64,
    kind: String,
    bot_id: String,
    bot_name: String,
    thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<String>,
    title: String,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    for_person: Option<String>,
    read: bool,
}

/// What there is to tell.
#[derive(Clone, Copy, PartialEq)]
pub enum News {
    Done,
    Failed,
    Question,
    RoutineFailed,
    Wait,
}

impl News {
    /// The kind clients know, and the line its title is.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Done => ("done", "server.notify.done"),
            Self::Failed => ("incident", "server.notify.incident"),
            Self::Question => ("question", "server.notify.question"),
            Self::RoutineFailed => ("routine-failed", "server.notify.routineFailed"),
            Self::Wait => ("wait", "server.notify.wait"),
        }
    }
}

const LINE_MAX: usize = 140;
/// Enough of a long answer to fill the line, however much of it is links and marks.
const READ_MAX: usize = 4_000;

fn swap(text: &str, pattern: &Regex, with: impl Fn(&Match) -> String) -> String {
    let (mut out, mut from) = (String::with_capacity(text.len()), 0);
    for found in pattern.find_iter(text) {
        out.push_str(&text[from..found.start()]);
        out.push_str(&with(&found));
        from = found.end();
    }
    out + &text[from..]
}

/// Markdown as the one plain line a banner can show (shared/plain-preview.ts).
fn plain(text: &str) -> String {
    static PATTERNS: LazyLock<Vec<(Regex, &str)>> =
        LazyLock::new(|| {
            [
            (r"!?\[([^\]]*)\]\((?:[^()]|\([^)]*\))*\)", "", "$1"),
            (r"!?\[([^\]]+)\]\[[^\]]*\]", "", "$1"),
            (r"^[ \t]{0,3}\[[^\]]+\]:[ \t]+\S+.*$", "m", ""),
            (r"<((?:https?|mailto):[^>\s]+)>", "i", "$1"),
            (r"<br\s*\/?>", "i", " "),
            (
                r"<\/?(?:b|strong|i|em|u|s|del|ins|mark|code|kbd|sub|sup|small|span|p|div)\b[^>]*>",
                "i",
                "",
            ),
            (r"^[ \t]{0,3}#{1,6}(?:[ \t]+|$)", "m", ""),
            (r"^[ \t]*(?:>[ \t]?)+", "m", ""),
            (r"^[ \t]{0,3}(?:[-*_][ \t]*){3,}$", "m", ""),
            (r"^[ \t]{0,3}(?:=+|-+)[ \t]*$", "m", ""),
            (r"^[ \t]*(?:[-*+]|\d{1,9}[.)])[ \t]+(?:\[[ xX]\][ \t]+)?", "m", ""),
            (
                r"^[ \t]*\|?[ \t]*:?-{3,}:?[ \t]*(?:\|[ \t]*:?-{3,}:?[ \t]*)*\|?[ \t]*$",
                "m",
                "",
            ),
            (r"^[ \t]*\|(.*)\|[ \t]*$", "m", "|"),
            (r"(\*{1,3})(?=\S)([\s\S]*?\S)\1", "u", "$2"),
            (r"(_{1,3})(?=\S)([\s\S]*?\S)\1(?![\p{L}\p{N}])", "u", "_"),
            (r"~~(?=\S)([\s\S]*?\S)~~", "", "$1"),
            (r"\*\*+|`{3,}|~~", "", ""),
        ]
        .map(|(pattern, flags, with)| {
            let pattern = Regex::with_flags(pattern, flags).expect("a fixed pattern compiles");
            (pattern, with)
        })
        .into()
        });
    static KEPT: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r"\\([\\`*_{}[\]()#+\-.!|>~])|(`+)(?!`)([\s\S]*?[^`])\2(?!`)";
        Regex::new(pattern).expect("a fixed pattern compiles")
    });
    static PARKED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("\u{e000}(\\d+)\u{e001}").expect("a fixed pattern compiles"));
    let kept = std::cell::RefCell::new(Vec::new());
    let mut out = text
        .replace(['\u{e000}', '\u{e001}'], "")
        .replace("\r\n", "\n");
    out = swap(&out, &KEPT, |found| {
        let of = found
            .group(1)
            .or(found.group(3))
            .expect("one of them is there");
        let mut kept = kept.borrow_mut();
        kept.push(out[of].to_owned());
        format!("\u{e000}{}\u{e001}", kept.len() - 1)
    });
    for (pattern, with) in &*PATTERNS {
        out = swap(&out, pattern, |found| {
            let group = |at| found.group(at).map_or("", |of| &out[of]);
            match *with {
                "$1" => group(1).to_owned(),
                "$2" => group(2).to_owned(),
                "_" => {
                    let before = out[..found.start()].chars().next_back();
                    let inside = before.is_some_and(char::is_alphanumeric);
                    if inside {
                        &out[found.range()]
                    } else {
                        group(2)
                    }
                    .to_owned()
                }
                "|" => {
                    let cells = group(1).split('|').map(str::trim);
                    let cells: Vec<&str> = cells.filter(|cell| !cell.is_empty()).collect();
                    cells.join(" ")
                }
                other => other.to_owned(),
            }
        });
    }
    let out = swap(&out, &PARKED, |found| {
        let at = found.group(1).and_then(|of| out[of].parse::<usize>().ok());
        at.and_then(|at| kept.borrow().get(at).cloned())
            .unwrap_or_default()
    });
    let words = out.split(is_js_space).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

pub fn summary(text: &str) -> String {
    static FENCED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"```[\s\S]*?```").expect("a fixed pattern compiles"));
    let text = swap(text, &FENCED, |_| " ".to_owned());
    let line = plain(cut_at(&text, READ_MAX));
    if utf16_len(&line) <= LINE_MAX {
        return line;
    }
    format!("{}…", cut_at(&line, LINE_MAX - 1).trim_end())
}

impl Server {
    /// Tells every open window once, and keeps it in the feed. A bot the owner muted tells nothing. `more` is for the
    /// windows alone.
    pub(crate) fn notify(
        &self,
        news: News,
        bot: &Bot,
        thread: &str,
        detail: &str,
        more: &[(&str, Value)],
    ) -> Result<(), Error> {
        let record = bot.record()?;
        let body = summary(detail);
        if record["notifications"] == false || (news == News::Done && body.is_empty()) {
            return Ok(());
        }
        let (kind, title) = news.words();
        let name = bot.name();
        let title = lines::line(&lines::language(&self.data), title, &[("who", &name)]);
        let (id, at) = (engine::uuid(), now() as u64);
        let avatar = record["avatarUrl"].as_str().filter(|url| !url.is_empty());
        let mut told = json!({
            "kind": kind,
            "botId": bot.id(),
            "botName": name,
            "threadId": thread,
            "title": title,
            "body": body,
        });
        if let Some(avatar) = avatar {
            told["avatarUrl"] = avatar.into();
        }
        for (name, value) in more {
            told[*name] = value.clone();
        }
        for (key, value) in [
            ("id", Value::from(id.as_str())),
            ("at", at.into()),
            ("read", false.into()),
        ] {
            told[key] = value;
        }
        self.messages.write(|database| {
            database.execute(
                "INSERT INTO notification_log(id, at, kind, bot_id, bot_name, thread_id, title, body, avatar_url, read)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0)",
                params![id, at, kind, bot.id(), name, thread, title, body, avatar],
            )?;
            Ok(())
        })?;
        self.events
            .tell(&json!({ "kind": "notify", "notification": told }));
        Ok(())
    }
}

/// The feed as its owner sees it, newest first.
pub fn recent(database: &Connection) -> Result<Vec<Notification>, Error> {
    let mut query = database.prepare_cached(
        "SELECT id, at, kind, bot_id, bot_name, thread_id, group_id, title, body, avatar_url, for_person, read
         FROM notification_log ORDER BY at DESC, rowid DESC LIMIT ?",
    )?;
    let rows = query.query_map([KEPT], |row| {
        let given = |at| {
            let text = row.get::<_, Option<String>>(at);
            text.map(|text| text.filter(|text| !text.is_empty()))
        };
        Ok(Notification {
            id: row.get(0)?,
            at: row.get(1)?,
            kind: row.get(2)?,
            bot_id: row.get(3)?,
            bot_name: row.get(4)?,
            thread_id: row.get(5)?,
            group_id: given(6)?,
            title: row.get(7)?,
            body: row.get(8)?,
            avatar_url: given(9)?,
            for_person: given(10)?,
            read: row.get::<_, i64>(11)? != 0,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn read_all(database: &Connection) -> Result<(), Error> {
    let query = format!("UPDATE notification_log SET read = 1 WHERE read = 0 AND id IN ({FEED})");
    database.execute(&query, [])?;
    Ok(())
}

/// Clears what came before `before`, or everything.
pub fn clear(database: &Connection, before: Option<f64>) -> Result<(), Error> {
    let query =
        format!("DELETE FROM notification_log WHERE id IN ({FEED}) AND at < coalesce(?, 9e999)");
    database.execute(&query, [before])?;
    Ok(())
}

/// False when the feed has no such notification.
pub fn read(database: &Connection, id: &str) -> Result<bool, Error> {
    let query =
        format!("UPDATE notification_log SET read = max(read, 1) WHERE id = ? AND id IN ({FEED})");
    Ok(database.execute(&query, [id])? > 0)
}

/// Marks what the feed says of a conversation as read, and names it, newest first.
pub fn read_thread(database: &Connection, thread: &str) -> Result<Vec<String>, Error> {
    let query = format!(
        "SELECT id FROM notification_log WHERE thread_id = ? AND read = 0 AND id IN ({FEED}) ORDER BY at DESC, rowid DESC"
    );
    let ids = database
        .prepare_cached(&query)?
        .query_map([thread], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    for id in &ids {
        read(database, id)?;
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_banner_reads_as_the_node_server_writes_it() {
        let vectors: Value = serde_json::from_str(include_str!("notices.vectors.json")).unwrap();
        for case in vectors.as_array().unwrap() {
            assert_eq!(
                summary(case["text"].as_str().unwrap()),
                case["line"],
                "{case}"
            );
        }
    }
}
