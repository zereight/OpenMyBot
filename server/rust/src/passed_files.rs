//! Files that go between bots with handed work (server/host/handoff-files.ts and server/host/handoff-inbox.ts): the ones
//! `coordinate_bots` names go with it, the ones a teammate attaches while at it come back with its result. Each is kept
//! as an attachment and copied into the receiver's own `inbox/` as its turn starts. `handoff-files.json` is the Node
//! server's record of them. Security: the receiver can write in the folder that holds its inbox, so no folder on the way
//! there may be a link, and the sender's name for a file is cut down to one plain part.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::attachments::Taken;
use crate::board::{bot_of, thread_of};
use crate::engine::uuid;
use crate::messages::Error;
use crate::notes;
use crate::routes::Server;
use crate::routines::text;
use crate::sessions::now;
use crate::stored;
use crate::teammates::Asker;
use crate::turns::iso;

const RECORD: &str = "handoff-files.json";
const INBOX: &str = "inbox";
pub const PER_MESSAGE: usize = 5;
const MESSAGE_BYTES: u64 = 100 * 1024 * 1024;
const PER_WORK: usize = 20;
const WORK_BYTES: u64 = 2 * MESSAGE_BYTES;
const PER_DAY: u64 = 100;
const DAY_BYTES: u64 = 5 * MESSAGE_BYTES;
const KEPT_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1_000.0;
const KEPT: usize = 2_000;

fn sized(bytes: u64) -> String {
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes >= 1.0 {
        format!("{megabytes:.1} MB")
    } else {
        format!("{} KB", ((bytes as f64 / 1024.0).round() as u64).max(1))
    }
}

/// One path part from a bot's name, or from its id when the name leaves nothing (`inboxSenderPart`).
fn sender_part(name: &str, id: &str) -> String {
    let slug = |value: &str| {
        let plain = value.nfkd().collect::<String>().to_lowercase();
        let words = plain.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
        let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
        words.join("-").chars().take(48).collect::<String>()
    };
    let of = [slug(name), slug(id), "teammate".into()];
    of.into_iter()
        .find(|part| !part.is_empty())
        .expect("the last is a word")
}

/// Splits off an extension of up to ten letters and digits.
fn parted(name: &str) -> (&str, &str) {
    let at = name.rfind('.').filter(|at| *at > 0);
    let short = |of: &str| {
        (2..=11).contains(&of.len()) && of[1..].bytes().all(|b| b.is_ascii_alphanumeric())
    };
    match at.filter(|at| short(&name[*at..])) {
        Some(at) => name.split_at(at),
        None => (name, ""),
    }
}

/// A name to show as one file name (`inboxFileName`).
fn file_name(name: &str) -> String {
    let kept = |c: char| c.is_alphanumeric() || "._()+@,-".contains(c);
    let plain: String = name
        .nfkc()
        .map(|c| match c {
            c if kept(c) || c == ' ' => c,
            _ => '_',
        })
        .collect();
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let (stem, extension) = parted(plain.trim_start_matches('.'));
    let mut cut = String::new();
    for c in stem.trim_end_matches(['.', ' ']).chars() {
        if cut.len() + c.len_utf8() + extension.len() > 200 {
            break;
        }
        cut.push(c);
    }
    if cut.is_empty() {
        cut.push_str("file");
    }
    cut + extension
}

/// The names as they land in one folder.
fn file_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut taken: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for name in names {
        let name = file_name(name);
        let (stem, extension) = parted(&name);
        let mut one = name.clone();
        let mut again = 2;
        while taken.contains(&one.to_lowercase()) {
            one = format!("{stem}-{again}{extension}");
            again += 1;
        }
        taken.push(one.to_lowercase());
        out.push(one);
    }
    out
}

fn is_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|about| about.is_dir())
}

/// Copies `source` below `root`, through no link on the way there.
fn place(root: &Path, parts: [&str; 3], source: &Path, name: &str) -> io::Result<PathBuf> {
    let moved = || io::Error::other("the inbox leads outside its conversation's folder");
    let mut folder = root.canonicalize()?;
    for part in parts {
        folder.push(part);
        if folder.symlink_metadata().is_err() {
            fs::DirBuilder::new().mode(0o700).create(&folder)?;
        }
        if !is_folder(&folder) {
            return Err(moved());
        }
    }
    let target = folder.join(name);
    let part = folder.join(format!(".{}.part", uuid()));
    let copied = (|| {
        let mut to = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        io::copy(&mut File::open(source)?, &mut to)?;
        fs::rename(&part, &target)?;
        let landed = target.canonicalize()?;
        if landed != target {
            fs::remove_file(landed)?;
            return Err(moved());
        }
        Ok(target)
    })();
    if copied.is_err() {
        let _ = fs::remove_file(part);
    }
    copied
}

