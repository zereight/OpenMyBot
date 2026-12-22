//! What a deleted conversation kept on disk outside its transcript (server/host/delete-leftovers.ts). Security: a file
//! goes only when it is provably this conversation's. Nothing is reached through a link, and an upload or a session
//! that anything remaining still names stays, as does every upload while what uses them cannot be read.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regress::Regex;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;

use crate::engine;
use crate::messages::{Error, Messages};
use crate::stored;

const LOG_MAX: u64 = 64 * 1024 * 1024;

static UPLOAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"attachments(?:/|\\)+([A-Za-z0-9][\w.-]{0,200})").expect("a fixed pattern compiles")
});

/// Noted while the conversation is still there.
pub struct Leftovers {
    thread: String,
    uploads: BTreeSet<String>,
    session_files: BTreeSet<PathBuf>,
    session_folders: Vec<PathBuf>,
}

fn real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

/// Whether `path` is inside `root` with every folder between them a real folder.
fn plainly_under(root: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<Component> = rest.components().collect();
    let plain = |part: &Component| matches!(part, Component::Normal(_));
    if parts.is_empty() || !parts.iter().all(plain) {
        return false;
    }
    let mut at = root.to_owned();
    parts[..parts.len() - 1].iter().all(|part| {
        at.push(part);
        real_folder(&at)
    })
}

fn remove_under(root: &Path, path: &Path) {
    if !plainly_under(root, path) {
        return;
    }
    let gone = match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    if let Err(error) = gone
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!(
            "omb-server: a deleted conversation's {} stayed behind: {error}",
            path.display()
        );
    }
}

fn children(folder: &Path) -> Vec<PathBuf> {
    let found = fs::read_dir(folder).into_iter().flatten().flatten();
    found.map(|entry| entry.path()).collect()
}

fn cursors(record: &Value) -> impl Iterator<Item = &str> {
    let kept = record["resumeCursors"].as_object().into_iter().flatten();
    kept.filter_map(|(_, cursor)| cursor.as_str())
}

fn logged_sessions(data: &Path, thread: &str) -> Vec<PathBuf> {
    let log = data.join("events").join(format!("{thread}.ndjson"));
    let small =
        fs::symlink_metadata(&log).is_ok_and(|found| found.is_file() && found.len() <= LOG_MAX);
    let text = small.then(|| fs::read(&log).ok()).flatten();
    let text = String::from_utf8_lossy(text.as_deref().unwrap_or_default()).into_owned();
    text.lines()
        .filter(|line| line.contains("\"session.started\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "session.started" && event["threadId"] == thread)
        .filter_map(|event| event["sessionId"].as_str().map(PathBuf::from))
        .collect()
}

/// The checkouts the Node server made for conversations, which take git to remove.
pub fn has_worktree(data: &Path, thread: &str) -> Result<bool, Error> {
    match fs::read_to_string(data.join("worktrees/registry.json")) {
        Ok(text) => {
            let known: Value = serde_json::from_str(&text)?;
            Ok(known.get(thread).is_some())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::File(error)),
    }
}

/// Why no bot can be deleted here: it may have a computer of its own, which would go on running and costing.
pub fn own_computer(data: &Path) -> Result<Option<&'static str>, Error> {
    let config = stored::read(data, "config.json")?.unwrap_or_else(|| "{}".into());
    let config: Value = stored::lossy(&config)?;
    let set = |name: &str| config[name].as_object().is_some_and(|set| !set.is_empty());
    let own = set("box")
        || set("vps")
        || config["localVm"]["mode"] == "per-bot"
        || data.join("boat-sign-in.json").exists();
    Ok(own.then_some("a bot may have a computer of its own here, which omb-server cannot remove"))
}

impl Leftovers {
    /// `bot` as bots.json has it; `rows` the conversation's messages.
    pub fn note<'a>(
        data: &Path,
        bot: &Value,
        thread: &str,
        rows: impl Iterator<Item = &'a str>,
    ) -> Self {
        let mut uploads = BTreeSet::new();
        for row in rows {
            for found in UPLOAD.find_iter(row) {
                let name = &row[found.group(1).expect("the pattern has one group")];
                uploads.insert(name.to_owned());
            }
        }
        let tasks = bot["tasks"].as_array().into_iter().flatten();
        let records = tasks
            .chain([bot])
            .filter(|record| record["threadId"] == thread);
        let mut session_files: BTreeSet<PathBuf> =
            records.flat_map(cursors).map(PathBuf::from).collect();
        session_files.extend(logged_sessions(data, thread));
        let config = fs::read_to_string(data.join("config.json")).unwrap_or_default();
        let config: Value = serde_json::from_str(&config).unwrap_or_default();
        let engines = config["instances"].as_object().into_iter().flatten();
        let mut engines: BTreeSet<&str> = engines.map(|(name, _)| name.as_str()).collect();
        engines.insert("pi");
        let id = bot["id"].as_str().unwrap_or_default();
        Self {
            thread: thread.to_owned(),
            uploads,
            session_files,
            session_folders: engines
                .into_iter()
                .map(|engine| engine::session_dir(data, engine, id, thread))
                .collect(),
        }
    }
}

