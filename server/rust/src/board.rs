//! Work bots hand each other, kept in the Node server's runtime.db (server/runtime/store.ts), so that either server
//! goes on with what the other left. A row is its whole record in one JSON column, beside the columns it is found by.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::engine::uuid;
use crate::messages::Error;
use crate::routines::text;
use crate::sessions::now;
use crate::stored;

const SCHEMA: &str = "
  PRAGMA busy_timeout = 5000;
  PRAGMA journal_mode = WAL;
  PRAGMA synchronous = NORMAL;
  CREATE TABLE IF NOT EXISTS assignments (
    id TEXT PRIMARY KEY, root_id TEXT NOT NULL, parent_id TEXT, status TEXT NOT NULL, requester_thread_id TEXT,
    requester_run_id TEXT, assignee_bot_id TEXT NOT NULL, assignee_thread_id TEXT NOT NULL,
    created_at INTEGER NOT NULL, finished_at INTEGER, json TEXT NOT NULL
  );
  CREATE INDEX IF NOT EXISTS assignments_root ON assignments(root_id);
  CREATE INDEX IF NOT EXISTS assignments_parent ON assignments(parent_id);
  CREATE INDEX IF NOT EXISTS assignments_status ON assignments(status);
  CREATE INDEX IF NOT EXISTS assignments_requester_thread ON assignments(requester_thread_id);
  CREATE INDEX IF NOT EXISTS assignments_requester_run ON assignments(requester_run_id);
  CREATE INDEX IF NOT EXISTS assignments_assignee ON assignments(assignee_bot_id, assignee_thread_id);
  CREATE INDEX IF NOT EXISTS assignments_assignee_thread ON assignments(assignee_thread_id, created_at);
  CREATE INDEX IF NOT EXISTS assignments_live ON assignments(created_at) WHERE status NOT IN ('completed', 'failed', 'cancelled');
  CREATE TABLE IF NOT EXISTS assignment_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT, assignment_id TEXT NOT NULL, at INTEGER NOT NULL, kind TEXT NOT NULL, detail TEXT
  );
  CREATE INDEX IF NOT EXISTS assignment_events_assignment ON assignment_events(assignment_id, id);
  CREATE TABLE IF NOT EXISTS inbox (
    id TEXT PRIMARY KEY, owner_bot_id TEXT, owner_thread_id TEXT, owner_run_id TEXT, assignment_id TEXT NOT NULL,
    kind TEXT NOT NULL, created_at INTEGER NOT NULL, delivered_at INTEGER
  );
  CREATE INDEX IF NOT EXISTS inbox_thread ON inbox(owner_thread_id, delivered_at);
  CREATE INDEX IF NOT EXISTS inbox_run ON inbox(owner_run_id, delivered_at);
  CREATE INDEX IF NOT EXISTS inbox_assignment ON inbox(assignment_id);
";
const LIVE: &str = "status NOT IN ('completed', 'failed', 'cancelled')";

pub struct Board(Option<Mutex<Connection>>);

pub fn ended(node: &Value) -> bool {
    ["completed", "failed", "cancelled"].contains(&text(node, "status"))
}

/// Work whose answer the bot that gave it goes on with.
pub fn awaited(node: &Value) -> bool {
    node["reply"] != "none"
}

pub fn thread_of(node: &Value) -> &str {
    text(&node["assignee"]["destination"], "threadId")
}

pub fn bot_of(node: &Value) -> &str {
    text(&node["assignee"], "botId")
}

fn time() -> u64 {
    now() as u64
}

