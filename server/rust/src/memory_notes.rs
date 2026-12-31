//! What a bot writes into its own memory with `memory_update` and `memory_log` (`editMemoryText`, `makeRoom` and
//! `appendMemoryLog` in server/workspace.ts, server/memory-entries.ts and server/memory-forget.ts). An entry is
//! `- YYYY-MM-DD · from <source> · text[ · until YYYY-MM-DD]`, struck through once another takes its place.

use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space, utf16_len};
use regress::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::held::Held;
use crate::memory::{By, INDEX};
use crate::prompt::{MAX_BYTES, MAX_LINES, is_seed, line_count};
use crate::replies::one_line;
use crate::routes::{Refused, Server};
use crate::routines::text;
use crate::sessions::{local_time, now};
use crate::teammates::Asker;

const ENTRY_CHARS: usize = 1_000;
const ENTRY_LINES: usize = 20;
pub const ARCHIVE: &str = "memory/archive.md";
const NOT_ONCE: &str = "oldText must match exactly once in the latest memory (supersede also looks in memory/archive.md; replace and remove change MEMORY.md only). Re-read MEMORY.md and retry with a current, unique passage.";

fn regex(source: &str, flags: &str) -> Regex {
    Regex::with_flags(source, flags).expect("a fixed pattern compiles")
}

macro_rules! patterns {
    ($($name:ident = $source:expr, $flags:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| regex($source, $flags));)*
    };
}
patterns! {
    DATED = r"^(- (\d{4}-\d{2}-\d{2}) · (?:from [^·\n]* · )?)(.*)$", "";
    TYPED = r"^\s*- \d{4}-\d{2}-\d{2} · (?:from [^·\n]* · )?", "";
    UPDATED = r" · updated \d{4}-\d{2}-\d{2}$", "";
    MARKS = r" · (?:updated|confirmed|until|expired|superseded|moved) \d{4}-\d{2}-\d{2}", "";
    LAST_MARKS = r"(?: · (?:updated|confirmed|until|expired|superseded|moved) \d{4}-\d{2}-\d{2})+$", "";
    UNTIL = r" · until (\d{4}-\d{2}-\d{2})(?= · |$)", "";
    LAST_UNTIL = r" · until \d{4}-\d{2}-\d{2}$", "";
    BULLET = r"^(?:[-*•]|\d+[.)])\s+", "";
    LOOSE_BULLET = r"^\s*(?:[-*•]|\d+[.)])\s+", "";
    BARE = r"^\s*(?:[-*•]|\d+[.)])\s*$", "";
    BREAK = r"\s*\n\s*", "";
    BLANKS = r"[ \t]+", "";
    CORE = r"\b(?:allerg\w*|anaphyla\w*|intoleran\w*|vegetarian|vegan|halal|kosher|gluten|lactose|diet\w*|diabet\w*|asthma\w*|epilep\w*|pregnan\w*|medicat\w*|medicine|medical|disabilit\w*|wheelchair|blind|deaf|health)\b", "i";
}

fn without(pattern: &Regex, text: &str) -> String {
    pattern.replace_all(text, "")
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn bare(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

pub struct Entry<'a> {
    pub from: usize,
    pub to: usize,
    pub raw: &'a str,
    pub prefix: &'a str,
    pub date: &'a str,
    pub body: String,
    until: Option<&'a str>,
    pub struck: bool,
}

impl Entry<'_> {
    pub fn expired(&self, today: &str) -> bool {
        !self.struck && self.until.is_some_and(|until| until < today)
    }
}

