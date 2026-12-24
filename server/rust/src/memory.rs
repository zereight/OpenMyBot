//! A bot's memory as the owner reads and edits it, with the history of who changed what (server/memory-store.ts,
//! server/memory-journal.ts and server/routes/bot-memory.ts). The history lies outside the bot's own folder, so the bot
//! it is about cannot rewrite it.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use hyper::StatusCode;
use omb_gate::json::{cut_at, is_js_space, utf16_len};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::engine::{private_dir, uuid};
use crate::held::{Held, uri_component};
use crate::messages::Error;
use crate::prompt;
use crate::replies;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::sessions::{local_time, now};
use crate::stored;

pub const INDEX: &str = "MEMORY.md";
const FILE_MAX: usize = 256 * 1024;
const DIFF_MAX: usize = 8_000;
const BEFORE_MAX: usize = 512 * 1024;
const JOURNAL_READ: u64 = 8 * 1024 * 1024;
const JOURNAL_MAX: u64 = 32 * 1024 * 1024;
const JOURNAL_ROWS: usize = 500;
const TABLE_MAX: usize = 4_000_000;
const CONTEXT: usize = 2;
const LEARNED: &str = "profile-learned.json";
static LEARNING: Mutex<()> = Mutex::new(());
const REMOVED_MAX: usize = 500;
const NOT_HERE: &str = "a conversation's notes are at /memory/thread/<thread id>";

#[derive(Debug, PartialEq)]
pub enum Look {
    Overview,
    Capacity,
    File,
    Journal,
    Thread(String),
    Upkeep,
}

pub enum Edit {
    /// The file is in the body, or in the address when it is deleted.
    Save,
    Delete(String),
    SaveThread(String),
    DeleteThread(String),
    Revert(String),
    Open,
}

/// Each bot's memory as last seen, by file: what differs from it was changed outside the app or by the turn just over.
#[derive(Default)]
pub struct Memory(Mutex<HashMap<String, BTreeMap<String, String>>>);

pub struct By<'a> {
    actor: &'a str,
    via: &'a str,
    thread: Option<&'a str>,
}

impl<'a> By<'a> {
    /// A bot's own tool, in one of its conversations.
    pub fn bot(tool: &'a str, thread: &'a str) -> Self {
        let (actor, via, thread) = ("bot", tool, Some(thread));
        Self { actor, via, thread }
    }
}

const OWNER: By<'static> = By {
    actor: "person",
    via: "ui",
    thread: None,
};

struct Doc {
    path: String,
    text: String,
    exists: bool,
}

fn hash(text: &str) -> String {
    let digest = Sha256::digest(text);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Doc {
    fn wire(&self) -> Value {
        json!({ "path": self.path, "text": self.text, "hash": hash(&self.text), "exists": self.exists })
    }

    fn found(&self) -> Option<&str> {
        self.exists.then_some(&self.text)
    }
}

fn no_file(why: String) -> Refused {
    let body = json!({ "error": why, "code": "path" });
    Refused::Told(StatusCode::BAD_REQUEST, body)
}

fn failed(error: std::io::Error) -> Refused {
    Refused::Failed(Error::File(error))
}

/// Security: only these shapes name a memory file; anything else would read or write any file at all.
fn is_memory(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    match parts[..] {
        [INDEX] => true,
        ["memory", name] | ["memory", "log", name] => prompt::is_topic(name),
        ["memory", "threads", name] => is_thread_notes(name),
        _ => false,
    }
}

fn is_thread_notes(name: &str) -> bool {
    let kept = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    name.strip_suffix(".md")
        .is_some_and(|id| (1..=128).contains(&id.len()) && id.bytes().all(kept))
}

fn is_threads(path: &str) -> bool {
    path.starts_with("memory/threads/") && is_memory(path)
}

/// Where the memory file is. Security: a bot can make its memory folder or a file in it a link to anywhere, so neither
/// is followed out of its folder.
fn locate(folder: &Path, path: &str) -> Result<PathBuf, Refused> {
    let shown = Value::from(path);
    if !is_memory(path) {
        return Err(no_file(format!(
            "not a memory file: {shown} — use MEMORY.md, memory/<topic>.md or memory/log/<day>.md"
        )));
    }
    let file = folder.join(path);
    let Ok(root) = folder.canonicalize() else {
        return Ok(file);
    };
    let mut above = file.ancestors().skip(1);
    let above = above
        .find(|above| above.exists())
        .expect("the folder itself is there");
    if !above.canonicalize().map_err(failed)?.starts_with(root) {
        return Err(no_file(format!(
            "memory path escapes the workspace: {shown}"
        )));
    }
    if fs::symlink_metadata(&file).is_ok_and(|found| found.is_symlink()) {
        return Err(no_file(format!(
            "memory file is a link, not a file: {shown}"
        )));
    }
    Ok(file)
}

fn read(folder: &Path, path: &str) -> Result<Doc, Refused> {
    let (text, exists) = match fs::read(locate(folder, path)?) {
        Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), true),
        Err(error) if error.kind() == ErrorKind::NotFound => (String::new(), false),
        Err(error) => return Err(failed(error)),
    };
    let path = path.to_owned();
    Ok(Doc { path, text, exists })
}