/// Removes them, once the conversations are gone from bots.json and messages.db.
pub fn remove(data: &Path, messages: &Messages, gone: &[Leftovers]) {
    for one in gone {
        let thread = &one.thread;
        for name in [
            format!("messages-{thread}.json"),
            format!("messages-{thread}.json.imported"),
            format!("events/{thread}.ndjson"),
            format!("native/{thread}.ndjson"),
        ] {
            remove_under(data, &data.join(name));
        }
        for bot in children(&data.join("box-uploads")) {
            remove_under(data, &bot.join(thread));
        }
        for bot in children(&data.join("workspaces")) {
            let note = format!("memory/threads/{thread}.md");
            remove_under(data, &bot.join(note));
        }
    }
    if let Err(error) = remove_sessions(data, gone) {
        eprintln!("omb-server: a deleted conversation's engine sessions stayed behind: {error}");
    }
    let uploads: BTreeSet<&str> = gone
        .iter()
        .flat_map(|one| one.uploads.iter().map(String::as_str))
        .collect();
    if let Err(error) = remove_uploads(data, messages, uploads) {
        eprintln!("omb-server: a deleted conversation's uploads stayed behind: {error}");
    }
    if let Err(error) = forget_inbox_lines(data, gone) {
        eprintln!("omb-server: a deleted conversation's inbox lines stayed behind: {error}");
    }
}

/// What a deleted bot kept as a whole (`deleteBot` in server/store.ts and `removeBot` in
/// server/host/delete-leftovers.ts). What its conversations made in task-workspaces stays, as on the Node server.
pub fn remove_bot(data: &Path, bot: &str) {
    for name in [
        format!("workspaces/{bot}"),
        format!("memory-journal/{bot}.ndjson"),
        format!("skill-state/{bot}"),
        format!("bots/{bot}"),
        format!("checkpoints/{bot}"),
        format!("box-uploads/{bot}"),
    ] {
        remove_under(data, &data.join(name));
    }
}

fn remove_sessions(data: &Path, gone: &[Leftovers]) -> Result<(), Error> {
    let bots = stored::read(data, "bots.json")?.ok_or_else(|| missing("bots.json"))?;
    let bots: Vec<Value> = serde_json::from_str(&bots)?;
    let tasks = bots.iter().flat_map(|bot| {
        let tasks = bot["tasks"].as_array().into_iter().flatten();
        tasks.chain([bot])
    });
    let resumed: Vec<PathBuf> = tasks.flat_map(cursors).map(PathBuf::from).collect();
    let person = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".pi/agent"));
    for one in gone {
        for folder in &one.session_folders {
            if !resumed.iter().any(|session| session.starts_with(folder)) {
                remove_under(data, folder);
            }
        }
        for file in &one.session_files {
            let session = file.extension().is_some_and(|kind| kind == "jsonl")
                && fs::symlink_metadata(file).is_ok_and(|found| found.is_file());
            if let Some(person) = &person
                && session
                && !resumed.contains(file)
            {
                remove_under(person, file);
            }
        }
    }
    Ok(())
}