impl Board {
    pub fn open(data: &Path, owned: bool) -> Result<Self, String> {
        if !owned {
            return Ok(Self(None));
        }
        let path = data.join("runtime.db");
        let opened = Connection::open(&path).and_then(|database| {
            database.execute_batch(SCHEMA)?;
            Ok(database)
        });
        let database = opened.map_err(|error| format!("{}: {error}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self(Some(Mutex::new(database))))
    }

    fn database(&self) -> Result<MutexGuard<'_, Connection>, Error> {
        let database = self.0.as_ref().ok_or(Error::NotOwned)?;
        Ok(database.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn rows(&self, query: &str, value: Option<&str>) -> Result<Vec<Value>, Error> {
        if self.0.is_none() {
            return Ok(Vec::new());
        }
        let database = self.database()?;
        let mut query = database.prepare_cached(query)?;
        let rows = query.query_map(rusqlite::params_from_iter(value), |row| row.get(0))?;
        let rows = rows.collect::<Result<Vec<String>, _>>()?;
        let read = rows.iter().map(|row| Ok(stored::lossy(row)?));
        read.collect()
    }

    pub fn get(&self, id: &str) -> Result<Option<Value>, Error> {
        let row = self.rows("SELECT json FROM assignments WHERE id = ?", Some(id))?;
        Ok(row.into_iter().next())
    }

    pub fn children(&self, id: &str) -> Result<Vec<Value>, Error> {
        let query = "SELECT json FROM assignments WHERE parent_id = ? ORDER BY created_at, rowid";
        self.rows(query, Some(id))
    }

    /// What the conversation began or was given, and had not ended by `since`, oldest first.
    pub fn given_since(&self, thread: &str, since: u64) -> Result<Vec<Value>, Error> {
        let query = format!(
            "SELECT json FROM assignments WHERE assignee_thread_id = ? AND (finished_at IS NULL OR finished_at >= {since}) ORDER BY created_at, rowid"
        );
        self.rows(&query, Some(thread))
    }

    /// Everything not ended, oldest first.
    pub fn live(&self) -> Result<Vec<Value>, Error> {
        let query = format!("SELECT json FROM assignments WHERE {LIVE} ORDER BY created_at, rowid");
        self.rows(&query, None)
    }

    pub fn live_in(&self, thread: &str) -> Result<Vec<Value>, Error> {
        let query = format!(
            "SELECT json FROM assignments WHERE assignee_thread_id = ? AND {LIVE} ORDER BY created_at, rowid"
        );
        self.rows(&query, Some(thread))
    }

    /// How many hand-offs one request has led to.
    pub fn size(&self, root: &str) -> Result<usize, Error> {
        let database = self.database()?;
        let count = "SELECT count(*) FROM assignments WHERE root_id = ?";
        Ok(database.query_row(count, [root], |row| row.get(0))?)
    }

    /// The hand-off this work is under, its own request last.
    pub fn lineage(&self, node: &Value) -> Result<Vec<Value>, Error> {
        let mut path = vec![node.clone()];
        while let Some(parent) = path.last().and_then(|node| node["parentId"].as_str()) {
            let Some(parent) = self.get(parent)? else {
                break;
            };
            if path.iter().any(|known| known["id"] == parent["id"]) {
                break;
            }
            path.push(parent);
        }
        Ok(path)
    }

    /// Writes the record and what happened to it.
    pub fn put(&self, node: &Value, events: &[(&str, &str)]) -> Result<(), Error> {
        let mut database = self.database()?;
        let change = database.transaction()?;
        let id = text(node, "id");
        let known = change.query_row("SELECT 1 FROM assignments WHERE id = ?", [id], |_| Ok(()));
        let new = known.optional()?.is_none();
        let query = if new {
            "INSERT INTO assignments (root_id, parent_id, status, requester_thread_id, requester_run_id, assignee_bot_id,
               assignee_thread_id, created_at, finished_at, json, id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        } else {
            "UPDATE assignments SET root_id = ?, parent_id = ?, status = ?, requester_thread_id = ?, requester_run_id = ?,
               assignee_bot_id = ?, assignee_thread_id = ?, created_at = ?, finished_at = ?, json = ? WHERE id = ?"
        };
        change.execute(
            query,
            params![
                text(node, "rootId"),
                node["parentId"].as_str(),
                text(node, "status"),
                node["requester"]["threadId"].as_str(),
                node["requester"]["runId"].as_str(),
                bot_of(node),
                thread_of(node),
                node["createdAt"].as_i64(),
                node["finishedAt"].as_i64(),
                serde_json::to_string(node)?,
                id,
            ],
        )?;
        for (kind, detail) in events {
            change.execute(
                "INSERT INTO assignment_events (assignment_id, at, kind, detail) VALUES (?, ?, ?, ?)",
                params![id, time() as i64, kind, detail],
            )?;
        }
        Ok(change.commit()?)
    }

    /// The result waits for the bot that gave the work.
    pub fn owe(&self, node: &Value) -> Result<(), Error> {
        let database = self.database()?;
        let owner = &node["requester"];
        database.execute(
            "INSERT INTO inbox (id, owner_bot_id, owner_thread_id, owner_run_id, assignment_id, kind, created_at, delivered_at)
             VALUES (?, ?, ?, ?, ?, 'settled', ?, NULL)",
            params![uuid(), owner["botId"].as_str(), owner["threadId"].as_str(), owner["runId"].as_str(), text(node, "id"), time() as i64],
        )?;
        Ok(())
    }

    pub fn delivered(&self, parent: &str) -> Result<(), Error> {
        let database = self.database()?;
        database.execute(
            "UPDATE inbox SET delivered_at = ? WHERE delivered_at IS NULL
             AND assignment_id IN (SELECT id FROM assignments WHERE parent_id = ?)",
            params![time() as i64, parent],
        )?;
        Ok(())
    }
}

/// The record of a turn that hands work on, as its request's own (`begin` in server/runtime/runtime.ts).
pub fn root(
    id: &str,
    bot: &str,
    thread: &str,
    brief: &str,
    origin: Value,
    run: Option<&str>,
) -> Value {
    let at = time();
    let kind = if run.is_some() {
        "routine_run"
    } else {
        "person"
    };
    let mut node = json!({
        "id": id,
        "rootId": id,
        "depth": 0,
        "origin": origin,
        "requester": { "kind": kind, "botId": bot, "threadId": thread },
        "assignee": { "botId": bot, "destination": { "kind": "standing_thread", "threadId": thread } },
        "mode": "work",
        "reply": "resume",
        "brief": omb_gate::json::cut_at(brief, 12_000),
        "status": "running",
        "level": "full",
        "levelSource": "own",
        "executions": 1,
        "restarts": 0,
        "createdAt": at,
        "startedAt": at,
        "lastActivityAt": at,
        "result": "",
        "rework": false,
        "budgets": { "since": at, "requests": 0, "executions": 1, "wakes": 0, "total": 1 },
        "version": 1,
    });
    if let Some(run) = run {
        node["requester"]["runId"] = run.into();
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_found_by_who_gave_it_and_where_it_runs() {
        let data = std::env::temp_dir().join(format!("omb-board-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let board = Board::open(&data, true).unwrap();
        let origin = json!({ "kind": "person", "source": "chat" });
        let request = root("r", "ann", "t1", "do it", origin, None);
        board
            .put(&request, &[("enqueued", "queued: root")])
            .unwrap();
        let mut piece = request.clone();
        for (name, value) in [
            ("id", json!("c")),
            ("parentId", json!("r")),
            ("status", json!("queued")),
        ] {
            piece[name] = value;
        }
        piece["assignee"]["destination"]["threadId"] = "t2".into();
        board.put(&piece, &[]).unwrap();
        assert_eq!(board.children("r").unwrap(), [piece.clone()]);
        assert_eq!(board.live_in("t2").unwrap().len(), 1);
        assert_eq!(board.lineage(&piece).unwrap()[1]["id"], "r");
        assert_eq!(board.size("r").unwrap(), 2);
        piece["status"] = "completed".into();
        board
            .put(&piece, &[("settled", "completed: done")])
            .unwrap();
        assert_eq!(board.live().unwrap(), [request]);
        assert!(
            Board::open(&data, false)
                .unwrap()
                .live()
                .unwrap()
                .is_empty()
        );
        std::fs::remove_dir_all(data).unwrap();
    }
}
