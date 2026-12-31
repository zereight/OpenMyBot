//! The bots, rooms and departments as a client's snapshot carries them (`wireBot`, `publicGroupState` in
//! server/index.ts and `toWireTask` in server/store.ts). A bot is told as working while a turn of its own runs here.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::de::{Error as _, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value, json};

use crate::bot_edit::Patch;
use crate::engine::{Usage, digest, uuid};
use crate::fields::Fields;
use crate::inbox;
use crate::main_thread::{Candidate, main_thread};
use crate::messages::{Error, Messages, Page, delete_memory_rows, delete_rows};
use crate::new_bot::{self, Profile};
use crate::routines::{BotView, View};
use crate::sessions::now;
use crate::stored::{self, Text};

const BOT_PRIVATE: [&str; 10] = [
    "resumeCursors",
    "tasks",
    "approvalGrant",
    "lastProfileRequestId",
    "lastTeamSetupReceipt",
    "packageBase",
    "assignedSkills",
    "mainThreadChoice",
    "mainThreadKept",
    "home",
];
const THREAD_PRIVATE: [&str; 10] = [
    "answering",
    "resumeCursors",
    "lastInstanceId",
    "handedMessages",
    "appliedCompactionId",
    "contextFloor",
    "lastContextModel",
    "surfaceSource",
    "askedAt",
    "snoozedUntil",
];
pub const UNTITLED: [&str; 2] = ["New thread", "New task"];

pub struct Roster {
    pub bots: Vec<Bot>,
    pub rooms: Vec<Room>,
    pub sections: Vec<String>,
    threads: HashSet<String>,
}

pub struct Bot {
    json: Box<RawValue>,
    about: About,
    working: Vec<String>,
    /// Those of them where the turn waits for the owner's answer.
    asking: Vec<String>,
    /// Those where an answer is being checked between turns.
    checking: Vec<String>,
}

/// What a finished turn leaves on its conversation.
pub struct Ended<'a> {
    pub instance: &'a str,
    pub session: Option<&'a str>,
    pub usage: Option<&'a Usage>,
    /// Its session was summarized, so how full the model was is out of date.
    pub compacted: bool,
    pub unread: bool,
    /// The rewind this turn replayed is done with, and so is every session from before it.
    pub rewind_over: bool,
}

fn forget_context(task: &mut Fields) {
    let usage = task.get("usage").map(serde_json::from_str::<Map<_, _>>);
    if let Some(Ok(mut usage)) = usage {
        usage.shift_remove("context");
        task.put("usage", &usage);
    }
}

fn keep_session(bot: &mut Fields, task: &mut Fields, instance: &str, session: &str) {
    let keep = |fields: &mut Fields| {
        let mut cursors: Map<String, Value> = fields
            .get("resumeCursors")
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        cursors.insert(instance.to_owned(), session.into());
        fields.put("resumeCursors", &cursors);
    };
    keep(task);
    if bot.get("threadId") == task.get("threadId") {
        keep(bot);
    }
    task.put("lastInstanceId", &instance);
}

pub struct Room {
    json: Box<RawValue>,
    about: AboutRoom,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct About {
    id: String,
    thread_id: String,
    name: Box<RawValue>,
    section: Option<Text>,
    #[serde(default)]
    chief_of_staff: bool,
    #[serde(default)]
    hidden: bool,
    default_bot: Option<DefaultBot>,
    main_thread_choice: Option<String>,
    main_thread_kept: Option<Kept>,
    #[serde(default)]
    tasks: Vec<Thread>,
}

#[derive(Deserialize)]
struct DefaultBot {
    person: Option<String>,
}

#[derive(Deserialize)]
struct Kept {
    id: String,
    under: Option<String>,
}

/// Who opened a conversation that a bot did.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenedBy {
    bot_id: Option<String>,
    thread_id: Option<String>,
    kind: Option<String>,
    room_lane: Option<IgnoredAny>,
}

/// The conversation a bot opens on another for work it hands over.
pub struct Opened<'a> {
    pub bot: &'a str,
    pub name: &'a str,
    pub thread: &'a str,
    /// Every piece of work from there comes to this one; else it is for one piece alone.
    pub standing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    thread_id: String,
    created_at: f64,
    asked_at: Option<f64>,
    archived_at: Option<f64>,
    routine_run_id: Option<String>,
    opened_by: Option<OpenedBy>,
    closed_by: Option<IgnoredAny>,
    pub last_read_message_id: Option<String>,
    pub held_unread: Option<String>,
    #[serde(default)]
    pub unread: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AboutRoom {
    thread_id: String,
    section: Option<Text>,
    #[serde(default)]
    dm: bool,
    member_ids: Vec<String>,
    #[serde(default)]
    tasks: Vec<RoomThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoomThread {
    thread_id: String,
}

#[derive(Deserialize)]
struct Departments {
    #[serde(default)]
    sections: Vec<Text>,
    #[serde(default)]
    contexts: Named,
    #[serde(default)]
    members: Named,
    #[serde(default)]
    defaults: Named,
    coordination: Option<IgnoredAny>,
}

/// An object's names in their order, whatever they name.
#[derive(Default)]
struct Named(Vec<String>);

impl<'de> Deserialize<'de> for Named {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let object = Box::<RawValue>::deserialize(from)?;
        let fields: Fields = serde_json::from_str(object.get()).map_err(D::Error::custom)?;
        Ok(Self(fields.names()))
    }
}

/// Where a conversation is, as the inbox names it.
pub struct Spot<'a> {
    /// The bot it is one of, or none in a room.
    pub bot: Option<&'a str>,
    pub group: Option<String>,
    pub title: String,
    pub closed: bool,
}