/// `parseMemoryEntries`.
pub fn entries(text: &str) -> Vec<Entry<'_>> {
    let lines: Vec<&str> = text.split('\n').map(bare).collect();
    let fences = |line: &str| line.matches("```").count() % 2 == 1;
    let mut found = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let raw = lines[at];
        let Some(entry) = DATED.find(raw) else {
            at += 1;
            continue;
        };
        let part = |group: usize| &raw[entry.group(group).expect("the pattern has three")];
        let (mut open, mut to) = (fences(raw), at + 1);
        for (next, line) in lines.iter().enumerate().skip(at + 1) {
            let inside = line.starts_with([' ', '\t']) || line.starts_with("```");
            if DATED.find(line).is_some() || (!open && !inside) {
                break;
            }
            open ^= fences(line);
            if !open {
                to = next + 1;
            }
        }
        let rest = part(3);
        let body = without(&LAST_MARKS, rest);
        let body = body.strip_prefix("~~").unwrap_or(&body);
        let body = trimmed(body.strip_suffix("~~").unwrap_or(body)).to_owned();
        let until = UNTIL.find(rest).and_then(|until| until.group(1));
        found.push(Entry {
            from: at,
            to,
            raw,
            prefix: part(1),
            date: part(2),
            body,
            until: until.map(|until| &rest[until]),
            struck: rest.starts_with("~~"),
        });
        at = to;
    }
    found
}

/// Text on one line, but for a block of code (`normaliseEntryText`).
pub fn plain(text: &str) -> String {
    let text = BULLET.replace(trimmed(text), "");
    if text.contains("```") {
        return text.replace('\n', "\n  ");
    }
    BLANKS.replace_all(&BREAK.replace_all(&text, " "), " ")
}

/// Who said it where, and when.
pub struct Stamp<'a> {
    pub source: &'a str,
    pub today: &'a str,
}

impl Stamp<'_> {
    fn entry(&self, said: &str, until: Option<&str>) -> String {
        let said = without(&LAST_UNTIL, &plain(said));
        let until = until.map(|until| format!(" · until {until}"));
        format!(
            "- {} · {}{said}{}",
            self.today,
            from(self.source),
            until.unwrap_or_default()
        )
    }
}

fn from(source: &str) -> String {
    let source = one_line(&source.replace('·', "-"));
    match cut_at(&source, 80) {
        "" => String::new(),
        source => format!("from {source} · "),
    }
}

pub fn added(base: &str, entry: &str) -> String {
    let gap = if base.is_empty() || base.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{base}{gap}{entry}\n")
}

/// The line around `at..to` of the text.
fn line_at(text: &str, at: usize, to: usize) -> (usize, usize) {
    let start = text[..at].rfind('\n').map_or(0, |found| found + 1);
    let end = text[to..].find('\n').map_or(text.len(), |found| to + found);
    (start, end)
}

pub struct Edit<'a> {
    pub action: &'a str,
    pub said: &'a str,
    pub old: &'a str,
    pub until: Option<&'a str>,
}

