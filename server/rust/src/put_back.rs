//! Putting back the files a turn changed. Before and after a turn the working folder is copied into a Git repository
//! of the app's own (`checkpoints/<bot>/turns-*`), and what differs is kept with it for a week. A file is only ever
//! replaced or removed while it still is what the turn left, so nothing done since is lost.
//! Security: the copy holds the person's files, so what is usually secret stays out whatever a `.gitignore` says, and
//! no program or setting the folder names is used. Nothing is written through a link.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use hyper::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::changes::{Git, LIST_BYTES};
use crate::engine;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::sessions::now;
use crate::{admission, programs};

/// A turn waits this long at most, before it and after it.
const WAIT: Duration = Duration::from_secs(3);
/// The app waits for this when it quits.
const AFTERWARDS: Duration = Duration::from_secs(20);
const FILES_MAX: usize = 20_000;
const FILE_BYTES: u64 = 20 * 1024 * 1024;
const FOLDER_BYTES: u64 = 500 * 1024 * 1024;
const CHANGED_MAX: usize = 500;
/// More new files than this go into one pack: a file each takes ten times as long.
const PACKED_FROM: usize = 500;
const KEPT_MAX: usize = 100;
const SHOWN_MAX: &str = "--count=20";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const TOO_BIG: &str = "it is too big";
const SHADOW: &str = "turns-";
const ATTRIBUTES: &str = "* -text -ident -filter !working-tree-encoding\n";
const EXCLUDE: &str = "node_modules/
bower_components/
.pnpm-store/
.venv/
venv/
__pycache__/
.pytest_cache/
.mypy_cache/
.ruff_cache/
.tox/
.gradle/
Pods/
DerivedData/
dist/
build/
.next/
.nuxt/
.output/
.svelte-kit/
target/
coverage/
.cache/
.parcel-cache/
.turbo/
.vite/
.terraform/
*.log
*.tmp
*.swp
.DS_Store
";

/// Whether a file of this name usually holds a secret.
fn is_secret(name: &str) -> bool {
    let name = name.to_lowercase();
    let ends = [
        ".pem",
        ".key",
        ".p8",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".mobileprovision",
        ".kdbx",
    ];
    let whole = [
        ".npmrc",
        ".pypirc",
        ".netrc",
        ".pgpass",
        ".git-credentials",
        ".ssh",
        ".aws",
        ".gnupg",
        ".openmausbot-secrets",
    ];
    let starts = [
        ".env",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        "credentials",
        "secrets.",
        "service-account",
    ];
    ends.iter().any(|end| name.ends_with(end))
        || whole.contains(&&*name)
        || starts.iter().any(|start| name.starts_with(start))
        || name.contains(".env.")
        || name.ends_with(".env")
}

/// Its mode and its contents' name in Git.
type Version = (String, String);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct File {
    path: String,
    before: Option<Version>,
    after: Option<Version>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    at: u64,
    files: Vec<File>,
}

struct Snapshot {
    tree: String,
    /// What is in the folder and not in the copy; a folder's ends in `/`.
    left_out: Vec<String>,
}

struct Shadow {
    folder: PathBuf,
    dir: PathBuf,
}

