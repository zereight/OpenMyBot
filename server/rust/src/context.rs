//! What a conversation's next turn goes on from, changed by the owner: Start fresh, and Compact, which Pi does itself on
//! its own session (server/fresh-start.ts and `POST /api/bots/:id/compact`).

use std::sync::{Arc, PoisonError};

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::admission::{self, Plan};
use crate::engine;
use crate::messages::Error;
use crate::reply::{self, Reply};
use crate::roster::Ended;
use crate::routes::{Refused, Server, missing};
use crate::sessions::now;
use crate::turns::row;

impl Server {
    /// The next turn knows nothing of what was said before; the conversation keeps it all.
    pub(crate) fn start_fresh(&self, bot: &str, thread: &str) -> Result<Reply, Refused> {
        let gate = self.turns.gate(thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        if roster.bot(bot).and_then(|bot| bot.has(thread)).is_none() {
            return Err(missing("no such task"));
        }
        if self.turns.is_running(thread) {
            let why = "the thread is working — stop it before starting fresh";
            let body = json!({ "error": why, "errorKey": "serverError.chat.busyFresh" });
            return Err(Refused::Told(StatusCode::CONFLICT, body));
        }
        roster.start_fresh(&self.data, bot, thread)?;
        let earlier = self.earlier(thread)?;
        let newest = earlier.leaf.as_deref();
        let newest = earlier
            .messages
            .iter()
            .find(|one| one["id"].as_str() == newest);
        let mut message = Value::Null;
        if let Some(newest) = newest.filter(|one| one["compaction"]["fresh"] != true) {
            let mut divider = row("bot", "compaction", None);
            let compaction = json!({
                "summary": "", "firstKeptId": "", "foldedThroughId": newest["id"], "tokensBefore": 0,
                "by": "person", "fresh": true,
            });
            divider.insert("compaction".into(), compaction);
            message = json!(self.tell_line(thread, divider, None)?);
        }
        self.tell_thread(roster.bot(bot).expect("a change keeps the bot"), thread)?;
        let body = json!({ "ok": true, "message": message, "threadId": thread });
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// The standing words a new conversation of the bot starts with.
    pub(crate) fn prompt_told(&self, id: &str) -> Result<Reply, Refused> {
        let (record, team) = {
            let roster = self.roster();
            let bot = roster.bot(id).ok_or_else(|| missing("no such bot"))?;
            (bot.record()?, self.teammates(&roster, id))
        };
        let thread = record["threadId"].as_str().unwrap_or_default();
        let extension = self.pi_extension.as_deref();
        let plan = admission::plan(&self.data, extension, &record, thread, &[], None)
            .map_err(|why| Refused::Asked(StatusCode::NOT_IMPLEMENTED, why))?;
        let sections = [
            ("prompt", "Prompt", plan.launch.system),
            ("team", "Team", team),
        ];
        let sections = sections.into_iter().filter(|(.., text)| !text.is_empty());
        let sections: Vec<Value> = sections
            .map(|(id, label, text)| json!({ "id": id, "label": label, "bytes": text.len(), "text": text }))
            .collect();
        let bytes: u64 = sections
            .iter()
            .filter_map(|section| section["bytes"].as_u64())
            .sum();
        let note = "Preview from current bot settings, not the exact prompt of a running task. Token count is an estimate.";
        let body = json!({ "sections": sections, "totalBytes": bytes, "approxTokens": bytes.div_ceil(4), "note": note });
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// Pi sums up its session, which works like a turn: messages wait for it and Stop ends it.
    pub(crate) fn compact(self: &Arc<Self>, bot: &str, thread: &str) -> Result<Reply, Refused> {
        let gate = self.turns.gate(thread);
        let _alone = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roster = self.held_roster();
        let record = roster
            .bot(bot)
            .filter(|bot| bot.has(thread).is_some())
            .ok_or_else(|| missing("no such task"))?
            .record()?;
        let refused = |status, why: String| Refused::Asked(status, why);
        if self.turns.is_running(thread) {
            let why = "the thread is working — stop it before compacting";
            return Err(refused(StatusCode::CONFLICT, why.into()));
        }
        let earlier = self.earlier(thread)?;
        let plan = admission::plan(
            &self.data,
            self.pi_extension.as_deref(),
            &record,
            thread,
            &earlier.messages,
            earlier.leaf.as_deref(),
        )
        .map_err(|why| refused(StatusCode::NOT_IMPLEMENTED, why))?;
        if plan.launch.resume.is_none() {
            let why = "There is nothing to compact yet: the next message starts Pi with a short form of this conversation.";
            return Err(refused(StatusCode::CONFLICT, why.into()));
        }
        self.turns.works_on(thread, bot, &plan.instance);
        roster.work(bot, thread, true);
        self.tell_thread(roster.bot(bot).expect("it was just found"), thread)?;
        let (server, bot, conversation) = (self.clone(), bot.to_owned(), thread.to_owned());
        tokio::task::spawn_blocking(move || {
            let done = server.sum_up(&conversation, &plan);
            if let Err(error) = server.summed_up(&bot, &conversation, &plan, done) {
                eprintln!(
                    "omb-server: the end of a summary of {conversation} was not kept: {error}"
                );
            }
            server.drain();
            server.start_work();
        });
        let body = json!({ "ok": true, "threadId": thread });
        Ok(reply::json(StatusCode::ACCEPTED, &body))
    }

    fn sum_up(&self, thread: &str, plan: &Plan) -> Result<String, String> {
        let mut pi = plan.launch.spawn()?;
        let done = match self.turns.holds(thread, Some(pi.id())) {
            true => pi.open(&plan.launch).and_then(|session| {
                pi.compact()?;
                Ok(session)
            }),
            false => Err("stopped".into()),
        };
        self.turns.holds(thread, None);
        pi.close();
        done
    }

    fn summed_up(
        &self,
        bot: &str,
        thread: &str,
        plan: &Plan,
        done: Result<String, String>,
    ) -> Result<(), Error> {
        let mut roster = self.held_roster();
        let stopped = self.turns.done_with(thread);
        let mut line = match &done {
            Ok(_) => {
                let mut line = row("bot", "compaction", None);
                line.insert("engineCompaction".into(), true.into());
                line
            }
            Err(why) => {
                let mut line = row("bot", "activity", None);
                let tool = match stopped {
                    true => json!({ "name": "stopped: You stopped this.", "ok": true }),
                    false => {
                        let why = plan.held.redact(why);
                        json!({ "name": format!("error: Pi did not compact this conversation: {why}"), "ok": false })
                    }
                };
                line.insert("tool".into(), tool);
                line
            }
        };
        line.insert("turnId".into(), engine::uuid().into());
        line.insert("at".into(), (now() as u64).into());
        let told = self.tell_line(thread, line, None);
        let ended = Ended {
            instance: &plan.instance,
            session: done.as_deref().ok(),
            usage: None,
            compacted: done.is_ok(),
            unread: false,
            rewind_over: false,
        };
        roster.end_turn(&self.data, bot, thread, &ended)?;
        self.tell_thread(
            roster.bot(bot).expect("a bot at work is not deleted"),
            thread,
        )?;
        told.map(drop)
    }
}