/// The text after one change, and the entry it added or wrote anew (`editMemoryText`).
fn edited(current: &str, edit: &Edit, stamp: &Stamp) -> Result<(String, Option<String>), String> {
    if edit.action == "append" {
        let entry = stamp.entry(edit.said, edit.until);
        return Ok((added(current, &entry), Some(entry)));
    }
    let old = edit.old;
    let at = current.find(old).ok_or(NOT_ONCE)?;
    let step = current[at..].chars().next().map_or(1, char::len_utf8);
    if current[at + step..].contains(old) {
        return Err(NOT_ONCE.into());
    }
    let to = at + old.len();
    let (start, end) = line_at(current, at, to);
    let line = &current[start..end];
    let parts = |line: &str| {
        let found = DATED.find(line)?;
        let part = |group: usize| line[found.group(group).expect("it has three")].to_owned();
        Some((part(1), part(3)))
    };
    let own = parts(line).filter(|_| !old.contains('\n'));
    // Past the line and its break.
    let past = |text: &str, end: usize| end + usize::from(text[end..].starts_with('\n'));
    if edit.action == "remove" {
        let rest = format!("{}{}", &current[start..at], &current[to..end]);
        let left = parts(&rest).filter(|_| own.is_some());
        let empty = |(_, body): (String, String)| {
            trimmed(&without(&MARKS, &body).replace("~~", "")).is_empty()
        };
        if left.is_some_and(empty) {
            let next = format!("{}{}", &current[..start], &current[past(current, end)..]);
            return Ok((next, None));
        }
        let next = format!("{}{}", &current[..at], &current[to..]);
        let (start, end) = line_at(&next, at, at);
        let first = at == 0 || next[..at].ends_with('\n');
        return Ok(match () {
            () if BARE.find(&next[start..end]).is_some() => {
                let after = past(&next, end);
                (format!("{}{}", &next[..start], &next[after..]), None)
            }
            () if first && next[at..].starts_with('\n') => {
                (format!("{}{}", &next[..at], &next[at + 1..]), None)
            }
            () => (next, None),
        });
    }
    let replaced = |line: &str| format!("{}{line}{}", &current[..start], &current[end..]);
    if edit.action == "supersede" {
        if old.contains('\n') {
            return Err(
                "supersede works on one entry line at a time; give oldText from a single entry."
                    .into(),
            );
        }
        let loose = BULLET.replace(line, "");
        let (prefix, body) = own.unwrap_or_else(|| {
            let prefix = if loose == line { "" } else { "- " };
            (prefix.to_owned(), loose)
        });
        if body.starts_with("~~") {
            return Err("That entry is already struck through. Replace or remove it, or append the new fact on its own.".into());
        }
        let struck = format!("{prefix}~~{body}~~ · superseded {}", stamp.today);
        let entry = stamp.entry(edit.said, edit.until);
        return Ok((added(&replaced(&struck), &entry), Some(entry)));
    }
    let Some((prefix, _)) = own else {
        return Ok((
            format!("{}{}{}", &current[..at], edit.said, &current[to..]),
            None,
        ));
    };
    let said = TYPED.replace(edit.said, "");
    let swapped = format!("{}{said}{}", &current[start..at], &current[to..end]);
    let body = parts(&swapped).map_or_else(|| plain(&swapped), |(_, body)| body);
    let entry = format!(
        "{prefix}{} · updated {}",
        without(&UPDATED, &body),
        stamp.today
    );
    Ok((replaced(&entry), Some(entry)))
}

pub fn is_core(said: &str) -> bool {
    CORE.find(said).is_some()
}

fn is_over(text: &str) -> bool {
    line_count(text) > MAX_LINES || text.len() > MAX_BYTES
}

/// Moves the oldest entries out until the rest is what a conversation loads (`makeRoom`).
fn room(text: &str, today: &str, keep: Option<&str>) -> (String, Vec<String>) {
    if !is_over(text) {
        return (text.to_owned(), Vec::new());
    }
    let all: Vec<&str> = text.split('\n').collect();
    let keep = keep.and_then(|keep| keep.split('\n').next()).map(bare);
    let rank = |entry: &Entry| match entry {
        entry if entry.struck => 0,
        entry if entry.expired(today) => 1,
        _ => 2,
    };
    let mut order = entries(text);
    order.retain(|entry| Some(entry.raw) != keep && (rank(entry) < 2 || !is_core(&entry.body)));
    order.sort_by_key(|entry| (rank(entry), entry.date, entry.from));
    let whole = |entry: &Entry| all[entry.from..entry.to].join("\n");
    let (mut lines, mut bytes) = (line_count(text), text.len());
    let movable: usize = order.iter().map(|entry| entry.to - entry.from).sum();
    let weight: usize = order.iter().map(|entry| whole(entry).len() + 1).sum();
    if lines.saturating_sub(movable) > MAX_LINES || bytes.saturating_sub(weight) > MAX_BYTES {
        return (text.to_owned(), Vec::new());
    }
    let mut out = Vec::new();
    for entry in order {
        if lines <= MAX_LINES && bytes <= MAX_BYTES {
            break;
        }
        lines -= entry.to - entry.from;
        bytes = bytes.saturating_sub(whole(&entry).len() + 1);
        out.push(entry);
    }
    out.sort_by_key(|entry| entry.from);
    let gone = |at: usize| out.iter().any(|entry| (entry.from..entry.to).contains(&at));
    let kept = all.iter().enumerate().filter(|(at, _)| !gone(*at));
    let kept: Vec<&str> = kept.map(|(_, line)| *line).collect();
    (kept.join("\n"), out.iter().map(whole).collect())
}

