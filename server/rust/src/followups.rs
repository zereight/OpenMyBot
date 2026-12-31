//! Messages that wait for the running answer (server/steer-queue.ts), kept in `chat_followups` until their turn starts,
//! and what counts as typing Stop (`isStopCommand` in server/room-holds.ts).

use std::sync::LazyLock;

use regress::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::messages::Error;
use crate::stored;

/// What the owner's own line may carry. A line with anything else, such as a teammate's, waits for a Node server.
const OWN: [&str; 16] = [
    "fromApp",
    "pointed",
    "messageId",
    "text",
    "prompt",
    "lead",
    "replyToId",
    "sendId",
    "reason",
    "blockedBy",
    "trigger",
    "queuedAt",
    "first",
    "aheadOfOthers",
    "mentions",
    "unattended",
];

pub struct Waiting {
    pub id: String,
    pub bot: String,
    pub thread: String,
    said: Value,
}

impl Waiting {
    pub fn is_owners(&self) -> bool {
        self.said.as_object().is_some_and(|said| {
            said.keys().all(|key| OWN.contains(&key.as_str()))
                && said.get("unattended") != Some(&true.into())
        })
    }

    pub fn text(&self) -> &str {
        self.said["text"].as_str().unwrap_or_default()
    }

    /// With the message it answers quoted before it.
    pub fn words(&self) -> &str {
        self.said["prompt"].as_str().unwrap_or(self.text())
    }

    /// The start of `words` that goes before them whatever a command in the message is read as.
    pub fn lead(&self) -> &str {
        let lead = self.said["lead"].as_str().unwrap_or_default();
        if self.words().starts_with(lead) {
            lead
        } else {
            ""
        }
    }

    pub fn answers(&self) -> Option<&Value> {
        self.said.get("replyToId")
    }

    /// The bots picked from the @ list.
    pub fn mentions(&self) -> Option<&Value> {
        self.said.get("mentions")
    }

    /// What its line carries besides its words, as `About::row` does.
    pub fn row(&self) -> Map<String, Value> {
        let kept = ["fromApp", "pointed"].into_iter();
        let kept = kept.filter_map(|name| Some((name.to_owned(), self.said.get(name)?.clone())));
        kept.collect()
    }

    pub fn send_id(&self) -> Option<&str> {
        self.said["sendId"].as_str()
    }

    /// It waits because Pi takes no picture into a running answer.
    pub fn is_blocked(&self) -> bool {
        self.said["blockedBy"] == "images"
    }

    pub fn has_picture(&self) -> bool {
        has_picture(self.text())
    }

    fn shown(&self) -> Value {
        let mut shown = json!({ "queueId": self.id, "text": self.text() });
        if let Some(reason) = self.said["reason"].as_str() {
            shown["reason"] = reason.into();
        }
        shown
    }
}

pub fn has_picture(text: &str) -> bool {
    let mut tags = text.split("<attached-image").skip(1);
    tags.any(|rest| rest.starts_with(char::is_whitespace))
}

/// Every message that waits in a bot's conversation, the first sent first.
pub fn waiting(database: &Connection) -> Result<Vec<Waiting>, Error> {
    let mut rows = database.prepare_cached(
        "SELECT id, owner_id, thread_id, payload FROM chat_followups WHERE kind = 'bot' AND status = 'pending' ORDER BY rowid",
    )?;
    let mut rows = rows.query([])?;
    let mut waiting = Vec::new();
    while let Some(row) = rows.next()? {
        waiting.push(Waiting {
            id: row.get(0)?,
            bot: row.get(1)?,
            thread: row.get(2)?,
            said: stored::lossy(&row.get::<_, String>(3)?)?,
        });
    }
    Ok(waiting)
}

/// The waiting messages as a client shows them, by conversation (`queuedSteerSnapshot`).
pub fn shown(waiting: &[Waiting]) -> Value {
    let mut queues: Map<String, Value> = Map::new();
    for one in waiting.iter().filter(|one| one.said.get("rowId").is_none()) {
        let queue = queues
            .entry(one.thread.clone())
            .or_insert_with(|| json!([]));
        queue
            .as_array_mut()
            .expect("it was made a list")
            .push(one.shown());
    }
    queues.into()
}

pub fn add(database: &Connection, bot: &str, thread: &str, said: &Value) -> Result<(), Error> {
    database.execute(
        "INSERT INTO chat_followups(id, kind, owner_id, thread_id, send_id, status, payload) VALUES (?, 'bot', ?, ?, ?, 'pending', ?)",
        params![said["messageId"].as_str(), bot, thread, said["sendId"].as_str(), said.to_string()],
    )?;
    Ok(())
}