/// How much of MEMORY.md there is, and how much of it a conversation loads.
fn capacity(raw: &str) -> Value {
    let count = |text: &str| match text {
        "" => 0,
        text => text.split('\n').count(),
    };
    let mut loaded = raw
        .split('\n')
        .take(prompt::MAX_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if loaded.len() > prompt::MAX_BYTES {
        let head = String::from_utf8_lossy(&loaded.as_bytes()[..prompt::MAX_BYTES]).into_owned();
        loaded = head.trim_end_matches('\u{fffd}').to_owned();
    }
    let truncated = loaded.len() < raw.len();
    json!({
        "lines": count(raw), "bytes": raw.len(), "maxLines": prompt::MAX_LINES, "maxBytes": prompt::MAX_BYTES,
        "loadedLines": count(&loaded), "loadedBytes": loaded.len(), "truncated": truncated,
    })
}

/// The memory files of a folder, never a link.
fn listed(folder: &Path, inside: &str) -> Vec<(String, fs::Metadata)> {
    let entries = fs::read_dir(folder.join(inside)).into_iter().flatten();
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let found = entry.metadata().ok()?;
            (prompt::is_topic(&name) && found.is_file()).then_some((name, found))
        })
        .collect()
}

fn files(folder: &Path, inside: &str) -> Vec<Value> {
    let mut files: Vec<(f64, String, u64)> = listed(folder, inside)
        .into_iter()
        .map(|(name, found)| {
            let modified = found.modified().ok();
            let since = modified.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
            let at = since.map_or(0.0, |since| (since.as_secs_f64() * 1000.0).round());
            (at, name, found.len())
        })
        .collect();
    files.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let files = files.into_iter().map(|(at, name, bytes)| {
        json!({ "path": format!("{inside}/{name}"), "name": name, "bytes": bytes, "modifiedAt": at as u64 })
    });
    files.collect()
}

fn overview(folder: &Path, bot: &str) -> Result<Value, Refused> {
    let index = read(folder, INDEX)?;
    let mut load = capacity(&index.text);
    load["hash"] = hash(&index.text).into();
    Ok(json!({
        "botId": bot, "workspacePath": folder.to_string_lossy(), "index": load,
        "topics": files(folder, "memory"), "logs": files(folder, "memory/log"),
    }))
}

fn lines(text: &str) -> Vec<&str> {
    match text.strip_suffix('\n').unwrap_or(text) {
        "" if text.is_empty() => Vec::new(),
        text => text.split('\n').collect(),
    }
}

/// Which lines stay (' '), go ('-') and come ('+').
fn script<'a>(before: &[&'a str], after: &[&'a str]) -> Vec<(char, &'a str)> {
    let shared = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let mut steps: Vec<_> = before[..shared].iter().map(|line| (' ', *line)).collect();
    let (a, b) = (&before[shared..], &after[shared..]);
    let (mut i, mut j) = (0, 0);
    if a.len() * b.len() <= TABLE_MAX {
        let wide = b.len() + 1;
        let mut table = vec![0u32; (a.len() + 1) * wide];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                table[i * wide + j] = if a[i] == b[j] {
                    table[(i + 1) * wide + j + 1] + 1
                } else {
                    table[(i + 1) * wide + j].max(table[i * wide + j + 1])
                };
            }
        }
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                steps.push((' ', a[i]));
                (i, j) = (i + 1, j + 1);
            } else if table[(i + 1) * wide + j] >= table[i * wide + j + 1] {
                steps.push(('-', a[i]));
                i += 1;
            } else {
                steps.push(('+', b[j]));
                j += 1;
            }
        }
    }
    steps.extend(a[i..].iter().map(|line| ('-', *line)));
    steps.extend(b[j..].iter().map(|line| ('+', *line)));
    steps
}