/// Lines no date is on, which the size rule never moves.
fn undated(text: &str) -> Vec<&str> {
    let dated = entries(text);
    let lines = text.split('\n').map(|line| trimmed(bare(line))).enumerate();
    let own = |at: usize| {
        dated
            .iter()
            .any(|entry| (entry.from..entry.to).contains(&at))
    };
    let kept = lines.filter(|(at, line)| !line.is_empty() && !line.starts_with('#') && !own(*at));
    kept.map(|(_, line)| line).collect()
}

/// The one entry of the archive that still holds and has the passage.
fn archived<'a>(text: &'a str, old: &str, today: &str) -> Option<Entry<'a>> {
    let lines: Vec<&str> = text.split('\n').map(bare).collect();
    let mut found = entries(text);
    found.retain(|entry| {
        let whole = lines[entry.from..entry.to].join("\n");
        !entry.struck
            && !entry.expired(today)
            && !entry.raw.contains(" · expired ")
            && whole.contains(old)
    });
    found.pop().filter(|_| found.is_empty())
}

fn folded(text: &str) -> String {
    let text: String = text.nfkc().collect::<String>().to_lowercase();
    let text = text.replace(['‘', '’', 'ʼ'], "'").replace(['“', '”'], "\"");
    one_line(&text)
}

/// Whether a note names the passage in whole words. `None` for one too short to name anything (`passageMatcher`).
fn naming(passage: &str) -> Option<impl Fn(&str) -> bool> {
    let passage = folded(passage);
    let long = passage.chars().filter(|c| c.is_alphanumeric()).count() >= 3;
    long.then_some(move |text: &str| {
        let text = folded(text);
        let mut found = text.match_indices(&passage);
        found.any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + passage.len()..].chars().next();
            ![before, after]
                .iter()
                .flatten()
                .any(|c| c.is_alphanumeric())
        })
    })
}

/// The text without each note that names it, and those notes (`withoutMentions`).
fn forgotten(text: &str, names: &impl Fn(&str) -> bool) -> (String, Vec<String>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut gone = vec![false; lines.len()];
    let mut own = gone.clone();
    let mut removed = Vec::new();
    for entry in entries(text) {
        own[entry.from..entry.to].fill(true);
        let more = lines[entry.from + 1..entry.to].iter().copied();
        let whole: Vec<&str> = std::iter::once(&*entry.body).chain(more).collect();
        if names(&whole.join("\n")) {
            gone[entry.from..entry.to].fill(true);
            removed.push(entry.body);
        }
    }
    let mut header = lines.first().is_some_and(|line| trimmed(line) == "---");
    for (at, line) in lines.iter().enumerate() {
        if at > 0 && header && trimmed(line) == "---" {
            header = false;
            continue;
        }
        if header || own[at] || trimmed(line).starts_with('#') {
            continue;
        }
        let said = LOOSE_BULLET.replace(line, "").replace("~~", "");
        let said = trimmed(&said);
        if !said.is_empty() && names(said) {
            gone[at] = true;
            removed.push(said.to_owned());
        }
    }
    let kept = lines.iter().zip(gone).filter(|(_, gone)| !gone);
    let kept: Vec<&str> = kept.map(|(line, _)| *line).collect();
    (kept.join("\n"), removed)
}

fn is_day(text: &str) -> bool {
    text.len() == 10 && text.parse::<jiff::civil::Date>().is_ok()
}

/// The text without the entries that no longer hold.
fn live(text: &str, today: &str) -> String {
    let over = entries(text);
    let over = |at: usize| {
        let mut over = over
            .iter()
            .filter(|entry| entry.struck || entry.expired(today));
        over.any(|entry| (entry.from..entry.to).contains(&at))
    };
    let kept = text.split('\n').enumerate().filter(|(at, _)| !over(*at));
    kept.map(|(_, line)| line).collect::<Vec<_>>().join("\n")
}