impl Roster {
    /// Of a folder the Node server has opened, which brings older records up to date as it starts.
    pub fn read(data: &Path) -> Result<Self, String> {
        let about = |json: &RawValue| {
            serde_json::from_str(json.get()).map_err(|error| format!("bots.json: {error}"))
        };
        let bots = stored::required::<Vec<Box<RawValue>>>(data, "bots.json")?
            .into_iter()
            .map(|json| {
                Ok(Bot {
                    about: about(&json)?,
                    json,
                    working: Vec::new(),
                    checking: Vec::new(),
                    asking: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let rooms = match data.join("groups.json").exists() {
            true => stored::required::<Vec<Box<RawValue>>>(data, "groups.json")?,
            false => Vec::new(),
        };
        let rooms = rooms
            .into_iter()
            .map(|json| {
                let about = serde_json::from_str(json.get())
                    .map_err(|error| format!("groups.json: {error}"))?;
                Ok(Room { about, json })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if data.join("prepared-threads.json").exists()
            && !stored::required::<Vec<IgnoredAny>>(data, "prepared-threads.json")?.is_empty()
        {
            return Err(
                "prepared-threads.json names conversations made ahead, which are not ported".into(),
            );
        }
        let threads = bots
            .iter()
            .flat_map(|bot| {
                let tasks = bot.about.tasks.iter().map(|task| &task.thread_id);
                tasks.chain([&bot.about.thread_id])
            })
            .chain(rooms.iter().flat_map(|room| {
                let tasks = room.about.tasks.iter().map(|task| &task.thread_id);
                tasks.chain([&room.about.thread_id])
            }))
            .cloned()
            .collect();
        Ok(Self {
            bots,
            rooms,
            threads,
            sections: sections(data)?,
        })
    }

    pub fn has_thread(&self, thread: &str) -> bool {
        self.threads.contains(thread)
    }

    pub fn bot_ids(&self) -> Vec<String> {
        self.bots.iter().map(|bot| bot.id().to_owned()).collect()
    }

    pub fn bot(&self, id: &str) -> Option<&Bot> {
        self.bots.iter().find(|bot| bot.about.id == id)
    }

    /// A conversation nobody has written in, at its bot's own level (`buildTask` in server/task-record.ts); `open` makes
    /// it the one the bot shows.
    pub fn add_thread(
        &mut self,
        data: &Path,
        bot: &str,
        key: Option<&str>,
        open: bool,
    ) -> Result<String, Error> {
        let thread = uuid();
        let at = self.at(bot);
        let added = self.bots[at].with_thread(&thread, key, open)?;
        self.save(data, at, added)?;
        self.threads.insert(thread.clone());
        Ok(thread)
    }

    /// A conversation the server opens by itself, on `model` where that is not the bot's own; the owner's stays open.
    pub fn add_titled(
        &mut self,
        data: &Path,
        bot: &str,
        title: &str,
        model: Option<&Value>,
    ) -> Result<String, Error> {
        let thread = self.add_thread(data, bot, None, false)?;
        self.change(data, bot, &thread, |bot, task| {
            task.put("title", &title);
            let own = bot.get("modelSelection").map(serde_json::from_str::<Value>);
            if let Some(model) = model
                && own.is_none_or(|own| own.ok().as_ref() != Some(model))
            {
                task.put("modelSelection", model);
            } else {
                task.remove("modelSelection");
            }
        })?;
        Ok(thread)
    }

    /// A conversation that goes on from `message` of another, whose title is `said` there, as that one was set up.
    pub fn add_fork(
        &mut self,
        data: &Path,
        bot: &str,
        source: &str,
        message: &str,
        said: &str,
    ) -> Result<String, Error> {
        let record = self.bot(bot).expect("the caller found the bot").record()?;
        let tasks = record["tasks"].as_array().into_iter().flatten();
        let from = tasks.into_iter().find(|task| task["threadId"] == *source);
        let from = from.cloned().unwrap_or_default();
        let fork = self.add_thread(data, bot, None, false)?;
        self.change(data, bot, &fork, |_, task| {
            if let Some(title) = title_of(said) {
                task.put("title", &title);
            }
            task.remove("modelSelection");
            let picked = &from["modelSelection"];
            if !picked.is_null() && *picked != record["modelSelection"] {
                task.put("modelSelection", picked);
            }
            for name in [
                "cwd",
                "outside",
                "approvalMode",
                "autoApprove",
                "alwaysAllow",
            ] {
                if !from[name].is_null() {
                    task.put(name, &from[name]);
                }
            }
            if from["surfaceSource"] != "auto" && !from["surface"].is_null() {
                task.put("surface", &from["surface"]);
                if !from["surfaceSource"].is_null() {
                    task.put("surfaceSource", &from["surfaceSource"]);
                }
            }
            task.put(
                "origin",
                &json!({ "threadId": source, "messageId": message }),
            );
            task.put("lastReadMessageId", &message);
        })?;
        Ok(fork)
    }

    /// `ids` take, in that order, the places they hold together; false where one is unknown or named twice
    /// (shared/bot-order.ts).
    pub fn reorder_bots(&mut self, data: &Path, ids: &[&str]) -> Result<bool, Error> {
        let held: Vec<&str> = self.bots.iter().map(Bot::id).collect();
        let Some(order) = reordered(&held, ids) else {
            return Ok(false);
        };
        let saved: Vec<&RawValue> = order.iter().map(|at| &*self.bots[*at].json).collect();
        stored::write(data, "bots.json", &serde_json::to_string(&saved)?)?;
        let mut bots: Vec<Option<Bot>> = self.bots.drain(..).map(Some).collect();
        let next = order
            .iter()
            .map(|at| bots[*at].take().expect("each place is named once"));
        self.bots = next.collect();
        Ok(true)
    }

    /// The same for the departments. With `first`, only where nobody has set an order (server/section-context.ts).
    pub fn reorder_sections(
        &mut self,
        data: &Path,
        names: &[&str],
        first: bool,
    ) -> Result<bool, Error> {
        const FILE: &str = "section-contexts.json";
        let kept = stored::read(data, FILE)?.unwrap_or_else(|| "{}".into());
        let mut kept: Value = stored::lossy(&kept)?;
        let held: Vec<&str> = self.sections.iter().map(String::as_str).collect();
        let Some(order) = reordered(&held, names) else {
            return Ok(false);
        };
        let next: Vec<String> = order.iter().map(|at| self.sections[*at].clone()).collect();
        if next != self.sections && !(first && kept["ordered"] == true) {
            kept["sections"] = next.as_slice().into();
            kept["ordered"] = true.into();
            stored::write(data, FILE, &serde_json::to_string_pretty(&kept)?)?;
            self.sections = next;
        }
        Ok(true)
    }

    pub fn add_opened(
        &mut self,
        data: &Path,
        bot: &str,
        title: &str,
        opened: &Opened,
        cwd: Option<&str>,
    ) -> Result<String, Error> {
        let thread = self.add_titled(data, bot, title, None)?;
        let mut by = json!({
            "botId": opened.bot,
            "name": opened.name,
            "threadId": opened.thread,
            "at": now() as u64,
        });
        match opened.standing {
            true => by["kind"] = "work".into(),
            false => by["oneShot"] = true.into(),
        }
        self.change(data, bot, &thread, |_, task| {
            task.put("openedBy", &by);
            if let Some(cwd) = cwd {
                task.put("cwd", &cwd);
            }
        })?;
        Ok(thread)
    }

    /// The conversations of `bot` that `opener` opened, newest first, from one of its own where `from` names it, and
    /// whether each takes every piece of work.
    pub fn opened_by(&self, bot: &str, opener: &str, from: Option<&str>) -> Vec<(String, bool)> {
        let tasks = self.bot(bot).into_iter().flat_map(|bot| &bot.about.tasks);
        let opened = tasks.filter_map(|task| Some((&task.thread_id, task.opened_by.as_ref()?)));
        opened
            .filter(|(_, by)| by.bot_id.as_deref() == Some(opener) && by.room_lane.is_none())
            .filter(|(_, by)| from.is_none() || by.thread_id.as_deref() == from)
            .map(|(thread, by)| (thread.clone(), by.kind.as_deref() == Some("work")))
            .collect()
    }

    /// A conversation put away with its last work takes some more.
    pub fn bring_back(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            for name in ["closedBy", "archivedAt", "archivedBy"] {
                task.remove(name);
            }
        })
    }

    /// Its work is done: out of the owner's way, unless they pinned it, wrote in it or have not read it.
    pub fn put_away(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        (opener, name): (&str, &str),
        at: u64,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            let opened = task.get("openedBy").map(serde_json::from_str::<Value>);
            let opened = opened.and_then(Result::ok).unwrap_or_default();
            let own = opened["kind"] == "work" || opened["oneShot"] == true;
            let kept = ["pinned", "unread", "projectId"]
                .iter()
                .any(|name| task.truthy(name));
            let used = task.get("askedAt").is_some() || !opened["roomLane"].is_null();
            if own && opened["botId"] == *opener && !kept && !used {
                task.put(
                    "closedBy",
                    &json!({ "botId": opener, "name": name, "at": at }),
                );
                task.put("archivedAt", &at);
            }
        })
    }

    /// What automations are told of every bot.
    pub fn view(
        &self,
        runs_here: impl Fn(&Value) -> bool,
        at_limit: impl Fn(&str) -> bool,
    ) -> View {
        let shown = |bot: &Bot| {
            let takes = |task: &Thread| {
                let run = task
                    .routine_run_id
                    .as_ref()
                    .is_some_and(|run| !run.is_empty());
                let open = task.archived_at.is_none() && task.closed_by.is_none();
                (task.thread_id.clone(), !run && open && !bot.about.hidden)
            };
            let selection: Fields = serde_json::from_str(bot.json.get()).ok()?;
            let selection: Value = serde_json::from_str(selection.get("modelSelection")?).ok()?;
            let view = BotView {
                runs_here: runs_here(&selection["instanceId"]),
                at_limit: at_limit(bot.id()),
                main: bot
                    .main_thread()
                    .filter(|_| !bot.about.hidden)
                    .map(str::to_owned),
                threads: bot.about.tasks.iter().map(takes).collect(),
            };
            Some((bot.id().to_owned(), view))
        };
        self.bots.iter().filter_map(shown).collect()
    }

    /// An automation's words reached the conversation; `run` marks it as that run's own.
    pub fn start_run(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        (cwd, moved, summary): (&str, bool, Option<&str>),
        run: Option<&str>,
        at: u64,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            if moved || summary.is_some() {
                task.remove("resumeCursors");
            }
            if let Some(summary) = summary {
                task.put("appliedCompactionId", &summary);
                task.remove("contextFloor");
            }
            for name in ["updatedAt", "lastThreadOrderAt"] {
                task.put(name, &at);
            }
            task.put("unread", &false);
            task.put("cwd", &cwd);
            if let Some(run) = run {
                task.put("routineRunId", &run);
            }
        })
    }