/// Takes a copy back, and the folders it leaves empty. Touches nothing outside an inbox or past a link.
fn remove_copy(path: &Path) {
    let folders: Vec<&Path> = path.ancestors().skip(1).take(3).collect();
    let inbox = folders.last().and_then(|folder| folder.file_name());
    if inbox.is_none_or(|name| name != INBOX) || !folders.iter().all(|folder| is_folder(folder)) {
        return;
    }
    let _ = fs::remove_file(path);
    for folder in folders {
        if fs::remove_dir(folder).is_err() {
            return;
        }
    }
}

fn files_of(batch: &Value) -> &[Value] {
    batch["files"].as_array().map_or(&[], Vec::as_slice)
}

fn total<'a>(files: impl Iterator<Item = &'a Value>) -> u64 {
    files.filter_map(|file| file["bytes"].as_u64()).sum()
}

struct Record(Value);

impl Record {
    fn read(data: &Path) -> Result<Self, Error> {
        let kept = stored::read(data, RECORD)?.unwrap_or_else(|| "{}".into());
        let mut kept: Value = stored::lossy(&kept)?;
        if !kept["batches"].is_array() || !kept["days"].is_object() {
            kept = json!({ "batches": [], "days": {} });
        }
        Ok(Self(kept))
    }

    fn save(mut self, data: &Path) -> Result<(), Error> {
        let oldest = now() - KEPT_MS;
        let today = iso(now())[..10].to_owned();
        let batches = self.batches();
        let mut from = batches.len().saturating_sub(KEPT);
        batches.retain(|batch| {
            let keeps = from == 0 && batch["at"].as_f64().unwrap_or(0.0) >= oldest;
            from = from.saturating_sub(1);
            if !keeps {
                let placed = batch["placed"].as_object().into_iter().flatten();
                placed.for_each(|(path, _)| remove_copy(Path::new(path)));
            }
            keeps
        });
        let days = self.0["days"].as_object_mut().expect("read made it one");
        days.retain(|_, day| day["day"] == *today);
        stored::write(data, RECORD, &self.0.to_string())
    }

    fn batches(&mut self) -> &mut Vec<Value> {
        self.0["batches"].as_array_mut().expect("read made it one")
    }

    fn batch(&mut self, work: &str, way: &str) -> Option<&mut Value> {
        let mut batches = self.batches().iter_mut();
        batches.find(|batch| batch["assignmentId"] == *work && batch["way"] == *way)
    }

    fn add(&mut self, work: &str, way: &str, (bot, name): (&str, &str), files: Vec<Value>) {
        let batch = json!({
            "assignmentId": work, "way": way, "from": { "botId": bot, "name": name }, "files": files, "at": now() as u64,
        });
        self.batches().push(batch);
    }

    /// Counts files against what one bot may pass in a day, or says why not.
    fn spend(&mut self, bot: &str, files: u64, bytes: u64) -> Result<(), String> {
        let today = iso(now())[..10].to_owned();
        let used = &self.0["days"][bot];
        let of = |name: &str| match used["day"] == *today {
            true => used[name].as_u64().unwrap_or(0),
            false => 0,
        };
        let (had, held) = (of("files"), of("bytes"));
        if had + files > PER_DAY || held + bytes > DAY_BYTES {
            return Err(format!(
                "files: you have passed {had} files ({}) between teammates today; the daily limit is {PER_DAY} files or {} MB. Nothing was sent: send the message without files and give paths the teammate can already read, or tell the person.",
                sized(held),
                DAY_BYTES / 1024 / 1024
            ));
        }
        self.0["days"][bot] = json!({ "day": today, "files": had + files, "bytes": held + bytes });
        Ok(())
    }
}

impl Taken {
    fn wire(&self, path: &Path) -> Value {
        let kind = if self.picture { "image" } else { "file" };
        json!({ "kind": kind, "path": path, "name": self.name, "mime": self.mime, "bytes": self.bytes.len() })
    }
}

/// The files a hand-off carries, as its line shows them.
pub fn chips(files: &[Value]) -> Value {
    let chip = |file: &Value| json!({ "kind": file["kind"], "path": file["path"], "mime": file["mime"], "name": file["name"] });
    files.iter().map(chip).collect()
}