/// A unified diff, and how many lines came and went.
fn diff(before: &str, after: &str, path: &str) -> (String, usize, usize) {
    let steps = script(&lines(before), &lines(after));
    let count = |tag| steps.iter().filter(|step| step.0 == tag).count();
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for at in (0..steps.len()).filter(|at| steps[*at].0 != ' ') {
        match hunks.last_mut() {
            Some((_, last)) if at - *last <= CONTEXT * 2 + 1 => *last = at,
            _ => hunks.push((at, at)),
        }
    }
    let mut out = vec![format!("--- a/{path}"), format!("+++ b/{path}")];
    let old = |steps: &[(char, &str)]| steps.iter().filter(|step| step.0 != '+').count();
    let new = |steps: &[(char, &str)]| steps.iter().filter(|step| step.0 != '-').count();
    for (first, last) in hunks {
        let start = first.saturating_sub(CONTEXT);
        let hunk = &steps[start..(last + CONTEXT + 1).min(steps.len())];
        let side = |count: usize, above: usize| {
            format!("{},{count}", if count > 0 { above + 1 } else { above })
        };
        out.push(format!(
            "@@ -{} +{} @@",
            side(old(hunk), old(&steps[..start])),
            side(new(hunk), new(&steps[..start]))
        ));
        out.extend(hunk.iter().map(|(tag, line)| format!("{tag}{line}")));
    }
    let mut text = out.join("\n");
    if utf16_len(&text) > DIFF_MAX {
        text = format!("{}\n… (diff cut here)", cut_at(&text, DIFF_MAX));
    }
    (text, count('+'), count('-'))
}

fn journal_file(data: &Path, bot: &str) -> PathBuf {
    data.join("memory-journal").join(format!("{bot}.ndjson"))
}

/// The last `most` bytes of the file, from the first line that is whole.
fn tail(file: &Path, most: u64) -> std::io::Result<String> {
    let mut file = fs::File::open(file)?;
    let skipped = file.metadata()?.len().saturating_sub(most);
    file.seek(SeekFrom::Start(skipped))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(match text.split_once('\n') {
        Some((_, whole)) if skipped > 0 => whole.to_owned(),
        None if skipped > 0 => String::new(),
        _ => text,
    })
}

/// The newest changes first.
fn journal(data: &Path, bot: &str, limit: usize) -> Vec<Value> {
    let text = tail(&journal_file(data, bot), JOURNAL_READ).unwrap_or_default();
    let is_change = |row: &Value| {
        row["at"].is_number()
            && ["id", "path", "kind"]
                .iter()
                .all(|name| row[*name].is_string())
    };
    text.split('\n')
        .rev()
        .filter_map(|line| stored::lossy(line).ok())
        .filter(is_change)
        .take(limit)
        .collect()
}

fn keep(data: &Path, bot: &str, row: &Value) -> Result<(), Error> {
    let file = journal_file(data, bot);
    let written = private_dir(&data.join("memory-journal")).and_then(|()| {
        let mut options = OpenOptions::new();
        let mut to = options.append(true).create(true).mode(0o600).open(&file)?;
        to.write_all(format!("{row}\n").as_bytes())?;
        to.metadata()
    });
    if written.map_err(Error::File)?.len() > JOURNAL_MAX {
        let kept = tail(&file, JOURNAL_READ).map_err(Error::File)?;
        stored::write(data, &format!("memory-journal/{bot}.ndjson"), &kept)?;
    }
    Ok(())
}

/// Adds the change to the history. A history that cannot be written never undoes the change it tells of.
fn record(
    data: &Path,
    bot: &str,
    path: &str,
    (before, after): (Option<&str>, Option<&str>),
    by: &By<'_>,
) -> Option<Value> {
    if before == after {
        return None;
    }
    let held = match Held::read(data) {
        Ok(held) => held,
        Err(why) => {
            eprintln!("omb-server: a memory change of {bot} is not in its history: {why}");
            return None;
        }
    };
    let kind = match (before, after) {
        (None, _) => "created",
        (_, None) => "deleted",
        _ => "edited",
    };
    let masked = before.map(|before| held.redact(before));
    let lost = if before.is_some_and(|before| before.len() > BEFORE_MAX) {
        Some("The earlier version was too large to keep, so this change cannot be reverted.")
    } else if masked.as_deref() != before {
        Some(
            "The earlier version contained sensitive text that was hidden, so it cannot be restored exactly.",
        )
    } else {
        None
    };
    let (diff, added, removed) = diff(before.unwrap_or_default(), after.unwrap_or_default(), path);
    let mut row = json!({
        "id": uuid(), "at": now() as u64, "botId": bot, "path": path, "actor": by.actor, "via": by.via, "kind": kind,
        "beforeHash": before.map(hash), "afterHash": after.map(hash),
        "before": masked.filter(|masked| masked.len() <= BEFORE_MAX), "diff": held.redact(&diff),
        "added": added, "removed": removed, "canRevert": lost.is_none(),
    });
    if let Some(thread) = by.thread {
        row["threadId"] = thread.into();
    }
    if let Some(why) = lost {
        row["revertUnavailableReason"] = why.into();
    }
    if let Err(error) = keep(data, bot, &row) {
        eprintln!("omb-server: a memory change of {bot} is not in its history: {error}");
    }
    Some(row)
}