    pub fn mark_unread(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| task.put("unread", &true))
    }

    /// The server wrote a line the conversation's own session has not read, so the next answer starts from the record.
    pub fn told_from_outside(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        unread: bool,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            task.put("resumeCursors", &Map::new());
            let marker = format!("__openmaus_external_context__:{}", uuid());
            task.put("lastInstanceId", &marker);
            if unread {
                task.put("unread", &true);
            }
        })
    }

    /// The owner opened another of the bot's conversations.
    pub fn open_thread(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |bot, task| {
            bot.put("threadId", &thread);
            mirror(bot, task);
        })
    }

    /// Puts a new bot first, and says what it greets the owner with.
    pub fn add_bot(
        &mut self,
        data: &Path,
        profile: &Profile,
        selection: Option<Selection>,
    ) -> Result<(String, Map<String, Value>), Error> {
        let (id, thread) = (uuid(), uuid());
        let at = now() as u64;
        let worn: Vec<String> = self.bots.iter().map(|bot| bot.word("color")).collect();
        let taken: Vec<String> = self.bots.iter().map(|bot| bot.word("name")).collect();
        let name = profile
            .name
            .clone()
            .unwrap_or_else(|| new_bot::pick_name(&taken));
        let mut record = json!({
            "id": id,
            "threadId": thread,
            "name": name,
            "title": profile.title,
            "description": profile.description,
            "soul": "",
            "soulHash": digest(""),
            "notifications": true,
            "color": new_bot::pick_color(&worn),
            "mascotMaterial": "matte",
            "mascotBody": "cursor",
            "unread": false,
            "modelSelection": selection.map_or_else(
                || json!({ "instanceId": "", "model": "" }),
                |selection| json!(selection),
            ),
            "resumeCursors": {},
            "createdAt": at,
            "tasks": [{
                "threadId": thread,
                "title": UNTITLED[0],
                "createdAt": at,
                "updatedAt": at,
                "lastThreadOrderAt": at,
                "resumeCursors": {},
                "unread": false,
            }],
            "autoApprove": false,
            "mainThreadKept": { "id": thread },
        });
        if let Some(section) = &profile.section {
            record["section"] = section.as_str().into();
        }
        let json = to_raw_value(&record)?;
        let bot = Bot {
            about: serde_json::from_str(json.get())?,
            json,
            working: Vec::new(),
            checking: Vec::new(),
            asking: Vec::new(),
        };
        self.bots.insert(0, bot);
        let saved: Vec<&RawValue> = self.bots.iter().map(|bot| &*bot.json).collect();
        let saved = serde_json::to_string(&saved)?;
        if let Err(error) = stored::write(data, "bots.json", &saved) {
            self.bots.remove(0);
            return Err(error);
        }
        self.threads.insert(thread);
        let mut greeting = Map::new();
        greeting.insert("id".into(), uuid().into());
        greeting.insert("at".into(), at.into());
        greeting.insert("parentId".into(), Value::Null);
        greeting.insert("role".into(), "bot".into());
        greeting.insert("kind".into(), "text".into());
        greeting.insert("text".into(), new_bot::greeting(data, &name).into());
        Ok((id, greeting))
    }

    /// The owner changed the bot itself. `model` is its new one, with the conversation that is to follow it again.
    pub fn edit_bot(
        &mut self,
        data: &Path,
        bot: &str,
        patch: &Patch,
        model: Option<&(Selection, Option<String>)>,
    ) -> Result<(), Error> {
        let at = self.at(bot);
        let edited = self.bots[at].patched(patch, model)?;
        self.save(data, at, edited)
    }

    /// The bot without these conversations (`deleteTasks` in server/store.ts), in the transaction that drops their rows.
    pub fn delete_threads(
        &mut self,
        data: &Path,
        bot: &str,
        gone: &[String],
        messages: &Messages,
    ) -> Result<(), Error> {
        let at = self.at(bot);
        let (left, fresh) = self.bots[at].without(gone)?;
        messages.write(|database| {
            for thread in gone {
                delete_rows(database, thread)?;
            }
            self.save(data, at, left)
        })?;
        for thread in gone {
            self.threads.remove(thread);
        }
        self.threads.extend(fresh);
        Ok(())
    }

    /// The list without the bot, in the transaction that drops its rows, then its rooms without it. Returns those rooms.
    pub fn delete_bot(
        &mut self,
        data: &Path,
        id: &str,
        messages: &Messages,
    ) -> Result<Vec<usize>, Error> {
        let at = self.at(id);
        let gone: Vec<String> = self.bots[at].conversations();
        messages.write(|database| {
            for thread in &gone {
                delete_rows(database, thread)?;
            }
            delete_memory_rows(database, id)?;
            let left = self.bots.iter().filter(|bot| bot.about.id != id);
            let left: Vec<&RawValue> = left.map(|bot| &*bot.json).collect();
            stored::write(data, "bots.json", &serde_json::to_string(&left)?)
        })?;
        self.bots.remove(at);
        for thread in &gone {
            self.threads.remove(thread);
        }
        let mut changed = Vec::new();
        for (at, room) in self.rooms.iter_mut().enumerate() {
            if !room.about.dm && room.about.member_ids.iter().any(|member| member == id) {
                *room = room.without(id)?;
                changed.push(at);
            }
        }
        if !changed.is_empty() {
            let rooms: Vec<&RawValue> = self.rooms.iter().map(|room| &*room.json).collect();
            stored::write(data, "groups.json", &serde_json::to_string(&rooms)?)?;
        }
        Ok(changed)
    }

    /// The owner named, put away or pinned a conversation (`patchTask` in server/store.ts).
    pub fn edit_thread(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        edit: &ThreadEdit,
    ) -> Result<(), Error> {
        let at = self.at(bot);
        let edited = self.bots[at].edited(thread, edit)?;
        self.save(data, at, edited)
    }

    /// The owner read a conversation up to `cursor`.
    pub fn mark_read(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        cursor: Option<&str>,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            task.put("unread", &false);
            if let Some(cursor) = cursor {
                task.put("lastReadMessageId", &cursor);
            }
            task.remove("heldUnread");
        })
    }

    /// The owner went to another branch of a conversation, so an engine's own session no longer fits it.
    pub fn mark_rewound(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |bot, task| {
            task.put("rewound", &true);
            if bot.get("threadId") == task.get("threadId") {
                bot.put("rewound", &true);
            }
        })
    }

    /// The next turn starts from nothing (server/fresh-start.ts).
    pub fn start_fresh(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |bot, task| {
            let fresh = |fields: &mut Fields| {
                fields.put("rewound", &true);
                fields.put("resumeCursors", &json!({}));
            };
            fresh(task);
            if bot.get("threadId") == task.get("threadId") {
                fresh(bot);
            }
            for name in ["appliedCompactionId", "contextFloor", "lastContextModel"] {
                task.remove(name);
            }
            forget_context(task);
        })
    }

    /// The owner's words reached the conversation and an engine is about to answer them.
    pub fn start_turn(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        (cwd, moved, summary): (&str, bool, Option<&str>),
        text: &str,
        at: u64,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            if moved || summary.is_some() {
                task.remove("resumeCursors");
            }
            if let Some(summary) = summary {
                task.put("appliedCompactionId", &summary);
                task.remove("contextFloor");
            }
            for name in ["askedAt", "updatedAt", "lastThreadOrderAt"] {
                task.put(name, &at);
            }
            task.put("unread", &false);
            task.put("cwd", &cwd);
            // The person writing brings a thread back and ends what a routine or a closing bot had marked.
            if task.remove("archivedAt").is_some() {
                task.remove("archivedBy");
                task.put("restoredAt", &at);
            }
            task.remove("closedBy");
            task.remove("routineRunId");
            name_from(task, text);
        })
    }

    pub fn answering(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        turn: &Value,
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| task.put("answering", turn))
    }

    pub fn cut_turns(&self) -> Result<Vec<(String, String, Value)>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Task {
            thread_id: String,
            answering: Option<Value>,
        }
        #[derive(Deserialize)]
        struct Owner {
            #[serde(default)]
            tasks: Vec<Task>,
        }
        let mut cut = Vec::new();
        for bot in &self.bots {
            let owner: Owner = serde_json::from_str(bot.json.get())?;
            for task in owner.tasks {
                if let Some(turn) = task.answering {
                    cut.push((bot.id().to_owned(), task.thread_id, turn));
                }
            }
        }
        Ok(cut)
    }

    pub fn cut_told(&mut self, data: &Path, bot: &str, thread: &str) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| {
            task.remove("answering");
            task.put("unread", &true);
        })
    }

    pub fn opened(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        (instance, session): (&str, &str),
    ) -> Result<(), Error> {
        self.change(data, bot, thread, |bot, task| {
            keep_session(bot, task, instance, session)
        })
    }

    /// The owner wrote into the running turn.
    pub fn wrote(&mut self, data: &Path, bot: &str, thread: &str, at: u64) -> Result<(), Error> {
        self.change(data, bot, thread, |_, task| task.put("askedAt", &at))
    }

    /// The turn is over: what the next one resumes, what it cost, and an answer the owner has not seen.
    pub fn end_turn(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        ended: &Ended<'_>,
    ) -> Result<(), Error> {
        self.work(bot, thread, false);
        self.change(data, bot, thread, |bot, task| {
            if ended.rewind_over {
                task.put("rewound", &false);
                task.remove("resumeCursors");
                if bot.get("threadId") == task.get("threadId") {
                    bot.put("rewound", &false);
                    bot.remove("resumeCursors");
                }
            }
            if let Some(session) = ended.session {
                keep_session(bot, task, ended.instance, session);
            }
            if ended.compacted {
                forget_context(task);
            }
            if let Some(usage) = ended.usage {
                let before: Value = task
                    .get("usage")
                    .and_then(|json| serde_json::from_str(json).ok())
                    .unwrap_or_default();
                let count = |name: &str| before[name].as_u64().unwrap_or(0);
                let cost = usage.cost.map_or(before["costUsd"].clone(), |cost| {
                    (before["costUsd"].as_f64().unwrap_or(0.0) + cost).into()
                });
                let mut spent = json!({
                    "input": count("input") + usage.input,
                    "output": count("output") + usage.output,
                    "cachedInput": count("cachedInput") + usage.cached,
                    "costUsd": cost,
                    "turns": count("turns") + 1,
                    "lastTurn": {
                        "input": usage.input,
                        "output": usage.output,
                        "cachedInput": usage.cached,
                        "costUsd": usage.cost,
                    },
                });
                if let Some(tokens) = usage.context {
                    spent["context"] = json!({ "tokens": tokens });
                    if let Some(window) = usage.window {
                        spent["context"]["window"] = window.into();
                    }
                }
                task.put("usage", &spent);
            }
            task.remove("answering");
            task.put("unread", &ended.unread);
        })
    }

    /// The bot a conversation is one of; none for a room's.
    pub fn owner(&self, thread: &str) -> Option<&Bot> {
        self.bots.iter().find(|bot| bot.has(thread).is_some())
    }

    /// The other bots the owner's words tag, or that they `picked` from the @ list.
    pub fn named(&self, own: &str, text: &str, picked: Option<&Value>) -> Vec<(String, String)> {
        let picked = picked.and_then(Value::as_array);
        let picked = |id: &str| picked.is_some_and(|picked| picked.iter().any(|one| one == id));
        let others = self.bots.iter();
        let others = others.filter(|bot| bot.about.id != own && !bot.about.hidden);
        others
            .map(|bot| (bot.id(), bot.name()))
            .filter(|(id, name)| text.contains('@') && (picked(id) || inbox::tags(text, name)))
            .map(|(id, name)| (id.to_owned(), name))
            .collect()
    }

    /// Every conversation, and what the inbox says of it.
    pub fn spots(&self) -> Result<HashMap<&str, Spot<'_>>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Named {
            title: Option<Text>,
            closed_by: Option<IgnoredAny>,
        }
        #[derive(Deserialize)]
        struct Owner {
            id: String,
            name: Text,
            #[serde(default)]
            tasks: Vec<Named>,
        }
        let mut spots = HashMap::new();
        for bot in &self.bots {
            let owner: Owner = serde_json::from_str(bot.json.get())?;
            let spot = |title: String, closed| Spot {
                bot: Some(&*bot.about.id),
                group: None,
                title,
                closed,
            };
            spots.insert(&*bot.about.thread_id, spot(owner.name.0.clone(), false));
            for (about, task) in bot.about.tasks.iter().zip(owner.tasks) {
                let title = task.title.unwrap_or_else(|| Text(owner.name.0.clone()));
                spots.insert(&about.thread_id, spot(title.0, task.closed_by.is_some()));
            }
        }
        for room in &self.rooms {
            let owner: Owner = serde_json::from_str(room.json.get())?;
            let spot = |closed| Spot {
                bot: None,
                group: Some(owner.id.clone()),
                title: owner.name.0.clone(),
                closed,
            };
            spots.insert(&*room.about.thread_id, spot(false));
            for (about, task) in room.about.tasks.iter().zip(&owner.tasks) {
                spots.insert(&about.thread_id, spot(task.closed_by.is_some()));
            }
        }
        Ok(spots)
    }

    /// Whether the turn there waits for the owner's answer. Nothing of it is saved.
    pub fn ask(&mut self, bot: &str, thread: &str, asking: bool) {
        if let Some(bot) = self.bots.iter_mut().find(|one| one.about.id == bot) {
            bot.asking.retain(|one| one != thread);
            if asking {
                bot.asking.push(thread.to_owned());
            }
        }
    }

    /// Whether clients are told a turn runs in this conversation. Nothing of it is saved.
    pub fn work(&mut self, bot: &str, thread: &str, working: bool) {
        if let Some(bot) = self.bots.iter_mut().find(|one| one.about.id == bot) {
            bot.working.retain(|one| one != thread);
            bot.asking.retain(|one| one != thread);
            if working {
                bot.working.push(thread.to_owned());
            }
        }
    }

    /// Whether clients are told an answer is being checked there, which reads as work. Nothing of it is saved.
    pub fn check(&mut self, bot: &str, thread: &str, checking: bool) {
        if let Some(bot) = self.bots.iter_mut().find(|one| one.about.id == bot) {
            bot.checking.retain(|one| one != thread);
            if checking {
                bot.checking.push(thread.to_owned());
            }
        }
    }

    /// Saves the change, and only then holds it.
    fn change(
        &mut self,
        data: &Path,
        bot: &str,
        thread: &str,
        edit: impl FnOnce(&mut Fields, &mut Fields),
    ) -> Result<(), Error> {
        let at = self.at(bot);
        let changed = self.bots[at].changed(thread, edit)?;
        self.save(data, at, changed)
    }

    fn at(&self, bot: &str) -> usize {
        let at = self.bots.iter().position(|one| one.about.id == bot);
        at.expect("the caller found the bot")
    }

    fn save(&mut self, data: &Path, at: usize, mut changed: Bot) -> Result<(), Error> {
        std::mem::swap(&mut self.bots[at], &mut changed);
        let saved: Vec<&RawValue> = self.bots.iter().map(|bot| &*bot.json).collect();
        let saved = serde_json::to_string(&saved)?;
        stored::write(data, "bots.json", &saved).inspect_err(|_| self.bots[at] = changed)
    }

    /// Whether a bot hears what is done to a message: the conversation's own, or in a room the one that wrote it.
    pub fn hears(&self, thread: &str, writer: Option<&str>) -> bool {
        if self.rooms.iter().any(|room| room.has(thread)) {
            return writer.is_some_and(|writer| self.bot(writer).is_some());
        }
        self.bots.iter().any(|bot| bot.has(thread).is_some())
    }

    /// The department's Chief of Staff, when a room of the department has no chief in it.
    pub fn chief_absent(&self, room: &Room) -> Option<impl Serialize> {
        if room.about.dm {
            return None;
        }
        let department =
            |section: &Option<Text>| section.as_ref().map_or("", |name| name.0.trim()).to_owned();
        let shown = || {
            self.bots
                .iter()
                .map(|bot| &bot.about)
                .filter(|bot| !bot.hidden)
        };
        let chief = shown().find(|bot| {
            bot.chief_of_staff && department(&bot.section) == department(&room.about.section)
        })?;
        let here = shown().any(|bot| {
            room.about.member_ids.contains(&bot.id)
                && (bot.chief_of_staff
                    || bot
                        .default_bot
                        .as_ref()
                        .is_some_and(|own| own.person.is_none()))
        });
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Absent<'a> {
            bot_id: &'a str,
            name: &'a RawValue,
        }
        (!here).then(|| Absent {
            bot_id: &chief.id,
            name: &chief.name,
        })
    }
}