impl Server {
    /// Keeps the files a bot names for `receivers` teammates. All or none.
    pub(crate) fn take_files(
        &self,
        asker: &Asker,
        asked: &Value,
        receivers: usize,
    ) -> Result<Vec<Value>, String> {
        let wrong = || {
            format!(
                "files takes at most {PER_MESSAGE} paths in one message; send the rest in another, or pack them into one archive."
            )
        };
        let named = match asked {
            Value::Null => return Ok(Vec::new()),
            Value::Array(named) if named.len() <= PER_MESSAGE => named,
            _ => return Err(wrong()),
        };
        let mut paths: Vec<&str> = Vec::new();
        for path in named {
            let path = path.as_str().ok_or_else(wrong)?.trim();
            if !path.is_empty() && !paths.contains(&path) {
                paths.push(path);
            }
        }
        let mut taken = Vec::new();
        for path in paths {
            let one = self.take(asker, path, "");
            taken.push(one.map_err(|why| format!("files: {path}: {why} Nothing was sent."))?);
        }
        if taken.is_empty() {
            return Ok(Vec::new());
        }
        let bytes = taken.iter().map(|one| one.bytes.len() as u64).sum::<u64>();
        if bytes > MESSAGE_BYTES {
            return Err(format!(
                "files: these are {} together; one message carries at most {} MB. Nothing was sent.",
                sized(bytes),
                MESSAGE_BYTES / 1024 / 1024
            ));
        }
        let _alone = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        let unread = |error: Error| {
            format!("files: their record cannot be kept: {error}. Nothing was sent.")
        };
        let mut record = Record::read(&self.data).map_err(unread)?;
        let times = receivers as u64;
        record.spend(&asker.bot, taken.len() as u64 * times, bytes * times)?;
        let mut kept = Vec::new();
        for one in &taken {
            let path = self.keep_taken(one);
            let path =
                path.map_err(|why| format!("files: {}: {why}. Nothing was sent.", one.name))?;
            kept.push(one.wire(&path));
        }
        record.save(&self.data).map_err(unread)?;
        Ok(kept)
    }

    /// Records what goes with a piece of work.
    pub(crate) fn pass_files(
        &self,
        asker: &Asker,
        name: &str,
        work: &str,
        files: &[Value],
    ) -> Result<(), Error> {
        if files.is_empty() {
            return Ok(());
        }
        let _alone = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut record = Record::read(&self.data)?;
        record.add(work, "sent", (&asker.bot, name), files.to_vec());
        record.save(&self.data)
    }

    /// A file attached by a bot at handed work goes back with the result too.
    pub(crate) fn pass_back(
        &self,
        asker: &Asker,
        taken: &Taken,
        path: &Path,
    ) -> Result<bool, Error> {
        let Some(work) = &asker.work else {
            return Ok(false);
        };
        let node = self.board.get(work)?;
        let returns = |node: &Value| {
            !node["parentId"].is_null() && node["mode"] != "notify" && node["reply"] != "none"
        };
        if !node.as_ref().is_some_and(returns) {
            return Ok(false);
        }
        let name = self.roster().bot(&asker.bot).map(|bot| bot.name());
        let _alone = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut record = Record::read(&self.data)?;
        let (mut count, mut bytes) = (0, taken.bytes.len() as u64);
        for way in ["sent", "returned"] {
            let files = record
                .batch(work, way)
                .map_or(&[][..], |batch| files_of(batch));
            count += files.len();
            bytes += total(files.iter());
        }
        let size = taken.bytes.len() as u64;
        if count >= PER_WORK || bytes > WORK_BYTES || record.spend(&asker.bot, 1, size).is_err() {
            return Ok(false);
        }
        let file = taken.wire(path);
        match record.batch(work, "returned") {
            Some(batch) => batch["files"]
                .as_array_mut()
                .expect("it has files")
                .push(file),
            None => {
                let from = (&*asker.bot, &*name.unwrap_or_default());
                record.add(work, "returned", from, vec![file]);
            }
        }
        record.save(&self.data)?;
        Ok(true)
    }