fn missing(name: &str) -> Error {
    Error::File(io::Error::new(io::ErrorKind::NotFound, name.to_owned()))
}

/// Everything beside the transcripts that may name an upload: the folder's own records and people's pictures.
fn records(data: &Path) -> Result<Vec<String>, Error> {
    let mut files: Vec<PathBuf> = fs::read_dir(data)
        .map_err(Error::File)?
        .map(|entry| entry.map(|entry| entry.path()).map_err(Error::File))
        .collect::<Result<_, _>>()?;
    files.retain(|file| file.extension().is_some_and(|kind| kind == "json") && file.is_file());
    let people = children(&data.join("people"));
    let people = people.into_iter().map(|person| person.join("profile.json"));
    files.extend(people.filter(|file| file.exists()));
    let read = |file: &PathBuf| fs::read(file).map_err(Error::File);
    files
        .iter()
        .map(|file| Ok(String::from_utf8_lossy(&read(file)?).into_owned()))
        .collect()
}

/// Drops from `names` what a message after `after` or a waiting one names. Returns the last row read.
fn drop_named(
    database: &Connection,
    names: &mut BTreeSet<&str>,
    after: i64,
) -> Result<i64, rusqlite::Error> {
    let mut last = after;
    let mut rows = database.prepare("SELECT rowid, json FROM messages WHERE rowid > ?")?;
    let mut rows = rows.query([after])?;
    while let Some(row) = rows.next()? {
        last = last.max(row.get(0)?);
        let json = row.get_ref(1)?.as_str_or_null()?.unwrap_or_default();
        names.retain(|name| !json.contains(name));
    }
    let waiting = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chat_followups'";
    let waiting: Option<i64> = database
        .query_row(waiting, [], |row| row.get(0))
        .optional()?;
    if waiting.is_some() {
        let mut rows = database.prepare("SELECT payload FROM chat_followups")?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let payload = row.get_ref(0)?.as_str_or_null()?.unwrap_or_default();
            names.retain(|name| !payload.contains(name));
        }
    }
    Ok(last)
}