fn sections(data: &Path) -> Result<Vec<String>, String> {
    let name = "section-contexts.json";
    if !data.join(name).exists() {
        return Ok(Vec::new());
    }
    let departments: Departments = stored::required(data, name)?;
    if !departments.members.0.is_empty()
        || !departments.defaults.0.is_empty()
        || departments.coordination.is_some()
    {
        return Err(format!(
            "{name} has department people, defaults or coordination, which are not ported"
        ));
    }
    let mut names: Vec<String> = Vec::new();
    for section in departments
        .sections
        .iter()
        .map(|name| &name.0)
        .chain(&departments.contexts.0)
    {
        let section = section.trim();
        if !section.is_empty() && !names.iter().any(|name| name == section) {
            names.push(section.to_owned());
        }
    }
    Ok(names)
}

fn with_page<'a>(mut shown: Fields<'a>, page: &Page) -> Fields<'a> {
    shown.put("messages", &page.messages);
    if let Some(has_more) = page.has_more {
        shown.put("hasMore", &has_more);
    }
    shown.put("activeLeafId", &page.active_leaf_id);
    shown
}

impl Bot {
    pub fn id(&self) -> &str {
        &self.about.id
    }

    pub fn thread(&self) -> &str {
        &self.about.thread_id
    }

    pub fn threads(&self) -> &[Thread] {
        &self.about.tasks
    }

    pub fn has(&self, thread: &str) -> Option<&Thread> {
        self.about
            .tasks
            .iter()
            .find(|task| task.thread_id == thread)
    }

    /// The bot after `edit` changed it and one of its conversations (`Store.patchTask`).
    fn changed(
        &self,
        thread: &str,
        edit: impl FnOnce(&mut Fields, &mut Fields),
    ) -> Result<Self, Error> {
        let mut bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
        let mut tasks: Vec<Fields> = serde_json::from_str(&tasks)?;
        let at = self
            .about
            .tasks
            .iter()
            .position(|task| task.thread_id == thread);
        self.keep_main(&mut bot);
        let task = &mut tasks[at.expect("the caller found the conversation")];
        edit(&mut bot, task);
        if task.truthy("routineRunId") {
            task.put("unread", &false);
        }
        let unread = tasks.iter().any(|task| {
            let listed = !task.truthy("routineRunId") && task.get("archivedAt").is_none();
            listed && task.truthy("unread")
        });
        let tasks = to_raw_value(&tasks)?;
        bot.set("tasks", tasks);
        bot.put("unread", &unread);
        self.with(bot)
    }