fn write(data: &Path, folder: &Path, path: &str, text: &str) -> Result<Doc, Refused> {
    let file = locate(folder, path)?;
    let held = Held::read(data).map_err(|why| {
        Refused::Asked(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{why}; nothing was saved"),
        )
    })?;
    let text = held.redact(text);
    if text.len() > FILE_MAX {
        let why = format!(
            "memory files are capped at {}KB — move longer notes into memory/<topic>.md files",
            FILE_MAX / 1024
        );
        let body = json!({ "error": why, "code": "too-large" });
        return Err(Refused::Told(StatusCode::PAYLOAD_TOO_LARGE, body));
    }
    private_dir(file.parent().expect("a memory file is in a folder")).map_err(failed)?;
    locate(folder, path)?;
    stored::write(folder, path, &text)?;
    let path = path.to_owned();
    Ok(Doc {
        path,
        text,
        exists: true,
    })
}

fn unchanged(current: &Doc, expected: &Value) -> Result<(), Refused> {
    let hash = hash(&current.text);
    if expected.is_null() || *expected == *hash {
        return Ok(());
    }
    let why = "this file changed since you opened it — reload to see the new version, or save again to overwrite it";
    let body =
        json!({ "error": why, "code": "conflict", "currentHash": hash, "current": current.text });
    Err(Refused::Told(StatusCode::CONFLICT, body))
}

fn wrong(why: &str) -> Refused {
    Refused::Asked(StatusCode::BAD_REQUEST, why.into())
}

/// `factIdentity` in server/memory-entries.ts: two notes with the same one say the same.
fn identity(text: &str) -> String {
    let text: String = text.nfc().collect();
    let bare = text.trim_start_matches(is_js_space);
    let digits = bare.trim_start_matches(|c: char| c.is_ascii_digit());
    let after = bare.strip_prefix(['-', '*', '•']).or_else(|| {
        let numbered = digits.len() < bare.len();
        digits.strip_prefix(['.', ')']).filter(|_| numbered)
    });
    let text = match after {
        Some(after) if after.starts_with(is_js_space) => after,
        _ => &text,
    };
    let words = text.split(is_js_space).filter(|word| !word.is_empty());
    let text = words.collect::<Vec<_>>().join(" ");
    let text = text.strip_suffix('.').unwrap_or(&text);
    text.trim_end_matches(is_js_space).to_owned()
}

impl Memory {
    fn known(&self) -> MutexGuard<'_, HashMap<String, BTreeMap<String, String>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the history what changed in the bot's memory since it was last looked at. The first look changes nothing:
    /// only a file that comes up in a turn is new.
    fn look(&self, data: &Path, bot: &str, by: &By<'_>) {
        let folder = data.join("workspaces").join(bot);
        let mut paths = vec![INDEX.to_owned()];
        for inside in ["memory", "memory/log"] {
            let names = listed(&folder, inside).into_iter();
            paths.extend(names.map(|(name, _)| format!("{inside}/{name}")));
        }
        let mut found = BTreeMap::new();
        for path in paths {
            match read(&folder, &path) {
                Ok(doc) if doc.exists => {
                    found.insert(path, doc.text);
                }
                Ok(_) => {}
                Err(_) => {
                    eprintln!("omb-server: {path} of {bot} cannot be read; its history is left");
                    return;
                }
            }
        }
        let mut known = self.known();
        let in_turn = by.via == "turn";
        let seen = known.entry(bot.to_owned()).or_default();
        for (path, text) in &found {
            let before = seen.get(path).map(String::as_str);
            if before.is_some() || in_turn {
                record(data, bot, path, (before, Some(text)), by);
            }
        }
        for (path, text) in seen.iter().filter(|(path, _)| !found.contains_key(*path)) {
            record(data, bot, path, (Some(text), None), by);
        }
        *seen = found;
    }

    /// What changed before a turn was the person's doing.
    pub fn turn_starts(&self, data: &Path, bot: &str) {
        let by = By {
            via: "disk",
            ..OWNER
        };
        self.look(data, bot, &by);
    }

    pub fn turn_ends(&self, data: &Path, bot: &str, thread: &str) {
        let by = By {
            actor: "bot",
            via: "turn",
            thread: Some(thread),
        };
        self.look(data, bot, &by);
    }

    pub fn forget(&self, bot: &str) {
        self.known().remove(bot);
    }

