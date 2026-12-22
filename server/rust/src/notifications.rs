use rusqlite::Connection;
use serde::Serialize;

use crate::messages::Error;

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
