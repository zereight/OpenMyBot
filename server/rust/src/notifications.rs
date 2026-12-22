use rusqlite::Connection;
use serde::Serialize;

use crate::messages::Error;

const KEPT: usize = 500;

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