    fn save(
        &self,
        data: &Path,
        bot: &str,
        path: &str,
        (text, expected): (&str, &Value),
        by: &By<'_>,
    ) -> Result<(Doc, Option<Value>), Refused> {
        let folder = data.join("workspaces").join(bot);
        let mut known = self.known();
        let before = read(&folder, path)?;
        unchanged(&before, expected)?;
        let doc = write(data, &folder, path, text)?;
        if let Some(seen) = known.get_mut(bot) {
            seen.insert(path.to_owned(), doc.text.clone());
        }
        let row = record(data, bot, path, (before.found(), Some(&doc.text)), by);
        Ok((doc, row))
    }

    /// The memory files a bot forgets from, MEMORY.md first.
    pub fn notes(&self, data: &Path, bot: &str) -> Vec<String> {
        let topics = listed(&data.join("workspaces").join(bot), "memory").into_iter();
        let topics = topics.map(|(name, _)| format!("memory/{name}"));
        std::iter::once(INDEX.to_owned()).chain(topics).collect()
    }

    pub fn note(&self, data: &Path, bot: &str, path: &str) -> Result<String, Refused> {
        Ok(read(&data.join("workspaces").join(bot), path)?.text)
    }

    pub fn write_note(
        &self,
        data: &Path,
        bot: &str,
        path: &str,
        by: &By<'_>,
        change: impl FnOnce(&str) -> Result<String, Refused>,
    ) -> Result<(), Refused> {
        let next = change(&self.note(data, bot, path)?)?;
        self.save(data, bot, path, (&next, &Value::Null), by)
            .map(drop)
    }

    fn delete(
        &self,
        data: &Path,
        bot: &str,
        path: &str,
        by: &By<'_>,
    ) -> Result<Option<Value>, Refused> {
        if path == INDEX {
            let why = "MEMORY.md cannot be deleted — clear its text instead";
            let body = json!({ "error": why, "code": "forbidden" });
            return Err(Refused::Told(StatusCode::BAD_REQUEST, body));
        }
        let folder = data.join("workspaces").join(bot);
        let mut known = self.known();
        let before = read(&folder, path)?;
        if before.exists {
            fs::remove_file(locate(&folder, path)?).map_err(failed)?;
        }
        if let Some(seen) = known.get_mut(bot) {
            seen.remove(path);
        }
        Ok(record(data, bot, path, (before.found(), None), by))
    }

    fn revert(&self, data: &Path, bot: &str, id: &str) -> Result<(Doc, Option<Value>), Refused> {
        let rows = journal(data, bot, JOURNAL_ROWS);
        let row = rows.into_iter().find(|row| row["id"] == *id);
        let row = row.ok_or(missing("no such memory change"))?;
        if row["canRevert"] != true {
            let why = row["revertUnavailableReason"].as_str();
            return Err(wrong(why.unwrap_or("this change cannot be reverted")));
        }
        let path = row["path"].as_str().unwrap_or_default();
        let current = read(&data.join("workspaces").join(bot), path)?;
        if json!(current.found().map(hash)) != row["afterHash"] {
            let why = "This file changed after that edit, so undoing it now would also erase the newer changes. Undo the newer changes first.";
            return Err(Refused::Asked(StatusCode::CONFLICT, why.into()));
        }
        let by = By {
            via: "revert",
            ..OWNER
        };
        if row["kind"] == "created" && path != INDEX {
            let row = self.delete(data, bot, path, &by)?;
            let (path, text) = (path.to_owned(), String::new());
            let exists = false;
            return Ok((Doc { path, text, exists }, row));
        }
        let before = row["before"].as_str().unwrap_or_default();
        let expected = hash(&current.text).into();
        self.save(data, bot, path, (before, &expected), &by)
    }
}

/// Shows the folder in Finder or Obsidian. Both are asked by a fixed command, never through a shell.
fn open(folder: &Path, target: &str) -> Result<(), String> {
    let shown = folder.to_string_lossy();
    let place = match target {
        "obsidian" => format!("obsidian://open?path={}", uri_component(&shown)),
        _ => shown.clone().into_owned(),
    };
    let mut command = Command::new("/usr/bin/open");
    let quiet = command
        .arg(place)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let opened = quiet.stderr(Stdio::null()).spawn().is_ok_and(|mut child| {
        let over = Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(ended)) => return ended.success(),
                Ok(None) if Instant::now() < over => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    });
    if opened {
        return Ok(());
    }
    Err(match target {
        "obsidian" => {
            format!("Obsidian did not open. Is it installed? The folder is {shown}")
        }
        _ => format!("The file manager did not open. The folder is {shown}"),
    })
}

fn with(mut body: Value, more: Value) -> Reply {
    let members = body.as_object_mut().expect("the body is an object");
    let more = more.as_object().into_iter().flatten();
    members.extend(more.map(|(name, value)| (name.clone(), value.clone())));
    reply::json(StatusCode::OK, &body)
}