/// Takes the message off the queue as it becomes a line of the conversation.
pub fn take(database: &Connection, id: &str) -> Result<(), Error> {
    database.execute("DELETE FROM chat_followups WHERE id = ?", [id])?;
    Ok(())
}

/// Its id stays known, so the same send tried again does not bring it back. False where it does not wait.
pub fn cancel(database: &Connection, bot: &str, thread: &str, id: &str) -> Result<bool, Error> {
    let cancelled = database.execute(
        r#"UPDATE chat_followups SET status = 'cancelled', payload = '{"text":""}'
           WHERE id = ? AND kind = 'bot' AND owner_id = ? AND thread_id = ? AND status = 'pending'"#,
        [id, bot, thread],
    )?;
    Ok(cancelled > 0)
}

pub fn was_cancelled(
    database: &Connection,
    bot: &str,
    thread: &str,
    send: &str,
) -> Result<bool, Error> {
    let found = database
        .query_row(
            "SELECT 1 FROM chat_followups WHERE kind = 'bot' AND owner_id = ? AND thread_id = ? AND send_id = ? AND status = 'cancelled'",
            [bot, thread, send],
            |_| Ok(()),
        )
        .optional()?;
    Ok(found.is_some())
}

const STOP: [&str; 21] = [
    "stop",
    "halt",
    "cancel",
    "abort",
    "stopp",
    "stoppen",
    "detener",
    "arrêter",
    "रोकें",
    "interrompi",
    "ferma",
    "停止",
    "중지",
    "멈추기",
    "zatrzymaj",
    "parar",
    "стоп",
    "остановить",
    "durdur",
    "зупинити",
    "dừng",
];
const FILLERS: [&str; 33] = [
    "now",
    "please",
    "right",
    "immediately",
    "asap",
    "it",
    "that",
    "this",
    "everything",
    "all",
    "alles",
    "bitte",
    "sofort",
    "jetzt",
    "todo",
    "ahora",
    "tout",
    "maintenant",
    "tutto",
    "ora",
    "subito",
    "tudo",
    "agora",
    "wszystko",
    "teraz",
    "всё",
    "все",
    "сейчас",
    "пожалуйста",
    "зараз",
    "hepsini",
    "şimdi",
    "lütfen",
];
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::with_flags(r"[\p{L}\p{M}\p{N}_\-]+", "u").expect("a fixed pattern compiles")
});

/// Whether the message is made of stop words alone. One with a tag, a quote or code in it is a message.
pub fn is_stop(text: &str) -> bool {
    let line = text.nfc().collect::<String>().to_lowercase();
    if line.contains(['@', '`', '"', '“', '”', '~', '>']) {
        return false;
    }
    let words: Vec<&str> = WORD
        .find_iter(&line)
        .map(|found| &line[found.range()])
        .collect();
    words.iter().any(|word| STOP.contains(word))
        && words
            .iter()
            .all(|word| STOP.contains(word) || FILLERS.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stop_words_alone_stop() {
        for text in [
            "stop",
            "Stop now, please!",
            "중지",
            " 停止 ",
            "arrêter",
            "stop it",
        ] {
            assert!(is_stop(text), "{text}");
        }
        for text in [
            "",
            "now",
            "stop the build",
            "멈추기 버튼 고쳐줘",
            "\"stop\"",
            "stop @Ada",
            "don't stop",
        ] {
            assert!(!is_stop(text), "{text}");
        }
    }

    #[test]
    fn a_picture_is_known_by_its_tag() {
        assert!(has_picture("look\n<attached-image path=\"/a.png\" />"));
        for text in [
            "look",
            "<attached-file path=\"/a.png\" />",
            "<attached-images>",
        ] {
            assert!(!has_picture(text), "{text}");
        }
    }

    #[test]
    fn a_teammates_waiting_line_is_not_taken_for_the_owners() {
        let of = |said: Value| Waiting {
            id: "q".into(),
            bot: "b".into(),
            thread: "t".into(),
            said,
        };
        assert!(of(json!({ "text": "hi", "sendId": "s", "first": true })).is_owners());
        for said in [
            json!({ "text": "hi", "peerAsk": { "name": "Ada" } }),
            json!({ "text": "hi", "unattended": true }),
            json!({ "text": "hi", "somethingNew": 1 }),
        ] {
            assert!(!of(said).is_owners());
        }
        let commented =
            of(json!({ "text": "hi", "prompt": "Comments.\n\nhi", "lead": "Comments.\n\n" }));
        assert!(commented.is_owners());
        assert_eq!(commented.lead(), "Comments.\n\n");
    }
}