fn few(lines: &[impl AsRef<str>]) -> String {
    let first = |line: &str| line.split('\n').next().unwrap_or_default().to_owned();
    let mut shown: Vec<String> = lines
        .iter()
        .take(5)
        .map(|line| first(line.as_ref()))
        .collect();
    if lines.len() > 5 {
        shown.push(format!("…and {} more", lines.len() - 5));
    }
    shown.join("\n")
}

pub fn why(refused: Refused) -> String {
    match refused {
        Refused::Asked(_, why) => why,
        Refused::Told(_, body) => text(&body, "error").to_owned(),
        Refused::Failed(error) => format!("the note was not saved: {error}"),
    }
}

impl Server {
    /// The conversation as a note names where it came from.
    fn source(&self, asker: &Asker) -> String {
        let roster = self.roster();
        let record = roster.bot(&asker.bot).and_then(|bot| bot.record().ok());
        let record = record.unwrap_or_default();
        let mut tasks = record["tasks"].as_array().into_iter().flatten();
        let task = tasks.find(|task| task["threadId"] == *asker.thread);
        match task.map_or("", |task| text(task, "title")) {
            "" => format!("thread {}", asker.thread),
            title => {
                let short = cut_at(title, 60);
                let more = if short.len() < title.len() { "…" } else { "" };
                format!("chat {}", Value::from(format!("{short}{more}")))
            }
        }
    }

    pub(crate) fn memory_log(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let said = text(asked, "text");
        if trimmed(said).is_empty() {
            return Err("memory_log needs text: one line about what happened.".into());
        }
        let said = Held::read(&self.data)?.redact(said);
        let at = local_time(now());
        let source = from(&self.source(asker));
        let line = format!(
            "- {:02}:{:02} · {source}{}",
            at.hour,
            at.minute,
            plain(&said)
        );
        let path = format!("memory/log/{}.md", at.date);
        self.memory
            .write_note(
                &self.data,
                &asker.bot,
                &path,
                &By::bot("memory_log", &asker.thread),
                |log| Ok(added(log, &line)),
            )
            .map_err(why)?;
        Ok(format!("Logged to {path}: {line}"))
    }