    fn edited(&self, thread: &str, edit: &ThreadEdit) -> Result<Self, Error> {
        let mut own = None;
        let moved = match &edit.model {
            None => None,
            Some(pick) => {
                let mut bot: Fields = serde_json::from_str(self.json.get())?;
                if pick.default {
                    self.keep_levels(&mut bot, thread)?;
                    bot.put("modelSelection", &pick.selection);
                }
                let same = selection(&bot, "modelSelection")?.as_ref() == Some(&pick.selection);
                own = Some((!same).then_some(&pick.selection));
                // A new conversation starts on what was picked last.
                match (same, pick.default) {
                    (false, false) => bot.put("newThreadModel", &pick.selection),
                    _ => drop(bot.remove("newThreadModel")),
                }
                Some(self.with(bot)?)
            }
        };
        moved.as_ref().unwrap_or(self).changed(thread, |bot, task| {
            match own {
                Some(Some(selection)) => task.put("modelSelection", selection),
                Some(None) => drop(task.remove("modelSelection")),
                None => {}
            }
            if let Some(title) = &edit.title {
                task.put("title", title);
                task.put("titleMode", &"manual");
            }
            if let Some(archived) = &edit.archived {
                match archived {
                    Some(at) => task.put("archivedAt", at),
                    None if task.remove("archivedAt").is_some() => {
                        task.put("restoredAt", &(now() as u64));
                    }
                    None => {}
                }
                task.remove("archivedBy");
            }
            match edit.pinned {
                Some(true) => task.put("pinned", &true),
                Some(false) => drop(task.remove("pinned")),
                None => {}
            }
            if bot.get("threadId") == task.get("threadId") {
                mirror(bot, task);
            }
        })
    }

    /// Writes the level every conversation but `thread` runs at into it, before the bot's own model changes
    /// (`withDefaultModel` in server/store.ts).
    fn keep_levels(&self, bot: &mut Fields, thread: &str) -> Result<(), Error> {
        let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
        let mut tasks: Vec<Fields> = serde_json::from_str(&tasks)?;
        let others = tasks.iter_mut().zip(&self.about.tasks);
        for (task, _) in others.filter(|(_, about)| about.thread_id != thread) {
            let mode = level(bot, task);
            task.put("approvalMode", &mode);
            for name in ["autoApprove", "alwaysAllow"] {
                if let (None, Some(value)) = (task.get(name), bot.get(name)) {
                    let value: Box<RawValue> = serde_json::from_str(value)?;
                    task.set(name, value);
                }
            }
            if task.get("alwaysAllow").is_none() {
                task.put("alwaysAllow", &[(); 0]);
            }
        }
        bot.put("tasks", &tasks);
        Ok(())
    }