fn is_word(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn names(said: &[u8]) -> Result<Vec<String>, String> {
    let said = std::str::from_utf8(said).map_err(|_| "a name in it is not text")?;
    let names = said.split('\0').filter(|name| !name.is_empty());
    Ok(names.map(str::to_owned).collect())
}

fn listed(paths: &[&str]) -> Vec<u8> {
    paths
        .iter()
        .flat_map(|path| [path.as_bytes(), b"\0"].concat())
        .collect()
}

/// Whether no folder on the way to the file is a link.
fn reached_plainly(folder: &Path, path: &Path, known: &mut HashMap<PathBuf, bool>) -> bool {
    let Some(parent) = path.parent().filter(|parent| *parent != Path::new("")) else {
        return true;
    };
    if let Some(plain) = known.get(parent) {
        return *plain;
    }
    let plain = reached_plainly(folder, parent, known)
        && fs::symlink_metadata(folder.join(parent)).is_ok_and(|found| found.is_dir());
    known.insert(parent.to_owned(), plain);
    plain
}

fn is_executable(found: &fs::Metadata) -> bool {
    found.mode() & 0o100 != 0
}

impl Shadow {
    fn of(data: &Path, bot: &str, folder: &Path) -> Self {
        let key = Sha256::digest(folder.as_os_str().as_encoded_bytes());
        let key: String = key
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let dir = data.join("checkpoints").join(bot);
        Self {
            folder: folder.to_owned(),
            dir: dir.join(format!("{SHADOW}{key}")),
        }
    }

    fn git(&self, until: Instant) -> Git<'_> {
        Git::apart(&self.folder, &self.dir, until)
    }

    fn is_made(&self) -> bool {
        self.dir.join("info/attributes").is_file()
    }

    fn make(&self) -> Result<(), String> {
        if self.is_made() {
            return Ok(());
        }
        for part in ["info", "objects", "refs"] {
            engine::private_dir(&self.dir.join(part)).map_err(|why| why.to_string())?;
        }
        // On a disk where two spellings are one file, taking them for two would lose the file.
        let folded = cfg!(target_os = "macos");
        let config = format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tfilemode = true\n\tignorecase = {folded}\n\tprecomposeunicode = {folded}\n"
        );
        for (name, text) in [
            ("HEAD", "ref: refs/heads/none\n"),
            ("config", &*config),
            ("tidied", ""),
            ("info/exclude", EXCLUDE),
            ("info/attributes", ATTRIBUTES),
        ] {
            fs::write(self.dir.join(name), text).map_err(|why| why.to_string())?;
        }
        Ok(())
    }

    /// Copies the folder as it is now.
    fn snapshot(&self, until: Instant) -> Result<Snapshot, String> {
        self.make()?;
        let _ = fs::remove_file(self.dir.join("index.lock"));
        let mut git = self.git(until);
        let list = |more: &[&str]| {
            let asked = [&["ls-files", "-z"], more].concat();
            match git.run(&asked, LIST_BYTES, &[0])? {
                (said, true) => names(&said),
                (_, false) => Err(TOO_BIG.to_owned()),
            }
        };
        let known = list(&["-c"])?;
        let others = list(&["-o", "--exclude-standard"])?;
        if known.len() + others.len() > FILES_MAX {
            return Err(TOO_BIG.into());
        }
        let mut left_out = list(&["-o", "-i", "--exclude-standard", "--directory"])?;
        let mut plain = HashMap::new();
        let mut bytes = 0;
        let mut wanted = Vec::new();
        for path in known.iter().chain(&others) {
            let at = Path::new(path);
            let found = fs::symlink_metadata(self.folder.join(at));
            let Ok(found) = found else { continue };
            let taken = !path.ends_with('/')
                && found.is_file()
                && found.len() <= FILE_BYTES
                && found.mode() & 0o400 != 0
                && !path.split('/').any(is_secret)
                && reached_plainly(&self.folder, at, &mut plain);
            if taken {
                bytes += found.len();
                wanted.push(path.as_str());
            } else {
                left_out.push(path.clone());
            }
        }
        if bytes > FOLDER_BYTES {
            return Err(TOO_BIG.into());
        }
        let kept: HashSet<&str> = wanted.iter().copied().collect();
        let gone = known.iter().map(String::as_str);
        let gone: Vec<&str> = gone.filter(|path| !kept.contains(path)).collect();
        let change = ["update-index", "-z", "--force-remove", "--stdin"];
        if !gone.is_empty() {
            git.feed(&change, listed(&gone), 0, &[0])?;
        }
        if others.len() > PACKED_FROM {
            git.set("core.bigFileThreshold", "1");
        }
        let change = ["update-index", "-z", "--add", "--remove", "--stdin"];
        git.feed(&change, listed(&wanted), 0, &[0])?;
        let tree = git.line(&["write-tree"]).ok_or("it could not be copied")?;
        Ok(Snapshot { tree, left_out })
    }

    fn differences(
        &self,
        before: &Snapshot,
        after: &Snapshot,
        git: &Git,
    ) -> Result<Vec<File>, String> {
        let asked = [
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            &before.tree,
            &after.tree,
        ];
        let (said, whole) = git.run(&asked, LIST_BYTES, &[0])?;
        if !whole {
            return Err(TOO_BIG.into());
        }
        let said = names(&said)?;
        let mut files = Vec::new();
        for pair in said.chunks_exact(2) {
            let words: Vec<&str> = pair[0].trim_start_matches(':').split(' ').collect();
            let [was, is, old, new, _] = words[..] else {
                return Err("git compared it in another form".into());
            };
            let version = |mode: &str, name: &str| {
                (mode != "000000").then(|| (mode.to_owned(), name.to_owned()))
            };
            files.push(File {
                path: pair[1].clone(),
                before: version(was, old),
                after: version(is, new),
            });
        }
        let was_there = |path: &str| {
            before.left_out.iter().any(|out| match out.ends_with('/') {
                true => path.starts_with(&**out),
                false => path == out,
            })
        };
        files.retain(|file| match (&file.before, &file.after) {
            (None, _) => !was_there(&file.path),
            (_, None) => fs::symlink_metadata(self.folder.join(&file.path)).is_err(),
            _ => true,
        });
        Ok(files)
    }

    /// Keeps what a turn changed, if anything.
    fn keep(&self, before: &Snapshot, thread: &str, turn: &str, at: u64) -> Result<(), String> {
        let until = Instant::now() + WAIT;
        let after = self.snapshot(until)?;
        if after.tree == before.tree {
            return Ok(());
        }
        let git = self.git(until);
        let files = self.differences(before, &after, &git)?;
        if files.is_empty() || files.len() > CHANGED_MAX {
            return Ok(());
        }
        let commit = |asked: &[&str], words: String| {
            let (said, _) = git.feed(asked, words.into_bytes(), 1024, &[0])?;
            Ok::<_, String>(String::from_utf8_lossy(&said).trim().to_owned())
        };
        let first = commit(&["commit-tree", &before.tree], "before".into())?;
        let record = serde_json::to_string(&Record { at, files }).map_err(|why| why.to_string())?;
        let last = commit(&["commit-tree", &after.tree, "-p", &first], record)?;
        let name = format!("refs/turns/{thread}/{at}-{turn}");
        git.run(&["update-ref", &name, &last], 1024, &[0])?;
        Ok(())
    }

    fn refs(&self, git: &Git, under: &str) -> Result<Vec<String>, String> {
        let asked = ["for-each-ref", "--format=%(refname)%00", under];
        let (said, _) = git.run(&asked, LIST_BYTES, &[0])?;
        let mut refs = names(&said)?;
        refs.iter_mut()
            .for_each(|name| *name = name.trim().to_owned());
        refs.retain(|name| !name.is_empty());
        Ok(refs)
    }

    fn drop_refs(&self, git: &Git, gone: &[String]) -> Result<(), String> {
        if gone.is_empty() {
            return Ok(());
        }
        let gone: String = gone.iter().map(|name| format!("delete {name}\n")).collect();
        let asked = ["update-ref", "--stdin"];
        git.feed(&asked, gone.into_bytes(), 1024, &[0]).map(drop)
    }

    fn is_untidy(&self) -> bool {
        let tidied = fs::metadata(self.dir.join("tidied")).and_then(|file| file.modified());
        tidied.is_ok_and(|at| at.elapsed().is_ok_and(|since| since > DAY))
    }

    /// Lets go of what is too old, and of the copies nothing needs any more.
    fn tidy(&self) -> Result<(), String> {
        let git = self.git(Instant::now() + AFTERWARDS);
        let oldest = now() as u64 - KEPT.as_millis() as u64;
        let mut turns: Vec<(u64, String)> = self
            .refs(&git, "refs/turns")?
            .into_iter()
            .map(|name| {
                let (_, last) = name.rsplit_once('/').unwrap_or_default();
                let at = last.split_once('-').and_then(|(at, _)| at.parse().ok());
                (at.unwrap_or(0), name)
            })
            .collect();
        turns.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let gone = turns.into_iter().enumerate();
        let gone = gone.filter(|(place, (at, _))| *place >= KEPT_MAX || *at < oldest);
        let gone: Vec<String> = gone.map(|(_, (_, name))| name).collect();
        let marks: BTreeSet<String> = self.refs(&git, "refs/back")?.into_iter().collect();
        let mut all = gone.clone();
        let mark = |name: &String| name.replacen("refs/turns/", "refs/back/", 1);
        all.extend(gone.iter().map(mark).filter(|name| marks.contains(name)));
        self.drop_refs(&git, &all)?;
        fs::write(self.dir.join("tidied"), "").map_err(|why| why.to_string())?;
        let asked = ["gc", "--quiet", "--force", "--prune=now"];
        git.run(&asked, 1024, &[0]).map(drop)
    }

    /// Newest first, with whether each is put back.
    fn kept(&self, thread: &str) -> Result<Vec<(String, Record, bool)>, String> {
        if !self.is_made() || !is_word(thread) {
            return Ok(Vec::new());
        }
        let git = self.git(Instant::now() + WAIT);
        let asked = [
            "for-each-ref",
            "--sort=-refname",
            SHOWN_MAX,
            "--format=%(refname)%00%(contents)%00",
            &format!("refs/turns/{thread}/"),
        ];
        let (said, whole) = git.run(&asked, LIST_BYTES, &[0])?;
        let mut said: Vec<String> = names(&said)?;
        if !whole {
            said.pop();
        }
        let back = self.refs(&git, &format!("refs/back/{thread}/"))?;
        let oldest = now() as u64 - KEPT.as_millis() as u64;
        let kept = said.chunks_exact(2).filter_map(|pair| {
            let (_, name) = pair[0].trim().rsplit_once('/')?;
            let record: Record = serde_json::from_str(&pair[1]).ok()?;
            let is_back = back.iter().any(|one| one.ends_with(&format!("/{name}")));
            (record.at >= oldest).then(|| (name.to_owned(), record, is_back))
        });
        Ok(kept.collect())
    }

    /// Makes a file what it was on the other side of the turn, if it still is `have`.
    fn change(
        &self,
        git: &Git,
        path: &str,
        have: Option<&Version>,
        want: Option<&Version>,
    ) -> Result<bool, String> {
        let said = |why: std::io::Error| why.to_string();
        let at = self.folder.join(path);
        let read = |(_, name): &Version| {
            let (bytes, whole) = git.run(&["cat-file", "blob", name], FILE_BYTES, &[0])?;
            whole.then_some(bytes).ok_or("it is too big".to_owned())
        };
        let runs = |(mode, _): &Version| mode == "100755";
        let found = match fs::symlink_metadata(&at) {
            Ok(found) if found.is_dir() && have.is_none() => {
                if fs::remove_dir(&at).is_err() {
                    return Ok(false);
                }
                None
            }
            Ok(found) => Some(found),
            Err(why) if matches!(why.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                None
            }
            Err(why) => return Err(why.to_string()),
        };
        let parents = Path::new(path).ancestors().skip(1);
        let linked = parents
            .filter(|parent| *parent != Path::new(""))
            .any(|parent| {
                fs::symlink_metadata(self.folder.join(parent)).is_ok_and(|found| !found.is_dir())
            });
        let same = match (&found, have) {
            (None, None) => true,
            (Some(found), Some(have)) => {
                found.is_file()
                    && is_executable(found) == runs(have)
                    && found.len() <= FILE_BYTES
                    && fs::read(&at).map_err(said)? == read(have)?
            }
            _ => false,
        };
        if linked || !same {
            return Ok(false);
        }
        let Some(want) = want else {
            fs::remove_file(&at).map_err(said)?;
            return Ok(true);
        };
        let bytes = read(want)?;
        let parent = at.parent().expect("a file is in a folder");
        fs::create_dir_all(parent).map_err(said)?;
        let mode = found.map_or(0o644, |found| found.mode() & 0o777);
        let mode = match runs(want) {
            true => mode | (mode & 0o444) >> 2,
            false => mode & !0o111,
        };
        let new = parent.join(format!(".omb-{}", engine::uuid()));
        let made = fs::write(&new, bytes)
            .and_then(|()| fs::set_permissions(&new, fs::Permissions::from_mode(mode)))
            .and_then(|()| fs::rename(&new, &at));
        if made.is_err() {
            let _ = fs::remove_file(&new);
        }
        made.map_err(said).map(|()| true)
    }

    /// The files that were left as they are, because they are no longer what the turn or the last press left.
    fn put_back(
        &self,
        turn: &str,
        thread: &str,
        undo: bool,
    ) -> Result<Option<Vec<String>>, String> {
        let kept = self.kept(thread)?;
        let of = |name: &str| name.split_once('-').is_some_and(|(_, id)| id == turn);
        let Some((name, record, is_back)) = kept.into_iter().find(|(name, ..)| of(name)) else {
            return Ok(None);
        };
        if is_back != undo {
            return Ok(Some(Vec::new()));
        }
        let git = self.git(Instant::now() + AFTERWARDS);
        let mut steps: Vec<_> = record
            .files
            .iter()
            .map(|file| match undo {
                true => (&file.path, file.before.as_ref(), file.after.as_ref()),
                false => (&file.path, file.after.as_ref(), file.before.as_ref()),
            })
            .collect();
        steps.sort_by_key(|(_, _, want)| want.is_some());
        let mut left = Vec::new();
        for (path, have, want) in &steps {
            let changed = self.change(&git, path, *have, *want);
            if let Err(why) = &changed {
                eprintln!("omb-server: a file was not put back: {why}");
            }
            if changed != Ok(true) {
                left.push((*path).clone());
            }
        }
        if left.len() < steps.len() {
            let mark = format!("refs/back/{thread}/{name}");
            let turn = format!("refs/turns/{thread}/{name}");
            let asked = match undo {
                true => vec!["update-ref", "-d", &mark],
                false => vec!["update-ref", &mark, &turn],
            };
            git.run(&asked, 1024, &[0])?;
        }
        Ok(Some(left))
    }
}