    pub(crate) fn memory_update(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let action = text(asked, "action");
        let (said, old) = (text(asked, "text"), text(asked, "old_text"));
        let known = [
            "append",
            "replace",
            "remove",
            "supersede",
            "forget",
            "prefer",
        ];
        let passage = ["remove", "forget"].contains(&action);
        let alone = ["append", "prefer"].contains(&action);
        if !known.contains(&action)
            || (!passage && trimmed(said).is_empty())
            || (!alone && trimmed(old).is_empty())
        {
            return Err("Use memory_update action=append with text, replace or supersede with text and old_text, remove with old_text, forget with old_text naming what to forget, or prefer with text: one standing preference of the person.".into());
        }
        if action == "append" && !trimmed(old).is_empty() {
            return Err("memory_update was not run: old_text is not used with append. Leave it out to add a new note, or use replace or supersede to change the passage it names.".into());
        }
        if action == "forget" {
            return self.forget_notes(asker, old);
        }
        if action == "prefer" {
            return self.prefer(asker, &one_line(said));
        }
        let lines = said.split('\n').count();
        if utf16_len(said) > ENTRY_CHARS || lines > ENTRY_LINES {
            return Err(format!(
                "text is {} characters over {lines} lines; keep it to one fact of at most {ENTRY_CHARS} characters and {ENTRY_LINES} lines.",
                utf16_len(said)
            ));
        }
        let until = Some(trimmed(text(asked, "until"))).filter(|until| !until.is_empty());
        if until.is_some_and(|until| !is_day(until) || !["append", "supersede"].contains(&action)) {
            return Err("until is a YYYY-MM-DD date, the last day the fact holds, and goes with append or supersede.".into());
        }
        let said = Held::read(&self.data)?.redact(said);
        let today = local_time(now()).date;
        let source = self.source(asker);
        let stamp = Stamp {
            source: &source,
            today: &today,
        };
        let by = By::bot("memory_update", &asker.thread);
        let mut edit = Edit {
            action,
            said: &said,
            old,
            until,
        };
        let _alone = self
            .noting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let read = |path: &str| self.memory.note(&self.data, &asker.bot, path).map_err(why);
        let current = read(INDEX)?;
        let archive = read(ARCHIVE)?;
        let here = live(&current, &today).contains(old);
        let there = archived(&archive, old, &today).filter(|_| action == "supersede" && !here);
        if there.is_some() {
            edit.action = "append";
        }
        let write = |path: &str, text: &str| {
            let done = self
                .memory
                .write_note(&self.data, &asker.bot, path, &by, |_| Ok(text.to_owned()));
            done.map_err(why)
        };
        let base = if is_seed(&current) { "" } else { &*current };
        let (next, entry) = edited(base, &edit, &stamp)?;
        let (next, moved) = room(&next, &today, entry.as_deref());
        let mut archive_next = archive.clone();
        if let Some(old) = &there {
            let mut lines: Vec<&str> = archive.split('\n').collect();
            let struck = format!("{}~~{}~~ · superseded {today}", old.prefix, old.body);
            lines[old.from] = &struck;
            archive_next = lines.join("\n");
        }
        for one in &moved {
            let (first, more) = one
                .split_once('\n')
                .map_or((&**one, None), |(first, more)| (first, Some(more)));
            let mut line = format!("{} · moved {today}", bare(first));
            if let Some(more) = more {
                line = format!("{line}\n{more}");
            }
            archive_next = added(&archive_next, &line);
        }
        // The archive first: a line never leaves MEMORY.md before it is there.
        if !moved.is_empty() {
            write(ARCHIVE, &archive_next)?;
        }
        write(INDEX, &next)?;
        if moved.is_empty() && there.is_some() {
            write(ARCHIVE, &archive_next)?;
        }
        let mut told = "Memory updated.".to_owned();
        if let Some(entry) = &entry {
            told.push_str(&format!(" Entry: {entry}"));
        }
        if is_over(&next) {
            told.push_str("\nSaved, but the lines that never move out of MEMORY.md (hand-written ones, health and safety facts) fill what loads each session, so the newest entries do not load. Tell the person their saved notes are full, and that they can remove ones they no longer need under What it remembers in your panel.");
        }
        if !moved.is_empty() {
            let many = match moved.len() {
                1 => "1 older entry".to_owned(),
                many => format!("{many} older entries"),
            };
            told.push_str(&format!("\nTo stay within what loads each session, moved {many} to your archive (session_search finds them):\n{}", few(&moved)));
            let loose = undated(&next);
            if !loose.is_empty() {
                let (many, them) = match loose.len() {
                    1 => ("1 line has".to_owned(), "it"),
                    many => (format!("{many} lines have"), "them"),
                };
                told.push_str(&format!("\n{many} no date, so the size rule never moves {them} and dated entries go first, even new ones:\n{}\nTo let one move like the rest, remove it and append it again (that dates it), or just remove it if it no longer holds.", few(&loose)));
            }
        }
        Ok(told)
    }