    /// What the turn about to start is told of files, their copies made: the ones sent with the work, or those that
    /// came back with `settled` since it was last told. A turn that starts over is told of them all.
    pub(crate) fn files_for(
        &self,
        node: &Value,
        settled: &[(Value, String)],
        resumes: bool,
        rerun: bool,
    ) -> Result<String, Error> {
        let _alone = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut record = Record::read(&self.data)?;
        let works: Vec<(&str, &str)> = if resumes {
            let done = settled
                .iter()
                .filter(|(child, _)| child["status"] == "completed");
            done.map(|(child, _)| (text(child, "id"), "returned"))
                .collect()
        } else {
            vec![(text(node, "id"), "sent")]
        };
        let to = (bot_of(node), thread_of(node));
        let root = self.data.join("task-workspaces").join(to.0).join(to.1);
        let mut told = String::new();
        for (work, way) in works {
            let Some(batch) = record.batch(work, way) else {
                continue;
            };
            let returned = way == "returned";
            let known = batch["listed"].as_u64().filter(|_| returned && !rerun);
            let from = known.unwrap_or(0) as usize;
            let files = files_of(batch).to_vec();
            let fresh = files.get(from..).unwrap_or_default();
            if fresh.is_empty() {
                continue;
            }
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&root)
                .map_err(Error::File)?;
            let sender = text(&batch["from"], "name").to_owned();
            let who = sender_part(&sender, text(&batch["from"], "botId"));
            let kept = |c: &char| c.is_ascii_alphanumeric() || "_-".contains(*c);
            let id: String = work.chars().filter(kept).take(48).collect();
            let id = if returned { id + "-returned" } else { id };
            let names = file_names(files.iter().map(|file| text(file, "name")));
            let mut lines = String::new();
            for (file, name) in files.iter().zip(&names).skip(from) {
                let stored = Path::new(text(file, "path"));
                let own = stored
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                let own = own.filter(|own| {
                    self.stored(own)
                        .is_some_and(|path| path == stored && path.exists())
                });
                let Some(own) = own else {
                    let sender = notes::name(&sender);
                    lines.push_str(&format!(
                        "\n- {name}: no longer kept; ask @{sender} to send it again if you need it"
                    ));
                    continue;
                };
                let size = sized(file["bytes"].as_u64().unwrap_or(0));
                let about = format!("({}, {size})", text(file, "mime"));
                match place(&root, [INBOX, &who, &id], stored, name) {
                    Ok(landed) => {
                        batch["placed"][landed.to_string_lossy().as_ref()] = own.into();
                        lines.push_str(&format!("\n- {} {about}", landed.display()));
                    }
                    Err(error) => {
                        eprintln!(
                            "omb-server: a passed file was not copied for its receiver: {error}"
                        );
                        lines.push_str(&format!(
                            "\n- {name} {about}: it could not be copied into your folder"
                        ));
                    }
                }
            }
            batch["to"] = json!({ "botId": to.0, "threadId": to.1 });
            if returned {
                batch["listed"] = files.len().into();
            }
            told.push_str("\n\n");
            told.push_str(&notes::files(&sender, returned, fresh.len()));
            told.push_str(&lines);
        }
        if !told.is_empty() {
            record.save(&self.data)?;
        }
        Ok(told)
    }

    /// The copies made for conversations that are gone go with them.
    pub(crate) fn forget_files(&self, threads: &[String]) -> Result<(), Error> {
        let _alone = self.passing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut record = Record::read(&self.data)?;
        let mut any = false;
        for batch in record.batches() {
            let thread = &batch["to"]["threadId"];
            if !threads.iter().any(|gone| *thread == **gone) {
                continue;
            }
            let placed = batch["placed"].as_object().into_iter().flatten();
            placed.for_each(|(path, _)| remove_copy(Path::new(path)));
            let batch = batch.as_object_mut().expect("it has members");
            batch.shift_remove("placed");
            batch.shift_remove("to");
            any = true;
        }
        if any {
            record.save(&self.data)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_lands_under_the_name_the_node_server_gives_it() {
        let cases: Value = serde_json::from_str(include_str!("passed_files.vectors.json")).unwrap();
        let said = |list: &Value| -> Vec<String> {
            serde_json::from_value(list.clone()).expect("the vectors are lists of words")
        };
        let names = said(&cases["names"]);
        assert_eq!(
            file_names(names.iter().map(|name| &**name)),
            said(&cases["files"])
        );
        for case in cases["senders"].as_array().unwrap() {
            let case = said(case);
            assert_eq!(sender_part(&case[0], &case[1]), case[2], "{case:?}");
        }
    }

    #[test]
    fn a_copy_never_follows_a_link_out_of_the_inbox() {
        let base = std::env::temp_dir().join(format!("omb-passed-{}", uuid()));
        let (root, out) = (base.join("root"), base.join("out"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        let put = || place(&root, [INBOX, "ada", "w1"], &base.join("a"), "a.txt");
        let landed = put().unwrap();
        assert_eq!(fs::read(&landed).unwrap(), b"a");
        remove_copy(&landed);
        assert!(!root.join(INBOX).exists() && root.exists());
        std::os::unix::fs::symlink(&out, root.join(INBOX)).unwrap();
        assert!(put().is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_bot_passes_only_so_much_in_a_day() {
        let mut record = Record(
            json!({ "batches": [], "days": { "a": { "day": "2020-01-01", "files": 100, "bytes": 1 } } }),
        );
        assert!(record.spend("a", 60, 1).is_ok());
        assert!(record.spend("a", 41, 1).is_err() && record.spend("a", 1, DAY_BYTES).is_err());
        assert!(record.spend("a", 40, 1).is_ok() && record.spend("b", 1, 1).is_ok());
    }
}