    fn with_thread(&self, thread: &str, key: Option<&str>, open: bool) -> Result<Self, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct New<'a> {
            thread_id: &'a str,
            title: &'a str,
            created_at: u64,
            updated_at: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            creation_key: Option<&'a str>,
            resume_cursors: Map<String, Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            model_selection: Option<Selection>,
            approval_mode: &'a str,
            auto_approve: bool,
            always_allow: &'a RawValue,
            unread: bool,
        }
        let mut bot: Fields = serde_json::from_str(self.json.get())?;
        let at = now() as u64;
        let picked = selection(&bot, "newThreadModel")?;
        let default = selection(&bot, "modelSelection")?;
        let new = to_raw_value(&New {
            thread_id: thread,
            title: UNTITLED[0],
            created_at: at,
            updated_at: at,
            creation_key: key,
            resume_cursors: Map::new(),
            model_selection: picked.filter(|picked| Some(picked) != default.as_ref()),
            approval_mode: approval_mode(&bot),
            auto_approve: bot.truthy("autoApprove"),
            always_allow: serde_json::from_str(bot.get("alwaysAllow").unwrap_or("[]"))?,
            unread: false,
        })?;
        let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
        let mut tasks: Vec<&RawValue> = serde_json::from_str(&tasks)?;
        tasks.insert(0, &new);
        bot.put("tasks", &tasks);
        self.keep_main(&mut bot);
        if open {
            bot.put("threadId", &thread);
            bot.put("resumeCursors", &Map::new());
            bot.remove("rewound");
            bot.remove("pinnedMessageId");
        }
        self.with(bot)
    }

    fn patched(
        &self,
        patch: &Patch,
        model: Option<&(Selection, Option<String>)>,
    ) -> Result<Self, Error> {
        let mut bot: Fields = serde_json::from_str(self.json.get())?;
        self.keep_main(&mut bot);
        let words = |bot: &Fields, name| -> Result<String, Error> {
            let value: Option<String> = bot
                .get(name)
                .map(serde_json::from_str)
                .transpose()?
                .flatten();
            Ok(value.unwrap_or_default().trim().to_owned())
        };
        let place = |bot: &Fields| Ok::<_, Error>((words(bot, "name")?, words(bot, "section")?));
        let before = place(&bot)?;
        for (name, value) in patch {
            match value {
                Some(value) => bot.put(name, value),
                None => drop(bot.remove(name)),
            }
        }
        // MausBot hidden from the sidebar comes back when it is renamed or moved.
        let says = patch.iter().any(|(name, _)| *name == "sidebarHidden");
        let hidden = bot.truthy("defaultBot") && bot.truthy("sidebarHidden");
        if hidden && !says && place(&bot)? != before {
            bot.put("sidebarHidden", &false);
        }
        if let Some((selection, follows)) = model {
            bot.put("modelSelection", selection);
            bot.remove("newThreadModel");
            let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
            let mut tasks: Vec<Fields> = serde_json::from_str(&tasks)?;
            for (task, about) in tasks.iter_mut().zip(&self.about.tasks) {
                if Some(&about.thread_id) == follows.as_ref() {
                    task.remove("modelSelection");
                }
            }
            bot.put("tasks", &tasks);
        }
        self.with(bot)
    }

    /// This bot without `gone`, and the conversation made because none was left.
    /// Every conversation of the bot, the open one first.
    pub fn conversations(&self) -> Vec<String> {
        let about = &self.about;
        let others = about.tasks.iter().map(|task| &task.thread_id);
        let others = others.filter(|thread| **thread != about.thread_id);
        [&about.thread_id]
            .into_iter()
            .chain(others)
            .cloned()
            .collect()
    }

    fn without(&self, gone: &[String]) -> Result<(Self, Option<String>), Error> {
        let mut bot: Fields = serde_json::from_str(self.json.get())?;
        self.keep_main(&mut bot);
        let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
        let tasks: Vec<Fields> = serde_json::from_str(&tasks)?;
        let kept: Vec<Fields> = tasks
            .into_iter()
            .zip(&self.about.tasks)
            .filter(|(_, about)| !gone.contains(&about.thread_id))
            .map(|(task, _)| task)
            .collect();
        let shown = self
            .about
            .tasks
            .iter()
            .find(|task| task.thread_id == self.about.thread_id);
        let leaves = gone.contains(&self.about.thread_id)
            || shown.is_some_and(|task| {
                task.routine_run_id
                    .as_ref()
                    .is_some_and(|run| !run.is_empty())
            });
        let next = next_open(&kept)?;
        if leaves && let Some(next) = next {
            let id = kept[next].get("threadId").unwrap_or("null").to_owned();
            bot.set("threadId", RawValue::from_string(id)?);
            mirror(&mut bot, &kept[next]);
        }
        let unread = kept.iter().any(|task| {
            let listed = !task.truthy("routineRunId") && task.get("archivedAt").is_none();
            listed && task.truthy("unread")
        });
        bot.put("tasks", &kept);
        bot.put("unread", &unread);
        if next.is_some() {
            return Ok((self.with(bot)?, None));
        }
        let picked = bot
            .remove("newThreadModel")
            .map(|picked| picked.into_owned());
        let fresh = uuid();
        let made = self.with(bot)?.with_thread(&fresh, None, true)?;
        let Some(picked) = picked else {
            return Ok((made, Some(fresh)));
        };
        let mut bot: Fields = serde_json::from_str(made.json.get())?;
        bot.set("newThreadModel", picked);
        Ok((made.with(bot)?, Some(fresh)))
    }

    /// Which conversations were closed by a bot or a person and are not pinned.
    pub fn closed(&self, thread: &str) -> Result<bool, Error> {
        let bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks: Vec<Fields> = serde_json::from_str(bot.get("tasks").unwrap_or("[]"))?;
        let at = self
            .about
            .tasks
            .iter()
            .position(|task| task.thread_id == thread);
        Ok(at.is_some_and(|at| {
            tasks[at].truthy("closedBy") && tasks[at].get("pinned") != Some("true")
        }))
    }

    /// The conversation a request with this key made before.
    pub fn made_by(&self, key: &str) -> Result<Option<String>, Error> {
        let bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks: Vec<Fields> = serde_json::from_str(bot.get("tasks").unwrap_or("[]"))?;
        let key = to_raw_value(key)?;
        let at = tasks
            .iter()
            .position(|task| task.get("creationKey") == Some(key.get()));
        Ok(at.map(|at| self.about.tasks[at].thread_id.clone()))
    }

    /// Whether a turn runs there, and whether it waits for the owner.
    pub fn at_work(&self, thread: &str) -> (bool, bool) {
        let has = |list: &[String]| list.iter().any(|one| one == thread);
        (has(&self.working) || has(&self.checking), has(&self.asking))
    }

    /// One conversation by itself: the main one under the title it was saved with, which a list calls "Main".
    pub fn wire_thread(&self, thread: &str) -> Result<Box<RawValue>, Error> {
        let bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks: Vec<&RawValue> = serde_json::from_str(bot.get("tasks").unwrap_or("[]"))?;
        let threads = &self.about.tasks;
        let at = threads.iter().position(|task| task.thread_id == thread);
        let model = bot.get("modelSelection").unwrap_or("null");
        let task = tasks[at.expect("the caller found the conversation")];
        wire_thread(task.get(), model, None, self.at_work(thread))
    }

    fn word(&self, name: &str) -> String {
        let bot: Result<Fields, _> = serde_json::from_str(self.json.get());
        let word = bot
            .ok()
            .and_then(|bot| serde_json::from_str(bot.get(name)?).ok());
        word.unwrap_or_default()
    }

    pub fn name(&self) -> String {
        self.word("name")
    }

    /// The approval level of a conversation, or of the bot itself.
    pub fn level(&self, thread: Option<&str>) -> Result<&'static str, Error> {
        let bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks: Vec<Fields> = serde_json::from_str(bot.get("tasks").unwrap_or("[]"))?;
        let at = self
            .about
            .tasks
            .iter()
            .position(|task| Some(task.thread_id.as_str()) == thread);
        Ok(at.map_or_else(|| approval_mode(&bot), |at| level(&bot, &tasks[at])))
    }

    /// The bot as bots.json has it.
    pub fn record(&self) -> Result<Value, Error> {
        Ok(serde_json::from_str(self.json.get())?)
    }

    pub fn read_cursor(&self) -> Option<&str> {
        let about = &self.about;
        let open = about
            .tasks
            .iter()
            .find(|task| task.thread_id == about.thread_id)?;
        open.last_read_message_id.as_deref()
    }

    pub fn with_page<'a>(&'a self, page: &Page) -> Result<Fields<'a>, Error> {
        Ok(with_page(self.wire(None)?, page))
    }

    /// The bot as clients see it; with `only`, carrying that conversation alone.
    pub fn wire(&self, only: Option<&str>) -> Result<Fields<'_>, Error> {
        let mut bot: Fields = serde_json::from_str(self.json.get())?;
        let tasks = bot.get("tasks").unwrap_or("[]").to_owned();
        let mode = approval_mode(&bot);
        let granting = bot.get("approvalGrant").is_some_and(|grant| {
            serde_json::from_str::<Fields>(grant)
                .is_ok_and(|grant| grant.get("threadOnly") != Some("true"))
        });
        for key in BOT_PRIVATE {
            bot.remove(key);
        }
        let working = !self.working.is_empty() || !self.checking.is_empty();
        tell_activity(&mut bot, working, !self.asking.is_empty());
        if granting {
            bot.put("approvalMode", &"ask");
            bot.put("autoApprove", &false);
        } else {
            bot.put("approvalMode", &mode);
        }
        let main = self.main_thread();
        bot.put("waitingForTeammates", &false);
        if let Some(main) = main {
            bot.put("mainThreadId", &main);
        }
        if bot.get("avatarUrl").is_none() {
            bot.put("avatarUrl", &());
        }
        let model = bot.get("modelSelection").unwrap_or("null").to_owned();
        let tasks = serde_json::from_str::<Vec<&RawValue>>(&tasks)?
            .into_iter()
            .zip(&self.about.tasks)
            .filter(|(_, about)| only.is_none_or(|only| about.thread_id == only))
            .map(|(task, about)| {
                wire_thread(task.get(), &model, main, self.at_work(&about.thread_id))
            })
            .collect::<Result<Vec<_>, _>>()?;
        bot.put("tasks", &tasks);
        Ok(bot)
    }

    /// This bot as `bot` now says it is, with a main conversation that was put away handed on to the next.
    fn with(&self, mut bot: Fields) -> Result<Self, Error> {
        let read = |bot: &Fields| {
            let json = to_raw_value(bot)?;
            Ok::<_, Error>(Self {
                about: serde_json::from_str(json.get())?,
                json,
                working: self.working.clone(),
                asking: self.asking.clone(),
                checking: self.checking.clone(),
            })
        };
        let next = read(&bot)?;
        next.keep_main(&mut bot);
        read(&bot)
    }

    /// Saves the conversation that is main now, so that a later one never takes its place (`mainThreadToKeep` in
    /// server/main-thread.ts).
    fn keep_main(&self, bot: &mut Fields) {
        #[derive(Serialize)]
        struct Keeps<'a> {
            id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            under: Option<&'a str>,
        }
        let choice = self.about.main_thread_choice.as_deref();
        let Some(id) = self
            .main_thread()
            .filter(|main| self.saved_main() != Some(*main))
        else {
            return;
        };
        let open = self.about.tasks.iter().any(|task| {
            let run = task.routine_run_id.as_ref();
            task.thread_id == id && task.archived_at.is_none() && run.is_none_or(String::is_empty)
        });
        if open {
            bot.put("mainThreadKept", &Keeps { id, under: choice });
        }
    }

    fn saved_main(&self) -> Option<&str> {
        let choice = self.about.main_thread_choice.as_deref();
        let kept = self.about.main_thread_kept.as_ref();
        kept.filter(|kept| kept.under.as_deref() == choice)
            .map(|kept| kept.id.as_str())
            .or(choice)
    }

    fn main_thread(&self) -> Option<&str> {
        let about = &self.about;
        let threads: Vec<_> = about
            .tasks
            .iter()
            .map(|task| Candidate {
                thread: &task.thread_id,
                created: task.created_at,
                asked: task.asked_at,
                archived: task.archived_at.is_some(),
                run: task
                    .routine_run_id
                    .as_ref()
                    .is_some_and(|run| !run.is_empty()),
                opened_by_bot: task.opened_by.is_some(),
            })
            .collect();
        let main = main_thread(&threads, self.saved_main(), &about.thread_id)?.to_owned();
        let task = about.tasks.iter().find(|task| task.thread_id == main)?;
        Some(&task.thread_id)
    }
}

/// The approval level a conversation runs at: its own where it says anything of one, else its bot's.
fn level(bot: &Fields, task: &Fields) -> &'static str {
    let own = task.get("approvalMode").or(task.get("autoApprove"));
    approval_mode(if own.is_some() { task } else { bot })
}

fn approval_mode(bot: &Fields) -> &'static str {
    let modes = ["ask", "edits", "auto", "full", "custom"];
    let named = bot.get("approvalMode").map(|mode| mode.trim_matches('"'));
    let automatic = bot.get("autoApprove") == Some("true");
    match named {
        Some(named) if modes.contains(&named) => {
            modes[modes
                .iter()
                .position(|mode| *mode == named)
                .expect("it is one of them")]
        }
        _ if automatic => "auto",
        Some(_) => "ask",
        None => "full",
    }
}

/// A conversation still unnamed takes its first message's first line (server/thread-title.ts).
fn name_from(task: &mut Fields, text: &str) {
    let unnamed = task
        .get("title")
        .is_some_and(|title| UNTITLED.iter().any(|one| title == format!("\"{one}\"")));
    let pasted = text.contains("<pasted-text");
    if !unnamed
        || pasted
        || task.truthy("titleFromFirstMessage")
        || task.get("titleMode") == Some("\"manual\"")
    {
        return;
    }
    let Some(title) = title_of(text) else {
        return;
    };
    task.put("title", &title);
    task.put("titleFromFirstMessage", &true);
    task.put("titleMode", &"automatic");
}

/// Which of `held` stands at each place once `asked` have traded theirs.
fn reordered(held: &[&str], asked: &[&str]) -> Option<Vec<usize>> {
    let places = asked
        .iter()
        .map(|name| held.iter().position(|one| one == name))
        .collect::<Option<Vec<usize>>>()?;
    let mut slots = places.clone();
    slots.sort_unstable();
    slots.dedup();
    if slots.is_empty() || slots.len() != asked.len() {
        return None;
    }
    let mut order: Vec<usize> = (0..held.len()).collect();
    for (slot, place) in slots.into_iter().zip(places) {
        order[slot] = place;
    }
    Some(order)
}

fn title_of(text: &str) -> Option<String> {
    let line = text.trim().split('\n').next().unwrap_or_default().trim();
    if line.is_empty() {
        return None;
    }
    Some(if line.encode_utf16().count() > 48 {
        let mut units = 0;
        let kept = |c: &char| {
            units += c.len_utf16();
            units <= 47
        };
        format!("{}…", line.chars().take_while(kept).collect::<String>())
    } else {
        line.to_owned()
    })
}