/// The long pass over every transcript reads beside the server; only what was written meanwhile is read again with
/// nobody else writing.
fn remove_uploads(
    data: &Path,
    messages: &Messages,
    mut names: BTreeSet<&str>,
) -> Result<(), Error> {
    let uploads = data.join("attachments");
    let there = |name: &str| {
        let path = uploads.join(name);
        plainly_under(data, &path) && fs::symlink_metadata(path).is_ok_and(|found| found.is_file())
    };
    let unkept = |names: &mut BTreeSet<&str>| -> Result<(), Error> {
        names.retain(|name| !name.contains("..") && there(name));
        if !names.is_empty() {
            let records = records(data)?;
            names.retain(|name| !records.iter().any(|record| record.contains(name)));
        }
        Ok(())
    };
    unkept(&mut names)?;
    if names.is_empty() {
        return Ok(());
    }
    let beside =
        Connection::open_with_flags(data.join("messages.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let last = drop_named(&beside, &mut names, 0)?;
    drop(beside);
    messages.write(|database| {
        drop_named(database, &mut names, last)?;
        unkept(&mut names)?;
        for name in &names {
            remove_under(data, &uploads.join(name));
            remove_under(data, &data.join("attachment-originals").join(name));
            for bot in children(&data.join("box-uploads")) {
                for thread in children(&bot) {
                    remove_under(data, &thread.join(name));
                }
            }
        }
        Ok(())
    })
}

/// What the Inbox said of them (`thread.deleted` in server/host/place-inbox.ts).
fn forget_inbox_lines(data: &Path, gone: &[Leftovers]) -> Result<(), Error> {
    let Some(text) = stored::read(data, "place-inbox.json")? else {
        return Ok(());
    };
    let mut inbox: Value = serde_json::from_str(&text)?;
    let Some(lines) = inbox["lines"].as_array_mut() else {
        return Ok(());
    };
    let before = lines.len();
    lines.retain(|line| !gone.iter().any(|one| line["threadId"] == *one.thread));
    if lines.len() == before {
        return Ok(());
    }
    stored::write(data, "place-inbox.json", &format!("{inbox}\n"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_what_nothing_else_names_goes_and_no_link_is_followed() {
        let data = std::env::temp_dir().join(format!("omb-left-{}", engine::uuid()));
        let outside = std::env::temp_dir().join(format!("omb-outside-{}", engine::uuid()));
        let write = |path: PathBuf| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        write(outside.join("t.md"));
        for name in ["mine.png", "shared.png", "queued.png", "face.png"] {
            write(data.join("attachments").join(name));
        }
        write(data.join("workspaces/b/memory/threads/t.md"));
        fs::create_dir_all(data.join("workspaces/c/memory")).unwrap();
        std::os::unix::fs::symlink(&outside, data.join("workspaces/c/memory/threads")).unwrap();
        let bot = json!({ "id": "b", "threadId": "u", "avatarUrl": "/api/attachments/face.png", "tasks": [] });
        fs::write(data.join("bots.json"), json!([bot]).to_string()).unwrap();
        let database = Connection::open(data.join("messages.db")).unwrap();
        database
            .execute_batch(
                r#"CREATE TABLE messages (thread_id TEXT, id TEXT, json TEXT);
                   CREATE TABLE chat_followups (thread_id TEXT, payload TEXT);
                   INSERT INTO messages VALUES ('u', 'm', '{"text":"/api/attachments/shared.png"}');
                   INSERT INTO chat_followups VALUES ('u', '{"text":"/api/attachments/queued.png"}');"#,
            )
            .unwrap();
        drop(database);
        let said = "attachments/mine.png attachments/shared.png attachments/queued.png attachments/face.png attachments/../bots.json";
        let left = Leftovers::note(&data, &bot, "t", [said].into_iter());
        remove(&data, &Messages::open(&data, true).unwrap(), &[left]);

        assert!(!data.join("attachments/mine.png").exists());
        for name in ["shared.png", "queued.png", "face.png"] {
            assert!(data.join("attachments").join(name).exists(), "{name}");
        }
        assert!(data.join("bots.json").exists());
        assert!(!data.join("workspaces/b/memory/threads/t.md").exists());
        assert!(outside.join("t.md").exists());
        fs::remove_dir_all(data).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn a_deleted_bot_takes_its_own_folders_and_nothing_a_link_names() {
        let data = std::env::temp_dir().join(format!("omb-bot-{}", engine::uuid()));
        let write = |name: &str| {
            let path = data.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        };
        let left = [
            "workspaces/c/MEMORY.md",
            "task-workspaces/b/t/made.txt",
            "kept/x",
        ];
        for name in left {
            write(name);
        }
        for name in [
            "workspaces/b/MEMORY.md",
            "bots/b/SOUL.md",
            "memory-journal/b.ndjson",
        ] {
            write(name);
        }
        std::os::unix::fs::symlink(data.join("kept"), data.join("workspaces/b/link")).unwrap();
        std::os::unix::fs::symlink(data.join("kept"), data.join("checkpoints")).unwrap();
        write("kept/b/x");
        remove_bot(&data, "b");
        for name in ["workspaces/b", "bots/b", "memory-journal/b.ndjson"] {
            assert!(!data.join(name).exists(), "{name}");
        }
        for name in left.into_iter().chain(["kept/b/x"]) {
            assert!(data.join(name).exists(), "{name}");
        }
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_path_through_a_link_or_out_of_the_folder_is_not_plainly_under_it() {
        let root = std::env::temp_dir().join(format!("omb-under-{}", engine::uuid()));
        fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        assert!(plainly_under(&root, &root.join("real/x")));
        for path in ["link/x", "../x", "real/../../x", ""] {
            assert!(!plainly_under(&root, &root.join(path)), "{path}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