    /// Takes every note that names the passage out of the bot's files, and out of About me where a bot had put it.
    fn forget_notes(&self, asker: &Asker, passage: &str) -> Result<String, String> {
        let names = naming(passage).ok_or(
            "forget needs old_text: a few words that name what to forget, at least three letters.",
        )?;
        let by = By::bot("memory_update", &asker.thread);
        let _alone = self
            .noting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut facts: Vec<String> = Vec::new();
        for path in self.memory.notes(&self.data, &asker.bot) {
            let current = self
                .memory
                .note(&self.data, &asker.bot, &path)
                .map_err(why)?;
            if is_seed(&current) {
                continue;
            }
            let (next, removed) = forgotten(&current, &names);
            if !removed.is_empty() {
                let done = self
                    .memory
                    .write_note(&self.data, &asker.bot, &path, &by, |_| Ok(next));
                done.map_err(why)?;
                facts.extend(removed);
            }
        }
        let theirs = self.persons_own(asker).is_ok();
        let about = if theirs {
            self.unlearn_named(&names).map_err(why)?
        } else {
            Vec::new()
        };
        let everyone = !about.is_empty();
        facts.extend(about);
        let mut seen = Vec::new();
        facts.retain(|fact| {
            !seen.contains(fact) && {
                seen.push(fact.clone());
                true
            }
        });
        if facts.is_empty() {
            return Ok(format!(
                "Nothing saved mentions {}: not in your notes, not in what bots added to About me. Try other words for it once; if nothing matches, tell the person it was not saved. What they wrote into About me themselves they change in Settings.",
                Value::from(passage)
            ));
        }
        let shown = facts
            .iter()
            .take(8)
            .map(|fact| Value::from(fact.as_str()).to_string());
        let shown = shown.collect::<Vec<_>>().join(", ");
        let more = match facts.len().saturating_sub(8) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let about = if everyone {
            ", About me included, which all their bots read"
        } else {
            ""
        };
        Ok(format!(
            "Forgotten everywhere it was saved{about}: {shown}{more}. Confirm to the person in one plain line what you forgot."
        ))
    }

    /// One standing wish of the person, for every bot.
    fn prefer(&self, asker: &Asker, said: &str) -> Result<String, String> {
        if said.is_empty() || utf16_len(said) > 300 {
            return Err("prefer needs text: the person's preference as one short line, at most 300 characters.".into());
        }
        if self.persons_own(asker).is_err() {
            return Err("Only work one person began with their own words can save their preference: ask them to say it in their own chat with you.".into());
        }
        let said = Held::read(&self.data)?.redact(said);
        let name = self.roster().bot(&asker.bot).map(|bot| bot.name());
        let new = self
            .learn(&said, (&asker.bot, &name.unwrap_or_default()))
            .map_err(why)?;
        Ok(match new {
            true => "Saved in the person's About me, which every bot reads in their work. Don't pass it on to other bots or save it in your own notes too.",
            false => "Already in the person's About me: nothing to save or pass on.",
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_note_changes_as_the_node_server_changes_it() {
        let cases: Value = serde_json::from_str(include_str!("memory_notes.vectors.json")).unwrap();
        for case in cases["edits"].as_array().unwrap() {
            let edit = Edit {
                action: text(case, "action"),
                said: text(case, "text"),
                old: text(case, "oldText"),
                until: case["until"].as_str(),
            };
            let stamp = Stamp {
                source: text(case, "source"),
                today: "2026-05-04",
            };
            let read = match edited(text(case, "current"), &edit, &stamp) {
                Ok((next, entry)) => json!({ "next": next, "entry": entry }),
                Err(why) => json!({ "error": why }),
            };
            assert_eq!(read, case["read"], "{case}");
        }
        for case in cases["forgets"].as_array().unwrap() {
            let read =
                naming(text(case, "passage")).map(|names| forgotten(text(case, "current"), &names));
            assert_eq!(json!(read), case["read"], "{case}");
        }
    }

    #[test]
    fn the_oldest_notes_make_room_and_what_must_load_stays() {
        let day = |at: usize| {
            format!(
                "- 2026-01-{:02} · note {at} {}",
                at % 28 + 1,
                "x".repeat(200)
            )
        };
        let mut text =
            "- 2025-01-01 · allergic to peanuts\n- 2025-06-01 · ~~old~~ · superseded 2025-07-01\n"
                .to_owned();
        for at in 0..130 {
            text.push_str(&day(at));
            text.push('\n');
        }
        let newest = day(0);
        let (kept, moved) = room(&text, "2026-05-04", Some(&newest));
        assert!(!is_over(&kept) && kept.contains("peanuts") && kept.contains(&newest));
        assert!(moved[0].contains("~~old~~") && !kept.contains("~~old~~"));
        assert_eq!(line_count(&kept) + moved.len(), line_count(&text));
    }
}