/// What `edit_thread` changes; `archived` is `Some(None)` to bring the conversation back.
#[derive(Default)]
pub struct ThreadEdit {
    pub title: Option<String>,
    pub archived: Option<Option<serde_json::Number>>,
    pub pinned: Option<bool>,
    pub model: Option<ModelPick>,
}

/// The engine, model and effort the owner picked for a conversation; `default` makes them the bot's own too.
pub struct ModelPick {
    pub selection: Selection,
    pub default: bool,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub instance_id: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

fn selection(of: &Fields, name: &str) -> Result<Option<Selection>, Error> {
    let saved = of.get(name).map(serde_json::from_str).transpose()?;
    Ok(saved)
}

/// The bot repeats what its open conversation says of these.
fn mirror(bot: &mut Fields, task: &Fields) {
    for name in ["resumeCursors", "rewound", "pinnedMessageId"] {
        match task.get(name) {
            Some(value) => {
                let value = RawValue::from_string(value.to_owned());
                bot.set(name, value.expect("a member is JSON"));
            }
            None => drop(bot.remove(name)),
        }
    }
}

/// The top row of the bot's list (`nextOpenThread` in packages/phone-protocol/src/thread-list.ts).
fn next_open(tasks: &[Fields]) -> Result<Option<usize>, Error> {
    let number = |task: &Fields, name| -> Result<Option<f64>, Error> {
        Ok(task.get(name).map(serde_json::from_str).transpose()?)
    };
    let mut best: Option<((u8, bool, f64), usize)> = None;
    for (at, task) in tasks.iter().enumerate() {
        if task.truthy("routineRunId") {
            continue;
        }
        let pinned = task.get("pinned") == Some("true");
        let until = number(task, "snoozedUntil")?;
        let snoozed = until.is_some_and(|until| until == 0.0 || until > now());
        let aside = task.truthy("closedBy") || task.truthy("openedBy") || snoozed;
        let list = match task.get("archivedAt") {
            Some(_) => 0,
            None if aside && !pinned => 1,
            None => 2,
        };
        let ordered = number(task, "lastThreadOrderAt")?.or(number(task, "createdAt")?);
        let rank = (list, pinned, ordered.unwrap_or(0.0));
        if best.is_none_or(|(held, _)| rank > held) {
            best = Some((rank, at));
        }
    }
    Ok(best.map(|(_, at)| at))
}

fn tell_activity(shown: &mut Fields, working: bool, asking: bool) {
    let activity = match (working, asking) {
        (_, true) => "waiting-on-you",
        (true, false) => "working",
        (false, false) => "idle",
    };
    shown.put("busy", &working);
    shown.put("activity", &activity);
}

fn wire_thread(
    json: &str,
    model: &str,
    main: Option<&str>,
    (working, asking): (bool, bool),
) -> Result<Box<RawValue>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Title {
        thread_id: String,
        title: Text,
        title_mode: Option<String>,
        title_from_first_message: Option<bool>,
    }
    let mut thread: Fields = serde_json::from_str(json)?;
    let surface_auto =
        thread.get("surfaceSource") == Some("\"auto\"") && thread.get("surface").is_some();
    let snoozed = thread.remove("snoozedUntil");
    for key in THREAD_PRIVATE {
        thread.remove(key);
    }
    tell_activity(&mut thread, working, asking);
    let follows = thread.get("modelSelection").is_none();
    if follows {
        thread.set("modelSelection", RawValue::from_string(model.to_owned())?);
    }
    thread.put("followsBotModel", &follows);
    if surface_auto {
        thread.put("surfaceAuto", &true);
    }
    thread.put("waitingForTeammates", &false);
    if let Some(snoozed) = snoozed {
        let until: f64 = serde_json::from_str(snoozed.get())?;
        if until == 0.0 || until > now() {
            thread.set("snoozedUntil", snoozed.into_owned());
        }
    }
    let title: Title = serde_json::from_str(json)?;
    let automatic = match title.title_mode.as_deref() {
        Some(mode) => mode == "automatic",
        None => {
            title.title_from_first_message == Some(true)
                || UNTITLED.contains(&title.title.0.as_str())
        }
    };
    if automatic && main == Some(&title.thread_id) {
        thread.put("title", &"Main");
    }
    Ok(to_raw_value(&thread)?)
}

/// Who answers in a room of these members (`normalizeGroupDefaultResponder` in server/store.ts).
fn responder(kept: &Value, members: &[&String]) -> Value {
    let member = |name: &str| {
        let named = kept[name].as_str();
        named.filter(|named| members.iter().any(|member| member == named))
    };
    match kept["kind"].as_str() {
        Some(kind @ ("everyone" | "mentions")) => json!({ "kind": kind }),
        Some("auto") => match member("fallbackBotId") {
            Some(bot) => json!({ "kind": "auto", "fallbackBotId": bot }),
            None => json!({ "kind": "auto" }),
        },
        kind => match member("botId").filter(|_| kind == Some("member")) {
            Some(bot) => json!({ "kind": "member", "botId": bot }),
            None => members.first().map_or_else(
                || json!({ "kind": "mentions" }),
                |first| json!({ "kind": "member", "botId": first }),
            ),
        },
    }
}

impl Room {
    pub fn record(&self) -> Result<Value, Error> {
        Ok(serde_json::from_str(self.json.get())?)
    }

    fn without(&self, bot: &str) -> Result<Self, Error> {
        let mut room: Fields = serde_json::from_str(self.json.get())?;
        let members = self.about.member_ids.iter();
        let members: Vec<&String> = members.filter(|member| *member != bot).collect();
        let read = |name: &str| -> Value {
            let kept = room.get(name).and_then(|json| stored::lossy(json).ok());
            kept.unwrap_or_default()
        };
        let responder = responder(&read("defaultResponder"), &members);
        if read("busyBotId") == bot {
            room.put("busyBotId", &());
            room.remove("turnStartedAt");
        }
        room.put("memberIds", &members);
        room.put("defaultResponder", &responder);
        let json = to_raw_value(&room)?;
        Ok(Self {
            about: serde_json::from_str(json.get())?,
            json,
        })
    }

    fn has(&self, thread: &str) -> bool {
        let about = &self.about;
        about.thread_id == thread || about.tasks.iter().any(|task| task.thread_id == thread)
    }

    pub fn thread(&self) -> &str {
        &self.about.thread_id
    }