/// Every copy of the app's own, whichever bot it is of.
fn shadows(data: &Path) -> Vec<Shadow> {
    let inside = |folder: &Path| {
        let found = fs::read_dir(folder).into_iter().flatten().flatten();
        let found = found.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
        found.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    let bots = inside(&data.join("checkpoints"));
    let dirs = bots.iter().flat_map(|bot| inside(bot));
    let ours = dirs.filter(|dir| {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with(SHADOW)
    });
    ours.map(|dir| Shadow {
        folder: dir.clone(),
        dir,
    })
    .collect()
}

/// Removes the copies of folders where nothing changed for as long as a turn is kept.
pub fn sweep(data: &Path) {
    for shadow in shadows(data) {
        let used = fs::metadata(shadow.dir.join("index")).and_then(|file| file.modified());
        let used = used.unwrap_or(SystemTime::UNIX_EPOCH);
        if used.elapsed().is_ok_and(|since| since > KEPT) {
            let _ = fs::remove_dir_all(&shadow.dir);
        }
    }
}

/// Lets go of what a deleted conversation's turns changed.
pub fn forget(data: &Path, thread: &str) {
    for shadow in shadows(data).iter().filter(|shadow| shadow.is_made()) {
        let git = shadow.git(Instant::now() + AFTERWARDS);
        let forgotten = shadow.refs(&git, "refs").and_then(|refs| {
            let own = |name: &String| name.split('/').nth(2) == Some(thread);
            let (gone, left): (Vec<_>, Vec<_>) = refs.into_iter().partition(own);
            match !gone.is_empty() && left.is_empty() {
                true => fs::remove_dir_all(&shadow.dir).map_err(|why| why.to_string()),
                false => shadow.drop_refs(&git, &gone),
            }
        });
        if let Err(why) = forgotten {
            eprintln!("omb-server: a deleted conversation's file copies stayed behind: {why}");
        }
    }
}

struct AtWork {
    id: String,
    folder: PathBuf,
    /// Something else worked there too, so what changed is not one turn's alone.
    shared: bool,
    putting_back: bool,
}

#[derive(Default)]
struct State {
    at_work: Vec<AtWork>,
    /// Too big, or not readable. Asked again once the app is started again.
    given_up: HashSet<PathBuf>,
}

#[derive(Default)]
pub struct Folders {
    state: Mutex<State>,
    freed: Condvar,
}

/// Leaves the folder when dropped.
struct Place<'a> {
    folders: &'a Folders,
    id: String,
}