/// What bots learned about the person by themselves (server/profile-learned.ts), as saved.
fn learned(data: &Path) -> Result<Value, Error> {
    let kept = stored::read(data, LEARNED)?;
    let mut kept: Value = kept.map_or(Ok(json!({})), |text| stored::lossy(&text))?;
    let words = ["id", "text", "line", "botId", "botName"];
    let is_fact =
        |fact: &Value| fact["at"].is_number() && words.iter().all(|name| fact[*name].is_string());
    for name in ["learned", "removed", "forgotten"] {
        let list = kept[name].as_array().into_iter().flatten();
        let list = list.filter(|one| match name {
            "learned" => is_fact(one),
            _ => one.is_string(),
        });
        kept[name] = list.cloned().collect();
    }
    Ok(kept)
}

fn newest_first(learned: &Value) -> Vec<&Value> {
    let facts = learned["learned"].as_array().expect("read as a list");
    facts.iter().rev().collect()
}

impl Server {
    fn memory_of(&self, bot: &str) -> Result<PathBuf, Refused> {
        let roster = self.roster();
        roster.bot(bot).ok_or(missing("no such bot"))?;
        Ok(self.data.join("workspaces").join(bot))
    }

    fn change_told(&self, bot: &str, mut row: Value) -> Value {
        let members = row.as_object_mut().expect("a change is an object");
        members.shift_remove("before");
        let roster = self.roster();
        let bot = roster.bot(bot).and_then(|bot| bot.record().ok());
        let tasks = bot.as_ref().and_then(|bot| bot["tasks"].as_array());
        let mut tasks = tasks.into_iter().flatten();
        let task =
            tasks.find(|task| task["threadId"].is_string() && task["threadId"] == row["threadId"]);
        if let Some(title) = task.and_then(|task| task["title"].as_str())
            && !title.is_empty()
        {
            row["threadTitle"] = title.into();
        }
        row
    }