    pub fn wire<'a>(
        &'a self,
        page: &Page,
        chief_absent: &Option<impl Serialize>,
    ) -> Result<Fields<'a>, Error> {
        let mut room: Fields = serde_json::from_str(self.json.get())?;
        room.remove("installedPackage");
        room.put("busyBotId", &());
        let tasks = room.get("tasks").unwrap_or("[]").to_owned();
        if self.about.dm {
            room.remove("tasks");
        } else {
            let mut tasks: Vec<Fields> = serde_json::from_str(&tasks)?;
            for task in &mut tasks {
                task.put("working", &false);
                task.put("busyBotId", &());
            }
            room.put("tasks", &tasks);
        }
        for key in ["description", "turnTimeoutMinutes"] {
            if room.get(key).is_none() {
                room.put(key, &());
            }
        }
        room.put("usage", &());
        room.put("memberContext", &());
        room.put("working", &false);
        room.put("queue", &json!([]));
        room.put("chiefAbsent", chief_absent);
        Ok(with_page(room, page))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_the_server_died_in_is_found_and_its_session_resumed() {
        let data = std::env::temp_dir().join(format!("omb-cut-{}", crate::engine::uuid()));
        std::fs::create_dir(&data).unwrap();
        let bots = r#"[{"id":"b","threadId":"t","name":"B","tasks":[{"threadId":"t","title":"x","createdAt":1},{"threadId":"u","title":"y","createdAt":2}]}]"#;
        std::fs::write(data.join("bots.json"), bots).unwrap();
        let turn = json!({ "turnId": "1", "asked": "m" });
        let mut roster = Roster::read(&data).unwrap();
        for thread in ["t", "u"] {
            roster.answering(&data, "b", thread, &turn).unwrap();
            roster.opened(&data, "b", thread, ("pi", "s")).unwrap();
        }
        let ended = Ended {
            instance: "pi",
            session: Some("s"),
            usage: None,
            compacted: false,
            unread: true,
            rewind_over: false,
        };
        roster.end_turn(&data, "b", "u", &ended).unwrap();

        let mut roster = Roster::read(&data).unwrap();
        let cut = roster.cut_turns().unwrap();
        assert_eq!(cut, [("b".to_owned(), "t".to_owned(), turn)]);
        roster.cut_told(&data, "b", "t").unwrap();
        let roster = Roster::read(&data).unwrap();
        assert!(roster.cut_turns().unwrap().is_empty());
        let task = &roster.bot("b").unwrap().record().unwrap()["tasks"][0];
        assert_eq!(task["resumeCursors"], json!({ "pi": "s" }));
        assert_eq!(task["lastInstanceId"], "pi");
        assert_eq!(task["unread"], true);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_conversation_adds_up_its_turns_and_forgets_a_summarized_context() {
        let data = std::env::temp_dir().join(format!("omb-usage-{}", crate::engine::uuid()));
        std::fs::create_dir(&data).unwrap();
        let bots = r#"[{"id":"b","threadId":"t","name":"B","tasks":[{"threadId":"t","title":"x","createdAt":1,"usage":{"input":5,"output":1,"costUsd":null,"turns":1}}]}]"#;
        std::fs::write(data.join("bots.json"), bots).unwrap();
        let mut roster = Roster::read(&data).unwrap();
        let turn = Usage {
            input: 100,
            cached: 80,
            output: 10,
            cost: Some(0.5),
            context: Some(60),
            window: Some(1000),
        };
        let mut end = |usage, compacted| {
            let ended = Ended {
                instance: "pi",
                session: None,
                usage,
                compacted,
                unread: false,
                rewind_over: false,
            };
            roster.end_turn(&data, "b", "t", &ended).unwrap();
            roster.bot("b").unwrap().record().unwrap()["tasks"][0]["usage"].clone()
        };
        end(Some(&turn), false);
        let mut told = end(Some(&turn), false);
        let last = json!({ "input": 100, "output": 10, "cachedInput": 80, "costUsd": 0.5 });
        assert_eq!(
            told,
            json!({
                "input": 205, "output": 21, "cachedInput": 160, "costUsd": 1.0, "turns": 3,
                "lastTurn": last, "context": { "tokens": 60, "window": 1000 },
            })
        );
        told.as_object_mut().unwrap().remove("context");
        assert_eq!(end(None, true), told);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_room_goes_on_without_a_deleted_bot() {
        for (kept, left) in [
            (
                json!({ "kind": "member", "botId": "a" }),
                json!({ "kind": "member", "botId": "b" }),
            ),
            (
                json!({ "kind": "member", "botId": "c" }),
                json!({ "kind": "member", "botId": "c" }),
            ),
            (
                json!({ "kind": "auto", "fallbackBotId": "a" }),
                json!({ "kind": "auto" }),
            ),
            (json!({ "kind": "everyone" }), json!({ "kind": "everyone" })),
        ] {
            let json = json!({ "id": "r", "threadId": "t", "memberIds": ["a", "b", "c"], "defaultResponder": kept, "busyBotId": "a", "turnStartedAt": 1 });
            let room = Room {
                about: serde_json::from_value(json.clone()).unwrap(),
                json: to_raw_value(&json).unwrap(),
            };
            let room: Value = serde_json::from_str(room.without("a").unwrap().json.get()).unwrap();
            let left = json!({ "id": "r", "threadId": "t", "memberIds": ["b", "c"], "defaultResponder": left, "busyBotId": null });
            assert_eq!(room, left);
        }
    }

    #[test]
    fn a_new_default_model_moves_no_conversations_level() {
        let json = r#"{"id":"b","threadId":"t","name":"B","approvalMode":"ask","alwaysAllow":["k"],"modelSelection":{"instanceId":"pi","model":"a/m"},"newThreadModel":{"instanceId":"pi","model":"a/x"},"tasks":[{"threadId":"t","title":"x","createdAt":1},{"threadId":"u","title":"y","createdAt":2,"approvalMode":"full","modelSelection":{"instanceId":"pi","model":"a/m"}}]}"#;
        let bot = Bot {
            about: serde_json::from_str(json).unwrap(),
            json: RawValue::from_string(json.into()).unwrap(),
            working: Vec::new(),
            checking: Vec::new(),
            asking: Vec::new(),
        };
        let pick = |default| ThreadEdit {
            model: Some(ModelPick {
                selection: Selection {
                    instance_id: "pi".into(),
                    model: "a/new".into(),
                    effort: None,
                    variant: None,
                },
                default,
            }),
            ..ThreadEdit::default()
        };
        let new = json!({ "instanceId": "pi", "model": "a/new" });
        let record = bot.edited("u", &pick(true)).unwrap().record().unwrap();
        assert_eq!(record["modelSelection"], new);
        assert!(record.get("newThreadModel").is_none());
        assert_eq!(record["tasks"][0]["approvalMode"], "ask");
        assert_eq!(record["tasks"][0]["alwaysAllow"], json!(["k"]));
        assert_eq!(record["tasks"][1]["approvalMode"], "full");
        assert!(record["tasks"][1].get("modelSelection").is_none());

        let picked = bot.edited("t", &pick(false)).unwrap();
        let record = picked.record().unwrap();
        assert_eq!(record["modelSelection"]["model"], "a/m");
        assert_eq!(record["newThreadModel"], new);
        assert_eq!(record["tasks"][0]["modelSelection"], new);
        let next = picked.with_thread("n", None, true).unwrap();
        assert_eq!(next.record().unwrap()["tasks"][0]["modelSelection"], new);
    }

    #[test]
    fn a_bot_left_without_its_open_conversation_shows_the_top_of_its_list() {
        let json = r#"{"id":"b","threadId":"a","name":"B","tasks":[{"threadId":"a","title":"x","createdAt":9},{"threadId":"old","title":"x","createdAt":1},{"threadId":"new","title":"x","createdAt":5,"unread":true},{"threadId":"closed","title":"x","createdAt":8,"closedBy":{}},{"threadId":"away","title":"x","createdAt":8,"archivedAt":8}]}"#;
        let bot = Bot {
            about: serde_json::from_str(json).unwrap(),
            json: RawValue::from_string(json.into()).unwrap(),
            working: Vec::new(),
            checking: Vec::new(),
            asking: Vec::new(),
        };
        let shown = |gone: &[&str]| {
            let gone: Vec<String> = gone.iter().map(|id| (*id).to_owned()).collect();
            let (left, fresh) = bot.without(&gone).unwrap();
            (left.about.thread_id.clone(), left.about.tasks.len(), fresh)
        };
        assert_eq!(shown(&["old"]), ("a".into(), 4, None));
        assert_eq!(shown(&["a"]), ("new".into(), 4, None));
        assert_eq!(shown(&["a", "new", "old"]), ("closed".into(), 2, None));
        assert_eq!(
            shown(&["a", "new", "old", "closed"]),
            ("away".into(), 1, None)
        );
        let (open, count, fresh) = shown(&["a", "new", "old", "closed", "away"]);
        assert_eq!((Some(open), count), (fresh, 1));
    }

    #[test]
    fn a_main_conversation_put_away_hands_on_and_does_not_take_it_back() {
        let json = r#"{"id":"b","threadId":"old","name":"B","tasks":[{"threadId":"old","title":"x","createdAt":1},{"threadId":"next","title":"y","createdAt":2}]}"#;
        let bot = Bot {
            about: serde_json::from_str(json).unwrap(),
            json: RawValue::from_string(json.into()).unwrap(),
            working: Vec::new(),
            checking: Vec::new(),
            asking: Vec::new(),
        };
        assert_eq!(bot.main_thread(), Some("old"));
        let away = bot
            .changed("old", |_, task| task.put("archivedAt", &5))
            .unwrap();
        assert_eq!(away.main_thread(), Some("next"));
        let back = away
            .changed("old", |_, task| drop(task.remove("archivedAt")))
            .unwrap();
        assert_eq!(back.main_thread(), Some("next"));
    }

    #[test]
    fn a_new_conversation_opens_clean_and_leaves_the_main_one_in_place() {
        let json = r#"{"id":"b","threadId":"old","name":"B","autoApprove":false,"approvalMode":"ask","resumeCursors":{"pi":"s"},"rewound":true,"pinnedMessageId":"m","tasks":[{"threadId":"old","title":"x","createdAt":1}]}"#;
        let bot = Bot {
            about: serde_json::from_str(json).unwrap(),
            json: RawValue::from_string(json.into()).unwrap(),
            working: Vec::new(),
            checking: Vec::new(),
            asking: Vec::new(),
        };
        let opened = bot.with_thread("new", Some("key"), true).unwrap();
        let record = opened.record().unwrap();
        assert_eq!(record["threadId"], "new");
        assert_eq!(record["resumeCursors"], json!({}));
        assert!(record.get("rewound").is_none() && record.get("pinnedMessageId").is_none());
        assert_eq!(record["mainThreadKept"], json!({ "id": "old" }));
        assert_eq!(record["tasks"][0]["approvalMode"], "ask");
        assert_eq!(record["tasks"][1]["threadId"], "old");
        assert_eq!(opened.made_by("key").unwrap().as_deref(), Some("new"));
        assert_eq!(opened.made_by("other").unwrap(), None);

        let aside = bot.with_thread("new", None, false).unwrap();
        let record = aside.record().unwrap();
        assert_eq!(record["threadId"], "old");
        assert_eq!(record["rewound"], true);
    }
}