impl Folders {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self, folder: &Path, putting_back: bool) -> Option<Place<'_>> {
        let over = |one: &AtWork| one.folder.starts_with(folder) || folder.starts_with(&one.folder);
        let mut state = self.state();
        if putting_back && state.at_work.iter().any(over) {
            return None;
        }
        while state
            .at_work
            .iter()
            .any(|one| one.putting_back && over(one))
        {
            let freed = self.freed.wait(state);
            state = freed.unwrap_or_else(PoisonError::into_inner);
        }
        let mut shared = false;
        for other in state.at_work.iter_mut().filter(|one| over(one)) {
            other.shared = true;
            shared = true;
        }
        let id = engine::uuid();
        state.at_work.push(AtWork {
            id: id.clone(),
            folder: folder.to_owned(),
            shared,
            putting_back,
        });
        Some(Place { folders: self, id })
    }
}

impl Place<'_> {
    fn is_shared(&self) -> bool {
        let state = self.folders.state();
        let own = state.at_work.iter().find(|one| one.id == self.id);
        own.is_none_or(|one| one.shared)
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.folders.state().at_work.retain(|one| one.id != self.id);
        self.folders.freed.notify_all();
    }
}

/// macOS answers for a Git that is not installed with a window that offers to install it.
fn has_git() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        let path = programs::path();
        let first = std::env::split_paths(&path)
            .map(|folder| folder.join("git"))
            .find(|git| git.is_file());
        match first {
            None => false,
            Some(git) if cfg!(target_os = "macos") && git == Path::new("/usr/bin/git") => {
                let tools = Command::new("/usr/bin/xcode-select").arg("-p").output();
                tools.is_ok_and(|told| told.status.success())
            }
            Some(_) => true,
        }
    })
}