    pub(crate) fn memory_page(
        &self,
        bot: &str,
        look: &Look,
        path: Option<String>,
        limit: Option<f64>,
    ) -> Result<Reply, Refused> {
        let folder = self.memory_of(bot)?;
        let body = match look {
            Look::Overview => overview(&folder, bot)?,
            Look::Capacity => json!({ "index": capacity(&read(&folder, INDEX)?.text) }),
            Look::File => {
                let path = path.unwrap_or_else(|| INDEX.into());
                if is_threads(&path) {
                    return Err(no_file(NOT_HERE.into()));
                }
                read(&folder, &path)?.wire()
            }
            Look::Journal => {
                let limit = limit.filter(|limit| *limit != 0.0).unwrap_or(50.0);
                let rows = journal(&self.data, bot, limit.clamp(1.0, 200.0) as usize);
                let rows = rows.into_iter().map(|row| self.change_told(bot, row));
                json!({ "entries": rows.collect::<Vec<_>>() })
            }
            Look::Thread(thread) => self.thread_doc(bot, thread)?,
            Look::Upkeep => {
                let kept = stored::read(&self.data, "memory-upkeep.json")?;
                let kept: Value = kept
                    .map_or(Ok(Value::Null), |text| stored::lossy(&text))
                    .map_err(Error::from)?;
                let mut told = json!({ "enabled": false, "modelSteps": false });
                for name in ["lastTidy", "lastCapture", "lastDream"] {
                    if let Some(last) = kept["bots"][bot].get(name) {
                        told[name] = last.clone();
                    }
                }
                told
            }
        };
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// Bots here keep no conversation's matters apart, so none is `scoped`; notes from before are still shown.
    fn thread_doc(&self, bot: &str, thread: &str) -> Result<Value, Refused> {
        let owns = self
            .roster()
            .bot(bot)
            .is_some_and(|bot| bot.has(thread).is_some());
        if !owns {
            return Err(missing("no such conversation"));
        }
        let folder = self.data.join("workspaces").join(bot);
        let mut doc = read(&folder, &format!("memory/threads/{thread}.md"))?.wire();
        doc["scoped"] = false.into();
        Ok(doc)
    }

    pub(crate) fn edit_memory(
        &self,
        bot: &str,
        edit: &Edit,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let owner = match edit {
            Edit::SaveThread(thread) | Edit::DeleteThread(thread) => self
                .thread_doc(bot, thread)
                .map(|_| self.data.join("workspaces").join(bot)),
            _ => self.memory_of(bot),
        };
        let folder = owner?;
        let (data, memory) = (&self.data, &self.memory);
        let expected = &body["expectedHash"];
        let known = expected.is_string() || body.get("expectedHash").is_none();
        let told = |row: Option<Value>| {
            let row = row.map(|row| self.change_told(bot, row));
            overview(&folder, bot).map(|view| json!({ "ok": true, "entry": row, "overview": view }))
        };
        match edit {
            Edit::Save => {
                let path = body.get("path").map_or(Some(INDEX), Value::as_str);
                let (Some(path), Some(text), true) = (path, body["text"].as_str(), known) else {
                    let why = "text must be a string; path and expectedHash are optional strings";
                    return Err(wrong(why));
                };
                if is_threads(path) {
                    return Err(no_file(NOT_HERE.into()));
                }
                let (doc, row) = memory.save(data, bot, path, (text, expected), &OWNER)?;
                Ok(with(doc.wire(), told(row)?))
            }
            Edit::Delete(path) => {
                if is_threads(path) {
                    return Err(no_file(NOT_HERE.into()));
                }
                let row = memory.delete(data, bot, path, &OWNER)?;
                Ok(with(json!({ "path": path }), told(row)?))
            }
            Edit::SaveThread(thread) => {
                let (Some(text), true) = (body["text"].as_str(), known) else {
                    let why = "text must be a string; expectedHash is an optional string";
                    return Err(wrong(why));
                };
                let path = format!("memory/threads/{thread}.md");
                unchanged(&read(&folder, &path)?, expected)?;
                write(data, &folder, &path, text)?;
                Ok(with(self.thread_doc(bot, thread)?, json!({ "ok": true })))
            }
            Edit::DeleteThread(thread) => {
                let file = locate(&folder, &format!("memory/threads/{thread}.md"))?;
                match fs::remove_file(file) {
                    Err(error) if error.kind() != ErrorKind::NotFound => return Err(failed(error)),
                    _ => {}
                }
                Ok(reply::json(StatusCode::OK, &self.thread_doc(bot, thread)?))
            }
            Edit::Revert(id) => {
                let (doc, row) = memory.revert(data, bot, id)?;
                Ok(with(doc.wire(), told(row)?))
            }
            Edit::Open => {
                let target = body["target"].as_str().unwrap_or_default();
                if !["obsidian", "folder"].contains(&target) {
                    return Err(wrong("target must be obsidian or folder"));
                }
                private_dir(&folder.join("memory")).map_err(failed)?;
                let path = folder.to_string_lossy();
                let failed = StatusCode::INTERNAL_SERVER_ERROR;
                open(&folder, target).map_err(|why| {
                    Refused::Told(failed, json!({ "error": why, "workspacePath": path }))
                })?;
                Ok(reply::json(
                    StatusCode::OK,
                    &json!({ "ok": true, "workspacePath": path }),
                ))
            }
        }
    }

    pub(crate) fn learned(&self) -> Result<Reply, Refused> {
        let kept = learned(&self.data)?;
        let body = json!({ "learned": newest_first(&kept) });
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// Takes out what bots added to About me that `names` holds for, and says what it was.
    pub(crate) fn unlearn_named(
        &self,
        names: &impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, Refused> {
        let kept = learned(&self.data)?;
        let word = |fact: &Value, name: &str| fact[name].as_str().unwrap_or_default().to_owned();
        let facts = kept["learned"].as_array().expect("read as a list").iter();
        let facts = facts.filter(|fact| names(&word(fact, "text")));
        let facts: Vec<_> = facts
            .map(|fact| (word(fact, "id"), word(fact, "text")))
            .collect();
        for (id, _) in &facts {
            self.unlearn(id)?;
        }
        Ok(facts.into_iter().map(|(_, text)| text).collect())
    }

    /// Adds a line to About me for a bot. False where it is there already.
    pub(crate) fn learn(&self, text: &str, (bot, name): (&str, &str)) -> Result<bool, Refused> {
        let _changing = LEARNING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut kept = learned(&self.data)?;
        let config = stored::read(&self.data, "config.json")?;
        let config: Value = config
            .map_or(Ok(Value::Null), |text| stored::lossy(&text))
            .map_err(Error::from)?;
        let about = config["profile"]["aboutMe"].as_str().unwrap_or_default();
        let is_new = |line: &str| {
            let said = line
                .split_once(" · learned by ")
                .and_then(|(_, by)| by.split_once(" · "));
            identity(said.map_or(line, |(_, said)| said)) != identity(text)
        };
        if !about.split('\n').all(is_new) {
            return Ok(false);
        }
        let by = replies::one_line(&name.replace('·', "-"));
        let today = local_time(now()).date;
        let line = format!("- {today} · learned by {} · {text}", cut_at(&by, 60));
        let gap = if about.is_empty() || about.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let next = format!("{about}{gap}{line}");
        self.save_settings(&json!({ "profile": { "aboutMe": next } }))?;
        let fact = json!({ "id": uuid(), "text": text, "line": line, "botId": bot, "botName": name, "at": now() as u64 });
        kept["learned"]
            .as_array_mut()
            .expect("read as a list")
            .push(fact);
        let removed = kept["removed"].as_array_mut().expect("read as a list");
        removed.retain(|gone| *gone != *identity(text));
        let text = serde_json::to_string_pretty(&kept).map_err(Error::from)?;
        stored::write(&self.data, LEARNED, &format!("{text}\n"))?;
        Ok(true)
    }

    /// Takes the fact out of About me, and keeps that it is gone so no bot adds it again.
    pub(crate) fn unlearn(&self, id: &str) -> Result<Reply, Refused> {
        let _changing = LEARNING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut kept = learned(&self.data)?;
        let facts = kept["learned"].as_array_mut().expect("read as a list");
        let at = facts.iter().position(|fact| fact["id"] == *id);
        let fact = facts.remove(at.ok_or(missing("That fact was already removed."))?);
        let config = stored::read(&self.data, "config.json")?;
        let config: Value = config
            .map_or(Ok(Value::Null), |text| stored::lossy(&text))
            .map_err(Error::from)?;
        let about = config["profile"]["aboutMe"].as_str().unwrap_or_default();
        let mut lines: Vec<&str> = about.split('\n').collect();
        if let Some(at) = lines.iter().position(|line| fact["line"] == **line) {
            lines.remove(at);
        }
        let next = lines.join("\n");
        if next != about {
            self.save_settings(&json!({ "profile": { "aboutMe": next } }))?;
        }
        let removed = kept["removed"].as_array_mut().expect("read as a list");
        removed.push(identity(fact["text"].as_str().unwrap_or_default()).into());
        let over = removed.len().saturating_sub(REMOVED_MAX);
        removed.drain(..over);
        let text = serde_json::to_string_pretty(&kept).map_err(Error::from)?;
        stored::write(&self.data, LEARNED, &format!("{text}\n"))?;
        let body = json!({ "ok": true, "aboutMe": next, "learned": newest_first(&kept) });
        Ok(reply::json(StatusCode::OK, &body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> PathBuf {
        let data = std::env::temp_dir().join(format!("omb-memory-{}", uuid()));
        private_dir(&data.join("workspaces/b/memory")).unwrap();
        data
    }

    #[test]
    fn only_a_memory_file_inside_the_folder_is_reached() {
        let data = data();
        let folder = data.join("workspaces/b");
        for path in [
            "",
            "SOUL.md",
            "../x.md",
            "memory/../x.md",
            "memory/a/b.md",
            "/etc/hosts",
            "memory/x.txt",
        ] {
            assert!(locate(&folder, path).is_err(), "{path}");
        }
        for path in [
            "MEMORY.md",
            "memory/메모 1.md",
            "memory/log/2026-01-01.md",
            "memory/threads/a-1.md",
        ] {
            assert!(locate(&folder, path).is_ok(), "{path}");
        }
        std::os::unix::fs::symlink("/etc/hosts", folder.join("memory/link.md")).unwrap();
        std::os::unix::fs::symlink("/etc", folder.join("memory/log")).unwrap();
        assert!(locate(&folder, "memory/link.md").is_err());
        assert!(locate(&folder, "memory/log/day.md").is_err());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_history_tells_whose_change_it_was() {
        let data = data();
        let index = data.join("workspaces/b/MEMORY.md");
        fs::write(&index, "one\n").unwrap();
        let memory = Memory::default();
        memory.turn_starts(&data, "b");
        assert!(journal(&data, "b", 9).is_empty());
        fs::write(&index, "two\n").unwrap();
        fs::write(data.join("workspaces/b/memory/new.md"), "n").unwrap();
        memory.turn_ends(&data, "b", "t");
        fs::remove_file(&index).unwrap();
        memory.turn_starts(&data, "b");
        let rows = journal(&data, "b", 9);
        let told = |row: &Value| {
            format!("{} {} {}", row["actor"], row["kind"], row["path"]).replace('"', "")
        };
        let told: Vec<String> = rows.iter().rev().map(told).collect();
        assert_eq!(
            told,
            [
                "bot edited MEMORY.md",
                "bot created memory/new.md",
                "person deleted MEMORY.md"
            ]
        );
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_diff_shows_the_lines_around_a_change() {
        let (text, added, removed) = diff("a\nb\nc\nd\ne\n", "a\nb\nX\nd\ne\n", "MEMORY.md");
        assert_eq!(
            text,
            "--- a/MEMORY.md\n+++ b/MEMORY.md\n@@ -1,5 +1,5 @@\n a\n b\n-c\n+X\n d\n e"
        );
        assert_eq!((added, removed), (1, 1));
        assert_eq!(
            diff("", "a\n", "x").0,
            "--- a/x\n+++ b/x\n@@ -0,0 +1,1 @@\n+a"
        );
    }
}
