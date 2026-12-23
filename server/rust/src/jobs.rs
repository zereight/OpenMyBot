//! What became of the work a conversation handed to other bots, as the line under a message shows it
//! (server/routes/jobs.ts and server/job-view.ts), and stopping one such piece of work.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hyper::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::board::{awaited, bot_of, ended, thread_of};
use crate::messages::Error;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing, number};
use crate::routines::text;
use crate::sessions::now;

const WAIT_MAX: f64 = 25_000.0;
const SAFE_MAX: f64 = 9_007_199_254_740_991.0;
const LOOK_AGAIN: Duration = Duration::from_secs(1);
const SHOWN: usize = 500;

/// How a reader asks: for the job `version` they know, the answer is held until it changes.
#[derive(Clone)]
pub struct Asked {
    pub thread: String,
    since: u64,
    wait: Duration,
    version: String,
}

impl Asked {
    pub fn read(thread: String, raw: impl Fn(&str) -> Option<String>) -> Result<Self, Refused> {
        let whole = |name: &str, most: f64| match raw(name).filter(|raw| !raw.is_empty()) {
            None => Some(0),
            Some(raw) => number(&raw)
                .filter(|asked| asked.fract() == 0.0 && (0.0..=most).contains(asked))
                .map(|asked| asked as u64),
        };
        let wrong = |why: &str| Refused::Asked(StatusCode::BAD_REQUEST, why.into());
        let since = whole("since", SAFE_MAX);
        let since = since.ok_or(wrong("since must be a server time in milliseconds"))?;
        let wait = whole("wait", WAIT_MAX);
        let wait = wait.ok_or(wrong("wait must be 0 to 25000 milliseconds"))?;
        Ok(Self {
            thread,
            since: if raw("since").is_some() {
                since
            } else {
                now() as u64
            },
            wait: Duration::from_millis(wait),
            version: raw("version").unwrap_or_default(),
        })
    }
}

impl Server {
    /// The work open or ended since then, each piece with all it led to, oldest first.
    fn work_since(&self, thread: &str, since: u64) -> Result<(Vec<String>, Vec<Value>), Error> {
        let (mut starts, mut rows) = (Vec::new(), HashMap::new());
        for start in self.board.given_since(thread, since)? {
            let id = text(&start, "id").to_owned();
            if rows.contains_key(&id) {
                continue;
            }
            starts.push(id);
            let mut left = vec![start];
            while let Some(node) = left.pop() {
                let id = text(&node, "id").to_owned();
                if !rows.contains_key(&id) {
                    left.extend(self.board.children(&id)?);
                    rows.insert(id, node);
                }
            }
        }
        let mut rows: Vec<Value> = rows.into_values().collect();
        rows.sort_by_key(|node| (node["createdAt"].as_u64(), text(node, "id").to_owned()));
        Ok((starts, rows))
    }

    fn job(&self, asked: &Asked) -> Result<Value, Refused> {
        if !self.roster().has_thread(&asked.thread) {
            return Err(missing("no such conversation"));
        }
        let (starts, rows) = self.work_since(&asked.thread, asked.since)?;
        let by_id: HashMap<&str, &Value> =
            rows.iter().map(|node| (text(node, "id"), node)).collect();
        let starts: HashSet<&str> = starts.iter().map(String::as_str).collect();
        let waited_for = |node: &Value| {
            let mut at = node;
            for _ in 0..=rows.len() {
                if starts.contains(text(at, "id")) {
                    return true;
                }
                let parent = by_id
                    .get(text(at, "parentId"))
                    .filter(|parent| !ended(parent));
                match parent.filter(|_| awaited(at)) {
                    Some(parent) => at = parent,
                    None => return false,
                }
            }
            false
        };
        let roster = self.roster();
        let asks = |node: &Value| {
            let bot = roster.bot(bot_of(node));
            node["status"] == "needs_input"
                || node["status"] == "running"
                    && bot.is_some_and(|bot| bot.at_work(thread_of(node)).1)
        };
        let needs: Vec<Value> = rows
            .iter()
            .filter(|node| asks(node) && waited_for(node))
            .map(|node| json!({ "id": node["id"] }))
            .collect();
        let shown = |node: &Value| {
            let id = bot_of(node);
            let name = roster
                .bot(id)
                .map_or_else(|| id.to_owned(), |bot| bot.name());
            let mut shown = json!({
                "id": node["id"], "botId": id, "botName": name, "threadId": thread_of(node),
                "status": node["status"], "reply": node["reply"], "createdAt": node["createdAt"],
            });
            for name in ["parentId", "outcome", "finishedAt"] {
                if !node[name].is_null() {
                    shown[name] = node[name].clone();
                }
            }
            let group = &node["assignee"]["destination"]["groupId"];
            if !group.is_null() {
                shown["groupId"] = group.clone();
            }
            shown
        };
        let (first, rest): (Vec<&Value>, Vec<&Value>) = rows[rows.len().saturating_sub(SHOWN)..]
            .iter()
            .partition(|node| starts.contains(text(node, "id")));
        let nodes: Vec<Value> = first.into_iter().chain(rest).map(shown).collect();
        let version = Sha256::digest(json!([nodes, needs]).to_string());
        let version = URL_SAFE_NO_PAD.encode(&version[..12]);
        Ok(
            json!({ "threadId": asked.thread, "since": asked.since, "version": version, "nodes": nodes, "needsInput": needs }),
        )
    }

    pub(crate) async fn held_job(self: Arc<Self>, asked: Asked) -> Result<Reply, Refused> {
        let over = Instant::now() + asked.wait;
        loop {
            let (server, wanted) = (self.clone(), asked.clone());
            let job = tokio::task::spawn_blocking(move || server.job(&wanted)).await;
            let job = job.expect("a reading task neither panics nor is cancelled")?;
            if job["version"] != *asked.version || Instant::now() >= over || self.turns.closing() {
                return Ok(reply::json(StatusCode::OK, &job));
            }
            tokio::time::sleep_until(over.min(Instant::now() + LOOK_AGAIN)).await;
        }
    }

    /// The owner stops one piece of work the conversation handed on. The bot that gave it hears so and goes on.
    pub(crate) fn stop_handoff(self: &Arc<Self>, thread: &str, id: &str) -> Result<Reply, Refused> {
        let none = || missing("no such hand-off in this conversation");
        let node = self.board.get(id)?.ok_or_else(none)?;
        let mut above = self.board.lineage(&node)?.into_iter().skip(1);
        let in_room = !node["assignee"]["destination"]["groupId"].is_null();
        if in_room || thread_of(&node) == thread || !above.any(|one| thread_of(&one) == thread) {
            return Err(none());
        }
        let outcome = if ended(&node) {
            "already-ended"
        } else {
            self.stop_work(&node)?;
            "stopped"
        };
        Ok(reply::json(
            StatusCode::OK,
            &json!({ "ok": true, "outcome": outcome }),
        ))
    }
}