/// Whether a folder is one work is done in, not one that holds everything a person has.
fn is_workplace(data: &Path, folder: &Path) -> bool {
    let real = |path: PathBuf| path.canonicalize().unwrap_or(path);
    let home = real(PathBuf::from(std::env::var_os("HOME").unwrap_or_default()));
    let data = real(data.to_owned());
    let whole = ["Desktop", "Documents", "Downloads", "Library"];
    !home.starts_with(folder)
        && !data.starts_with(folder)
        && !whole.iter().any(|name| real(home.join(name)) == folder)
        && (!folder.starts_with(&data) || folder.starts_with(data.join("task-workspaces")))
}

/// A turn's working folder while it runs.
pub(crate) struct Watched<'a> {
    place: Place<'a>,
    shadow: Shadow,
    before: Option<Snapshot>,
    is_slow: bool,
}

impl Watched<'_> {
    /// The turn is over: keeps what it changed. What is left to do afterwards, if anything.
    pub(crate) fn turn_ended(mut self, thread: &str, turn: &str) -> Option<Self> {
        if let Some(before) = self.before.take()
            && !self.place.is_shared()
            && let Err(why) = self.shadow.keep(&before, thread, turn, now() as u64)
        {
            eprintln!("omb-server: what a turn changed was not kept: {why}");
        }
        (self.is_slow || self.shadow.is_untidy()).then_some(self)
    }

    /// Copies a folder that takes long once, so that the next turn finds it copied, or lets go of what is old.
    pub(crate) fn finish(self) {
        if self.place.is_shared() {
            return;
        }
        if !self.is_slow {
            if let Err(why) = self.shadow.tidy() {
                eprintln!("omb-server: old copies of a working folder stayed behind: {why}");
            }
        } else if let Err(why) = self.shadow.snapshot(Instant::now() + AFTERWARDS) {
            eprintln!("omb-server: a working folder is not copied: {why}");
            let folder = self.shadow.folder.clone();
            self.place.folders.state().given_up.insert(folder);
        }
    }
}

impl Server {
    /// Before a turn starts: copies its folder, so that what the turn changes can be told.
    pub(crate) fn watch_folder(
        &self,
        bot: &str,
        thread: &str,
        folder: &Path,
    ) -> Option<Watched<'_>> {
        let folder = folder.canonicalize().ok()?;
        let place = self.folders.enter(&folder, false)?;
        let mut watched = Watched {
            shadow: Shadow::of(&self.data, bot, &folder),
            place,
            before: None,
            is_slow: false,
        };
        let given_up = self.folders.state().given_up.contains(&folder);
        let kept = !given_up && is_word(thread) && is_workplace(&self.data, &folder) && has_git();
        if !kept || watched.place.is_shared() {
            return Some(watched);
        }
        let until = Instant::now() + WAIT;
        match watched.shadow.snapshot(until) {
            Ok(before) => watched.before = Some(before),
            Err(_) if Instant::now() >= until => watched.is_slow = true,
            Err(why) => {
                eprintln!("omb-server: a working folder is not copied: {why}");
                self.folders.state().given_up.insert(folder);
            }
        }
        Some(watched)
    }

    /// The turns of a conversation whose files can be put back, as the page shows them.
    pub(crate) fn kept_turns(&self, thread: &str, folder: &Path) -> Vec<Value> {
        let bot = self.roster().owner(thread).map(|bot| bot.id().to_owned());
        let (Some(bot), Ok(folder)) = (bot, folder.canonicalize()) else {
            return Vec::new();
        };
        let kept = Shadow::of(&self.data, &bot, &folder).kept(thread);
        let kept = kept.unwrap_or_else(|why| {
            eprintln!("omb-server: what turns changed was not read: {why}");
            Vec::new()
        });
        let told = kept.into_iter().map(|(name, record, is_back)| {
            let files = record.files.iter().map(|file| {
                let state = match (&file.before, &file.after) {
                    (None, _) => "added",
                    (_, None) => "deleted",
                    _ => "changed",
                };
                json!({ "path": file.path, "state": state })
            });
            let turn = name.split_once('-').map_or("", |(_, turn)| turn);
            json!({ "turn": turn, "at": record.at, "putBack": is_back, "files": files.collect::<Vec<_>>() })
        });
        told.collect()
    }

    pub(crate) fn put_back(&self, thread: &str, body: &Value) -> Result<Reply, Refused> {
        let failed = |why: String| {
            eprintln!("omb-server: a turn's files were not put back: {why}");
            let why = "Couldn't put the files back. Try again.";
            Refused::Asked(StatusCode::BAD_GATEWAY, why.into())
        };
        let (Some(turn), Some(undo)) = (body["turn"].as_str(), body["undo"].as_bool()) else {
            let why = "name the turn, and whether to undo";
            return Err(Refused::Asked(StatusCode::BAD_REQUEST, why.into()));
        };
        let (bot, folder) = {
            let roster = self.roster();
            let bot = roster.owner(thread);
            let bot = bot.ok_or_else(|| missing("no such conversation"))?;
            let folder = admission::working_folder(&self.data, &bot.record()?, thread)
                .map_err(|why| Refused::Asked(StatusCode::NOT_IMPLEMENTED, why))?;
            (bot.id().to_owned(), folder)
        };
        let gone = || missing("what that turn changed is no longer kept");
        let folder = folder.canonicalize().map_err(|_| gone())?;
        let place = self.folders.enter(&folder, true);
        if place.is_none() || self.turns.is_running(thread) {
            let why = "A bot is working in this folder. Try again when it is done.";
            return Err(Refused::Asked(StatusCode::CONFLICT, why.into()));
        }
        let left = Shadow::of(&self.data, &bot, &folder).put_back(turn, thread, undo);
        let left = left.map_err(failed)?.ok_or_else(gone)?;
        Ok(reply::json(StatusCode::OK, &json!({ "left": left })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Room(PathBuf);

    impl Room {
        fn new() -> Self {
            let room = std::env::temp_dir().join(format!("omb-back-{}", engine::uuid()));
            fs::create_dir_all(room.join("work")).unwrap();
            Self(room.canonicalize().unwrap())
        }

        fn shadow(&self) -> Shadow {
            Shadow::of(&self.0, "bot", &self.0.join("work"))
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join("work").join(path)
        }

        fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
            fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
            fs::write(self.at(path), bytes).unwrap();
        }

        fn read(&self, path: &str) -> Option<Vec<u8>> {
            fs::read(self.at(path)).ok()
        }

        fn git(&self, folder: &str, args: &[&str]) {
            let mut git = Command::new("git");
            git.arg("-C").arg(self.at(folder));
            git.args(["-c", "user.name=a", "-c", "user.email=a@b.c"]);
            assert!(git.args(args).output().unwrap().status.success());
        }

        fn turn(&self, id: &str, work: impl FnOnce()) {
            let before = self.shadow().snapshot(Instant::now() + WAIT).unwrap();
            work();
            self.shadow().keep(&before, "t", id, now() as u64).unwrap();
        }

        fn files(&self) -> Vec<String> {
            let kept = self.shadow().kept("t").unwrap();
            let files = kept.into_iter().flat_map(|(_, record, _)| record.files);
            files.map(|file| file.path).collect()
        }

        fn back(&self, id: &str, undo: bool) -> Vec<String> {
            self.shadow().put_back(id, "t", undo).unwrap().unwrap()
        }
    }

    impl Drop for Room {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_turns_files_go_back_and_forth_byte_for_byte() {
        let room = Room::new();
        let name = "한글 'a' \"b\".txt";
        room.write(".gitattributes", "* text=auto eol=lf ident\n");
        room.write(name, "a\r\nb\n$Id$\r\n");
        room.write("gone/deep.bin", [0, 255, 13, 10]);
        room.write("run.sh", "x");
        room.write("same.txt", "same");
        room.turn("one", || {
            room.write(name, "new");
            fs::remove_dir_all(room.at("gone")).unwrap();
            room.write("made/new.txt", "n\r\n");
            fs::set_permissions(room.at("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        });
        assert_eq!(room.files().len(), 4);
        assert!(room.back("one", false).is_empty());
        assert_eq!(room.read(name).unwrap(), b"a\r\nb\n$Id$\r\n");
        assert_eq!(room.read("gone/deep.bin").unwrap(), [0, 255, 13, 10]);
        assert!(room.read("made/new.txt").is_none());
        assert!(!is_executable(&fs::metadata(room.at("run.sh")).unwrap()));
        assert!(room.shadow().kept("t").unwrap()[0].2);
        assert!(room.back("one", true).is_empty());
        assert_eq!(room.read(name).unwrap(), b"new");
        assert!(room.read("gone/deep.bin").is_none());
        assert_eq!(room.read("made/new.txt").unwrap(), b"n\r\n");
        assert!(is_executable(&fs::metadata(room.at("run.sh")).unwrap()));
        assert!(!room.shadow().kept("t").unwrap()[0].2);
        assert!(room.shadow().put_back("two", "t", false).unwrap().is_none());
    }

    #[test]
    fn what_was_done_since_stays() {
        let room = Room::new();
        room.write("a", "1");
        room.write("b", "1");
        room.turn("one", || {
            room.write("a", "2");
            room.write("b", "2");
            room.write("new", "2");
            room.write("dir/new", "2");
        });
        room.write("a", "the person's");
        room.write("new", "the person's");
        let around = room.0.join("around");
        fs::create_dir(&around).unwrap();
        fs::write(around.join("new"), "2").unwrap();
        fs::remove_dir_all(room.at("dir")).unwrap();
        std::os::unix::fs::symlink(&around, room.at("dir")).unwrap();
        let mut left = room.back("one", false);
        left.sort();
        assert_eq!(left, ["a", "dir/new", "new"]);
        assert_eq!(room.read("a").unwrap(), b"the person's");
        assert_eq!(room.read("new").unwrap(), b"the person's");
        assert_eq!(room.read("b").unwrap(), b"1");
        assert_eq!(fs::read(around.join("new")).unwrap(), b"2");
    }

    #[test]
    fn a_file_that_was_left_out_before_is_not_taken_for_a_new_one() {
        let room = Room::new();
        room.write(".gitignore", "kept.txt\nlogs/\n");
        room.write("kept.txt", "mine");
        room.write("logs/a", "mine");
        let big = fs::File::create(room.at("big")).unwrap();
        big.set_len(FILE_BYTES + 1).unwrap();
        room.write("small", "x");
        room.turn("one", || {
            room.write(".gitignore", "");
            big.set_len(3).unwrap();
            let grown = fs::File::create(room.at("small")).unwrap();
            grown.set_len(FILE_BYTES + 1).unwrap();
        });
        assert_eq!(room.files(), [".gitignore"]);
        assert!(room.back("one", false).is_empty());
        for path in ["kept.txt", "logs/a", "big", "small"] {
            assert!(room.at(path).exists(), "{path}");
        }
    }

    #[test]
    fn a_name_spelled_another_way_is_not_removed() {
        let room = Room::new();
        room.write("read.md", "mine");
        room.turn("one", || {
            fs::rename(room.at("read.md"), room.at("READ.md")).unwrap();
        });
        if room.files().iter().any(|path| path == "READ.md") {
            room.back("one", false);
        }
        let found = fs::read_dir(room.at("")).unwrap().count();
        assert_eq!(found, 1);
    }

    #[test]
    fn secrets_links_and_other_repositories_are_not_copied() {
        let room = Room::new();
        room.write(".gitignore", "!.env\n!*.pem\n!node_modules/\n");
        let secret = [
            ".env",
            ".ENV.local",
            "a/prod.env",
            "server.pem",
            "deep/.ssh/config",
            "id_rsa",
        ];
        for path in secret {
            room.write(path, "secret words");
        }
        for repo in ["empty", "full"] {
            room.write(&format!("{repo}/f"), "inside");
            room.git(repo, &["init", "-q"]);
        }
        room.git("full", &["add", "."]);
        room.git("full", &["commit", "-qm", "c"]);
        std::os::unix::fs::symlink("/etc/hosts", room.at("link")).unwrap();
        room.write("a.txt", "1");
        let shadow = room.shadow();
        shadow.snapshot(Instant::now() + WAIT).unwrap();
        let git = shadow.git(Instant::now() + WAIT);
        let (said, _) = git.run(&["ls-files", "-z"], LIST_BYTES, &[0]).unwrap();
        assert_eq!(names(&said).unwrap(), [".gitignore", "a.txt"]);
    }

    #[test]
    fn no_program_the_folder_names_is_run() {
        let room = Room::new();
        room.git("", &["init", "-q"]);
        let ran = room.0.join("ran");
        let run = format!("touch '{}'; cat", ran.display());
        for key in [
            "filter.evil.clean",
            "filter.evil.smudge",
            "core.fsmonitor",
            "diff.evil.command",
        ] {
            room.git("", &["config", key, &run]);
        }
        room.write(".gitattributes", "* filter=evil diff=evil\n");
        room.write("a.txt", "1");
        room.turn("one", || room.write("a.txt", "2"));
        assert!(room.back("one", false).is_empty());
        assert_eq!(room.read("a.txt").unwrap(), b"1");
        assert!(!ran.exists());
    }

    #[test]
    fn old_turns_and_deleted_conversations_are_let_go() {
        let room = Room::new();
        room.write("a", "0");
        for id in ["one", "two"] {
            room.turn(id, || room.write("a", id));
        }
        let shadow = room.shadow();
        let git = shadow.git(Instant::now() + WAIT);
        let newest = &shadow.refs(&git, "refs/turns").unwrap()[1];
        let old = now() as u64 - KEPT.as_millis() as u64 - 1;
        let old = format!("refs/turns/t/{old}-old");
        git.run(&["update-ref", &old, newest], 1024, &[0]).unwrap();
        shadow.tidy().unwrap();
        assert_eq!(shadow.refs(&git, "refs/turns").unwrap().len(), 2);
        assert!(room.back("two", false).is_empty());
        assert_eq!(room.read("a").unwrap(), b"one");
        forget(&room.0, "other");
        assert_eq!(shadow.kept("t").unwrap().len(), 2);
        sweep(&room.0);
        assert!(shadow.is_made());
        forget(&room.0, "t");
        assert!(!shadow.dir.exists());
    }

    #[test]
    fn a_folder_two_work_in_is_nobodys() {
        let folders = Folders::default();
        let (whole, inside) = (Path::new("/w"), Path::new("/w/in"));
        let first = folders.enter(whole, false).unwrap();
        assert!(!first.is_shared());
        assert!(folders.enter(inside, true).is_none());
        drop(folders.enter(inside, false).unwrap());
        assert!(first.is_shared());
        drop(first);
        assert!(
            !folders
                .enter(Path::new("/other"), true)
                .unwrap()
                .is_shared()
        );
        assert!(!folders.enter(whole, false).unwrap().is_shared());
    }

    #[test]
    fn a_folder_that_holds_everything_is_not_copied() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let home = home.canonicalize().unwrap();
        let data = home.join(".openmausbot");
        for folder in ["", "Desktop", ".openmausbot", ".openmausbot/workspaces/b"] {
            assert!(!is_workplace(&data, &home.join(folder)), "{folder}");
        }
        assert!(!is_workplace(&data, Path::new("/")));
        for folder in ["Documents/app", ".openmausbot/task-workspaces/b/t"] {
            assert!(is_workplace(&data, &home.join(folder)), "{folder}");
        }
    }
}
