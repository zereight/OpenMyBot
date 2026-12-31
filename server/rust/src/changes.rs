//! What a conversation's checkouts hold that the branch they came from does not: the files, and one file's patch. Security: a
//! repository names programs git runs while it only reads (`filter.*`, `core.fsmonitor`, diff drivers), and a bot can
//! write that configuration, so none a repository itself names is run here.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::held::Held;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::{admission, programs};

pub(crate) const WAIT: Duration = Duration::from_secs(20);
const DEPTH: usize = 2;
const FOLDERS_MAX: usize = 2_000;
const REPOS_MAX: usize = 12;
const RELEASES_MAX: &str = "--count=8";
const FILES_MAX: usize = 300;
pub(crate) const LIST_BYTES: u64 = 4 * 1024 * 1024;
const PATCH_BYTES: u64 = 100 * 1024;
const COMMITS_MAX: &str = "--max-count=20";
const COMMITS_BYTES: u64 = 8 * 1024;
const COUNTED_BYTES: u64 = 1024 * 1024;
const NOT_LOOKED_IN: [&str; 6] = ["node_modules", "target", "dist", "build", "vendor", "venv"];
pub(crate) const DIFF: [&str; 6] = [
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-renames",
    "--ignore-submodules=dirty",
];

/// A worktree's and a submodule's `.git` is a file.
pub(crate) fn is_checkout(folder: &Path) -> bool {
    fs::symlink_metadata(folder.join(".git")).is_ok_and(|git| git.is_dir() || git.is_file())
}

/// The checkouts in `folder`, down to two folders below it, or else the one it is in. No link is followed, and the
/// person's home and the app's data are never taken for one.
fn checkouts(folder: &Path, stops: &[&Path]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut looked = 0;
    let mut level = vec![folder.to_owned()];
    for depth in 0..=DEPTH {
        let mut below = Vec::new();
        for folder in level {
            looked += 1;
            if looked > FOLDERS_MAX || found.len() == REPOS_MAX {
                return found;
            }
            if is_checkout(&folder) {
                found.push(folder);
            } else if depth < DEPTH {
                let children = fs::read_dir(&folder).into_iter().flatten().flatten();
                let mut children: Vec<PathBuf> = children
                    .filter(|child| {
                        let name = child.file_name();
                        let name = name.to_string_lossy();
                        let folder = child.file_type().is_ok_and(|kind| kind.is_dir());
                        folder && !name.starts_with('.') && !NOT_LOOKED_IN.contains(&&*name)
                    })
                    .map(|child| child.path())
                    .collect();
                children.sort();
                below.append(&mut children);
            }
        }
        level = below;
    }
    if found.is_empty() {
        let above = folder.ancestors().skip(1);
        let mut above = above.take_while(|above| !stops.contains(above));
        found.extend(above.find(|above| is_checkout(above)).map(Path::to_owned));
    }
    found
}

/// A folder that is a worktree with a branch out. One without is a build or a review, not work of its own.
fn is_branch_worktree(folder: &Path) -> bool {
    let Ok(git) = fs::read_to_string(folder.join(".git")) else {
        return false;
    };
    let git = folder.join(git.trim().trim_start_matches("gitdir: "));
    let of_worktree = git.parent().is_some_and(|of| of.ends_with("worktrees"));
    let head = fs::read_to_string(git.join("HEAD"));
    of_worktree && head.is_ok_and(|head| head.starts_with("ref: "))
}

/// The full paths a tool call's input names.
pub(crate) fn paths_in(input: &str, home: &Path) -> Vec<PathBuf> {
    let ends = |c: char| c.is_whitespace() || "'\"\\;:,)(|&<>`$*{}".contains(c);
    let mut paths = Vec::new();
    let mut last = 0;
    for (at, _) in input.match_indices('/') {
        if at < last {
            continue;
        }
        let (before, path) = input.split_at(at);
        last = at + path.find(ends).unwrap_or(path.len());
        let path = &input[at + 1..last];
        let under_home = ["~", "$HOME", "${HOME}"].iter();
        let under_home = under_home.copied().find(|home| before.ends_with(home));
        let before = &before[..at - under_home.map_or(0, str::len)];
        let starts = |c: char| ends(c) || c == '=';
        if before.is_empty() || before.ends_with(starts) {
            let root = under_home.map_or(Path::new("/"), |_| home);
            paths.push(root.join(path.trim_start_matches('/')));
        }
    }
    paths
}

/// The worktrees the conversation's tool calls name, the most named first: a bot may keep them all in one folder, so
/// only the calls tell which are this conversation's. Main checkouts are left out, for every conversation visits them,
/// and so are other conversations' own folders (`others`).
fn named_worktrees(messages: &[Value], home: &Path, others: &Path) -> Vec<PathBuf> {
    let mut known: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut named: Vec<(PathBuf, usize)> = Vec::new();
    let inputs = messages.iter();
    for input in inputs.filter_map(|message| message["tool"]["input"].as_str()) {
        let mut here = BTreeSet::new();
        for path in paths_in(input, home) {
            let worktree = known.entry(path).or_insert_with_key(|path| {
                let checkout = path.ancestors().find(|above| is_checkout(above))?;
                let checkout = checkout.canonicalize().ok()?;
                (is_branch_worktree(&checkout) && !checkout.starts_with(others)).then_some(checkout)
            });
            here.extend(worktree.clone());
        }
        for worktree in here {
            match named.iter_mut().find(|known| known.0 == worktree) {
                Some(known) => known.1 += 1,
                None => named.push((worktree, 1)),
            }
        }
    }
    named.sort_by_key(|named| Reverse(named.1));
    named.into_iter().map(|named| named.0).collect()
}

pub(crate) struct Git<'a> {
    repo: &'a Path,
    /// Set over what the repository says.
    config: Vec<(String, &'static str)>,
    until: Instant,
    /// Where what git makes goes instead of the repository, and the repository's own objects.
    pub(crate) scratch: Option<(PathBuf, PathBuf)>,
    /// The repository when it is not the folder's own.
    apart: Option<&'a Path>,
}

impl<'a> Git<'a> {
    pub(crate) fn open(repo: &'a Path, until: Instant) -> Result<Self, String> {
        let mut git = Self {
            repo,
            config: vec![("core.fsmonitor".into(), "false")],
            until,
            scratch: None,
            apart: None,
        };
        let asked = [
            "config",
            "--show-scope",
            "--name-only",
            "-z",
            "--get-regexp",
            r"^(filter|merge)\..*\.",
        ];
        let (told, _) = git.run(&asked, LIST_BYTES, &[0, 1])?;
        let told = String::from_utf8_lossy(&told).into_owned();
        let words: Vec<&str> = told.split('\0').collect();
        let own = words
            .chunks_exact(2)
            .filter(|pair| !["system", "global"].contains(&pair[0]));
        let drivers: BTreeSet<&str> = own
            .filter_map(|pair| Some(pair[1].rsplit_once('.')?.0))
            .collect();
        for driver in drivers {
            let set: &[_] = match driver.starts_with("merge.") {
                true => &[("driver", "git merge-file -q %A %O %B")],
                false => &[("clean", ""), ("process", ""), ("required", "false")],
            };
            for (key, value) in set {
                git.config.push((format!("{driver}.{key}"), value));
            }
        }
        Ok(git)
    }

    /// Works on the folder with the repository `dir`, and with nobody's settings.
    pub(crate) fn apart(folder: &'a Path, dir: &'a Path, until: Instant) -> Self {
        let config = [
            ("core.fsmonitor", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.excludesFile", "/dev/null"),
            ("core.attributesFile", "/dev/null"),
            ("user.name", "OpenMyBot"),
            ("user.email", "turns@openmybot.invalid"),
            ("commit.gpgSign", "false"),
        ];
        Self {
            repo: folder,
            config: config.map(|(key, value)| (key.into(), value)).into(),
            until,
            scratch: None,
            apart: Some(dir),
        }
    }

    pub(crate) fn set(&mut self, key: &str, value: &'static str) {
        self.config.push((key.into(), value));
    }

    /// What git says, at most `most` bytes of it, and whether that is all.
    pub(crate) fn run(
        &self,
        args: &[&str],
        most: u64,
        fine: &[i32],
    ) -> Result<(Vec<u8>, bool), String> {
        self.feed(args, Vec::new(), most, fine)
    }

    /// The same, with something for it to read.
    pub(crate) fn feed(
        &self,
        args: &[&str],
        given: Vec<u8>,
        most: u64,
        fine: &[i32],
    ) -> Result<(Vec<u8>, bool), String> {
        let failed = |why: &str| format!("git {}: {why}", args[0]);
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
            .arg("-C")
            .arg(self.repo)
            .args(args)
            .env("PATH", programs::path())
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_COUNT", self.config.len().to_string())
            .stdin(match given.is_empty() {
                true => Stdio::null(),
                false => Stdio::piped(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (at, (key, value)) in self.config.iter().enumerate() {
            command
                .env(format!("GIT_CONFIG_KEY_{at}"), key)
                .env(format!("GIT_CONFIG_VALUE_{at}"), value);
        }
        if let Some((scratch, objects)) = &self.scratch {
            command
                .env("GIT_OBJECT_DIRECTORY", scratch)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
        }
        if let Some(dir) = self.apart {
            command
                .env("GIT_DIR", dir)
                .env("GIT_WORK_TREE", self.repo)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null");
        }
        let mut child = command.spawn().map_err(|why| failed(&why.to_string()))?;
        if let Some(mut asks) = child.stdin.take() {
            thread::spawn(move || asks.write_all(&given));
        }
        let out = child.stdout.take().expect("its output is piped");
        let (told, hear) = mpsc::channel();
        thread::spawn(move || {
            let mut said = Vec::new();
            let read = out.take(most + 1).read_to_end(&mut said);
            let _ = told.send(read.map(|_| said));
        });
        let left = self.until.saturating_duration_since(Instant::now());
        let said = hear.recv_timeout(left);
        let cut = matches!(&said, Ok(Ok(said)) if said.len() as u64 > most);
        if cut || !matches!(said, Ok(Ok(_))) {
            let _ = child.kill();
        }
        let ended = child.wait().map_err(|why| failed(&why.to_string()))?;
        let mut said = match said {
            Ok(said) => said.map_err(|why| failed(&why.to_string()))?,
            Err(_) => return Err(failed("took too long")),
        };
        if !cut && !ended.code().is_some_and(|code| fine.contains(&code)) {
            return Err(failed(&ended.to_string()));
        }
        said.truncate(most as usize);
        Ok((said, !cut))
    }

    pub(crate) fn line(&self, args: &[&str]) -> Option<String> {
        let (said, _) = self.run(args, LIST_BYTES, &[0]).ok()?;
        let said = String::from_utf8_lossy(&said).trim().to_owned();
        (!said.is_empty()).then_some(said)
    }

    /// The names the remote's main branch may have, the likeliest first.
    pub(crate) fn mains(&self) -> impl Iterator<Item = String> {
        let head = ["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"];
        let told = self.line(&head).into_iter();
        told.chain(["origin/main".into(), "origin/master".into()])
    }

    /// The remote's latest release branches.
    pub(crate) fn releases(&self) -> Vec<String> {
        let releases = [
            "for-each-ref",
            "--sort=-committerdate",
            RELEASES_MAX,
            "--format=%(refname:short)",
            "refs/remotes/origin/release/",
        ];
        let releases = self.line(&releases).unwrap_or_default();
        releases.lines().map(str::to_owned).collect()
    }

    fn base(&self) -> Result<Base, String> {
        let main = self
            .mains()
            .find(|name| self.line(&["merge-base", name, "HEAD"]).is_some());
        let names = main.into_iter().chain(self.releases());
        let names: Vec<(usize, String)> = names
            .filter_map(|name| Some((self.count(&name)?, name)))
            .collect();
        let Some((own, name)) = names.iter().min_by_key(|(own, _)| own) else {
            return self
                .line(&["rev-parse", "-q", "--verify", "HEAD"])
                .or_else(|| self.line(&["hash-object", "-t", "tree", "/dev/null"]))
                .map(|commit| Base {
                    commit,
                    against: None,
                    merged: false,
                })
                .ok_or_else(|| "git found nothing to compare with".into());
        };
        if *own == 0 && self.untouched()? {
            let into = names.iter().filter(|(own, _)| *own == 0);
            let into = into.filter_map(|(_, name)| {
                let left = self.before_merge(name)?;
                Some((self.count(&left)?, left, name))
            });
            if let Some((_, commit, name)) = into.min_by_key(|(brought, ..)| *brought) {
                return Ok(Base {
                    commit,
                    against: Some(name.clone()),
                    merged: true,
                });
            }
        }
        let left = self.line(&["merge-base", name, "HEAD"]);
        Ok(Base {
            commit: left.ok_or("git found nothing to compare with")?,
            against: Some(name.clone()),
            merged: false,
        })
    }

    /// How many commits the checkout has that `than` does not.
    fn count(&self, than: &str) -> Option<usize> {
        let than = format!("^{than}");
        self.line(&["rev-list", "--count", "HEAD", &than])?
            .parse()
            .ok()
    }

    fn untouched(&self) -> Result<bool, String> {
        let asked = [&DIFF[..], &["--name-only", "HEAD", "--"]].concat();
        let (said, _) = self.run(&asked, LIST_BYTES, &[0])?;
        Ok(said.is_empty() && self.new_files()?.0.is_empty())
    }

    /// Where the branch had left `main` when a merge commit brought it in; none for a branch that brought nothing.
    fn before_merge(&self, main: &str) -> Option<String> {
        let range = format!("HEAD..{main}");
        let asked = [
            "rev-list",
            "--first-parent",
            "--ancestry-path",
            "--reverse",
            &range,
        ];
        let merges = self.line(&asked)?;
        let onto = format!("{}^1", merges.lines().next()?);
        let left = self.line(&["merge-base", &onto, "HEAD"])?;
        (self.line(&["rev-parse", "HEAD"])? != left).then_some(left)
    }

    fn untracked(&self, path: Option<&str>) -> Result<Vec<String>, String> {
        let mut asked = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
        asked.extend(path);
        let (said, whole) = self.run(&asked, LIST_BYTES, &[0])?;
        let said = String::from_utf8_lossy(&said).into_owned();
        let mut paths: Vec<String> = said.split('\0').map(str::to_owned).collect();
        if !whole {
            paths.pop();
        }
        // Another repository inside this one is told as a folder.
        paths.retain(|path| !path.is_empty() && !path.ends_with('/'));
        Ok(paths)
    }

    /// The new files, and how many more are in hidden folders git tracks nothing of: agents' tools keep their own there,
    /// hundreds in every worktree.
    fn new_files(&self) -> Result<(Vec<String>, usize), String> {
        let folders = [
            "ls-files",
            "--others",
            "--exclude-standard",
            "--directory",
            "-z",
        ];
        let (said, _) = self.run(&folders, LIST_BYTES, &[0])?;
        let said = String::from_utf8_lossy(&said).into_owned();
        let hidden = |folder: &&str| {
            let name = folder.strip_suffix('/');
            name.is_some_and(|name| name.starts_with('.') && !name.contains('/'))
        };
        let hidden: Vec<&str> = said.split('\0').filter(hidden).collect();
        let mut new = self.untracked(None)?;
        let all = new.len();
        new.retain(|path| !hidden.iter().any(|folder| path.starts_with(folder)));
        let left_out = all - new.len();
        Ok((new, left_out))
    }

    fn told(&self, name: String) -> Result<Value, String> {
        let base = self.base()?;
        let asked = [&DIFF[..], &["--raw", "--numstat", "-z", &base.commit, "--"]].concat();
        let (said, whole) = self.run(&asked, LIST_BYTES, &[0])?;
        if !whole {
            return Err("too many files changed".into());
        }
        let mut files = tracked(&String::from_utf8_lossy(&said));
        let known: BTreeSet<String> = files.iter().map(|file| file.path.clone()).collect();
        let (new, hidden) = self.new_files()?;
        files.extend(
            new.into_iter()
                .filter(|path| !known.contains(path))
                .map(|path| File {
                    path,
                    state: "added",
                    lines: None,
                    untracked: true,
                }),
        );
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let more = files.len().saturating_sub(FILES_MAX);
        files.truncate(FILES_MAX);
        let files: Vec<Value> = files
            .into_iter()
            .map(|file| {
                let lines = match file.untracked {
                    true => lines_of(&self.repo.join(&file.path)).map(|lines| (lines, 0)),
                    false => file.lines,
                };
                let (added, removed) = lines.unzip();
                json!({ "path": file.path, "state": file.state, "added": added, "removed": removed })
            })
            .collect();
        Ok(json!({
            "path": self.repo, "name": name, "against": base.against, "merged": base.merged, "files": files, "more": more, "hidden": hidden,
            "branch": self.line(&["symbolic-ref", "--short", "-q", "HEAD"]),
        }))
    }

    fn patch(&self, path: &str) -> Result<(String, bool), String> {
        let new = self.untracked(Some(path))?.iter().any(|new| new == path);
        let (said, whole) = if new {
            let asked = [&DIFF[..], &["--no-index", "--", "/dev/null", path]].concat();
            self.run(&asked, PATCH_BYTES, &[0, 1])?
        } else {
            let base = self.base()?;
            let asked = [&DIFF[..], &[&base.commit, "--", path]].concat();
            self.run(&asked, PATCH_BYTES, &[0])?
        };
        Ok((String::from_utf8_lossy(&said).into_owned(), whole))
    }

    fn history(&self, path: &str) -> Result<FileHistory, String> {
        let (patch, whole) = self.patch(path)?;
        let base = self.base()?;
        let commits = match base.against {
            None => String::new(),
            Some(_) => {
                let since = format!("{}..HEAD", base.commit);
                // A repository can name a program of its own to check signatures with.
                let asked = [
                    "log",
                    "--no-show-signature",
                    "--no-merges",
                    COMMITS_MAX,
                    "--format=%ad %s%n%b",
                    "--date=short",
                    &since,
                    "--",
                    path,
                ];
                let (said, _) = self.run(&asked, COMMITS_BYTES, &[0])?;
                String::from_utf8_lossy(&said).trim().to_owned()
            }
        };
        let since = [&DIFF[..], &["--name-only", "HEAD", "--", path]].concat();
        let has_head = self
            .line(&["rev-parse", "-q", "--verify", "HEAD"])
            .is_some();
        let new = !self.untracked(Some(path))?.is_empty();
        let uncommitted = !has_head || new || !self.run(&since, LIST_BYTES, &[0])?.0.is_empty();
        Ok(FileHistory {
            commits,
            patch,
            whole,
            uncommitted,
        })
    }
}

/// How one file came to differ from the branch its checkout left.
pub(crate) struct FileHistory {
    /// The newest first; empty when none touched it.
    pub commits: String,
    pub patch: String,
    /// `patch` is all of it.
    pub whole: bool,
    pub uncommitted: bool,
}

/// What a checkout is compared with: where it left the remote's main branch, or the release branch it is nearer to, else
/// its last commit, else nothing at all.
struct Base {
    commit: String,
    against: Option<String>,
    /// All of it is in that branch by now, so what it brought there is told.
    merged: bool,
}

struct File {
    path: String,
    state: &'static str,
    /// Added and removed; none for a file that is not text.
    lines: Option<(usize, usize)>,
    untracked: bool,
}

/// `git diff --raw --numstat -z`: every file's state, then every file's lines in the same order.
fn tracked(said: &str) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let mut counted = 0;
    let mut words = said.split('\0').filter(|word| !word.is_empty());
    while let Some(word) = words.next() {
        if word.starts_with(':') {
            let state = match word.rsplit(' ').next() {
                Some("A") => "added",
                Some("D") => "deleted",
                _ => "changed",
            };
            let path = words.next().unwrap_or_default();
            if files.last().is_none_or(|last| last.path != path) {
                files.push(File {
                    path: path.to_owned(),
                    state,
                    lines: None,
                    untracked: false,
                });
            }
        } else if let [added, removed, path] = word.splitn(3, '\t').collect::<Vec<_>>()[..]
            && let Some(next) = files[counted..].iter().position(|file| file.path == path)
        {
            counted += next;
            files[counted].lines = added.parse().ok().zip(removed.parse().ok());
        }
    }
    files
}

fn lines_of(path: &Path) -> Option<usize> {
    let about = fs::symlink_metadata(path).ok()?;
    if !about.is_file() || about.len() > COUNTED_BYTES {
        return None;
    }
    let text = fs::read(path).ok().filter(|bytes| !bytes.contains(&0))?;
    let ends = text.iter().filter(|byte| **byte == b'\n').count();
    Some(ends + usize::from(text.last().is_some_and(|last| *last != b'\n')))
}

fn unread(why: String) -> Refused {
    eprintln!("omb-server: the changed files were not read: {why}");
    let why = "Couldn't read the changes. Try again.";
    Refused::Asked(StatusCode::BAD_GATEWAY, why.into())
}

impl Server {
    fn checkouts_of(&self, thread: &str) -> Result<(PathBuf, Vec<PathBuf>), Refused> {
        let roster = self.roster();
        let bot = roster.owner(thread);
        let bot = bot
            .ok_or_else(|| missing("no such conversation"))?
            .record()?;
        let folder = admission::working_folder(&self.data, &bot, thread)
            .map_err(|why| Refused::Asked(StatusCode::NOT_IMPLEMENTED, why))?;
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let mut found = checkouts(&folder, &[&home, &self.data]);
        let others = self.data.join("task-workspaces");
        let others = others.canonicalize().unwrap_or(others);
        for worktree in named_worktrees(&self.earlier(thread)?.messages, &home, &others) {
            if found.len() < REPOS_MAX && !found.contains(&worktree) {
                found.push(worktree);
            }
        }
        Ok((folder, found))
    }

    pub(crate) fn changes(&self, thread: &str) -> Result<Reply, Refused> {
        let (folder, found) = self.checkouts_of(thread)?;
        let until = Instant::now() + WAIT;
        let told = thread::scope(|scope| {
            let reads: Vec<_> = found
                .iter()
                .map(|repo| {
                    let inside = repo.strip_prefix(&folder).unwrap_or(Path::new(""));
                    let name = match inside.as_os_str().is_empty() {
                        true => repo.file_name().unwrap_or_default().to_string_lossy(),
                        false => inside.to_string_lossy(),
                    };
                    let read = move || Git::open(repo, until)?.told(name.into_owned());
                    scope.spawn(read)
                })
                .collect();
            let told = reads.into_iter().map(|read| read.join());
            told.map(|told| told.expect("reading a checkout does not panic"))
                .collect::<Result<Vec<Value>, String>>()
        });
        let mut repos = told.map_err(unread)?;
        repos.retain(|told| {
            told["files"]
                .as_array()
                .is_some_and(|files| !files.is_empty())
        });
        let body = json!({ "repos": repos, "checkouts": found.len(), "turns": self.kept_turns(thread, &folder) });
        Ok(reply::json(StatusCode::OK, &body))
    }

    pub(crate) fn changed_file(
        &self,
        thread: &str,
        repo: Option<String>,
        path: Option<String>,
    ) -> Result<Reply, Refused> {
        let (repo, path) = (repo.unwrap_or_default(), path.unwrap_or_default());
        let ((patch, whole), held) =
            self.of_file(thread, &repo, &path, |git, path| git.patch(path))?;
        let body = json!({ "patch": held.redact(&patch), "whole": whole });
        Ok(reply::json(StatusCode::OK, &body))
    }

    pub(crate) fn file_history(
        &self,
        thread: &str,
        repo: &str,
        path: &str,
    ) -> Result<(FileHistory, Held), Refused> {
        self.of_file(thread, repo, path, |git, path| git.history(path))
    }

    /// What `read` finds of a file in a checkout of this conversation, and what has to be masked in it.
    fn of_file<T>(
        &self,
        thread: &str,
        repo: &str,
        path: &str,
        read: impl FnOnce(&Git<'_>, &str) -> Result<T, String>,
    ) -> Result<(T, Held), Refused> {
        let (_, found) = self.checkouts_of(thread)?;
        let repo = found.iter().find(|known| **known == *repo);
        let repo = repo.ok_or_else(|| missing("this conversation has no such checkout"))?;
        if path.is_empty() {
            return Err(missing("no such file"));
        }
        let held = Held::read(&self.data).map_err(|why| unread(why.to_string()))?;
        let git = Git::open(repo, Instant::now() + WAIT);
        let read = git.and_then(|git| read(&git, path)).map_err(unread)?;
        Ok((read, held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = format!("omb-changes-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Self(folder.canonicalize().unwrap())
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn git(&self, args: &[&str]) {
            let set = ["user.name=a", "user.email=a@b.c", "commit.gpgsign=false"];
            let set = set.iter().flat_map(|set| ["-c", set]);
            let mut git = Command::new("git");
            git.arg("-C").arg(&self.0).args(set).args(args);
            let done = git.env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
        }

        fn told(&self) -> Value {
            self.open().told("repo".into()).unwrap()
        }

        fn open(&self) -> Git<'_> {
            Git::open(&self.0, Instant::now() + WAIT).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn file(path: &str, state: &str, added: impl Into<Value>, removed: impl Into<Value>) -> Value {
        json!({ "path": path, "state": state, "added": added.into(), "removed": removed.into() })
    }

    #[test]
    fn a_branch_shows_what_it_committed_and_what_it_did_not() {
        let repo = Folder::new("branch");
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("한글 이름.txt", "one\n");
        assert_eq!(
            repo.told()["files"],
            json!([file("한글 이름.txt", "added", 1, 0)])
        );
        repo.write("gone.txt", "x\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "first"]);
        assert_eq!(repo.told()["files"], json!([]));
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo.git(&["switch", "-qc", "feat/x"]);
        repo.write("한글 이름.txt", "one\ntwo\n");
        repo.git(&["rm", "-q", "gone.txt"]);
        repo.git(&["commit", "-qam", "second"]);
        repo.write("한글 이름.txt", "one\ntwo\nthree\n");
        repo.write("new[1].txt", "a\nb");
        repo.write("raw.bin", "a\0b");
        let told = repo.told();
        assert_eq!(told["branch"], "feat/x");
        assert_eq!(told["against"], "origin/main");
        assert_eq!(
            told["files"],
            json!([
                file("gone.txt", "deleted", 0, 1),
                file("new[1].txt", "added", 2, 0),
                file("raw.bin", "added", Value::Null, Value::Null),
                file("한글 이름.txt", "changed", 2, 0),
            ])
        );
        let (patch, whole) = repo.open().patch("한글 이름.txt").unwrap();
        assert!(whole && patch.ends_with(" one\n+two\n+three\n"), "{patch}");
        let (patch, _) = repo.open().patch("new[1].txt").unwrap();
        assert!(patch.contains("+a\n+b\n"), "{patch}");
        let told = repo.open().history("한글 이름.txt").unwrap();
        assert!(told.commits.ends_with(" second"), "{}", told.commits);
        assert!(told.whole && told.uncommitted && told.patch.contains("+three"));
        let gone = repo.open().history("gone.txt").unwrap();
        assert!(!gone.uncommitted && gone.commits.ends_with(" second"));
        let new = repo.open().history("new[1].txt").unwrap();
        assert!(new.uncommitted && new.commits.is_empty());
        repo.git(&["switch", "-q", "--detach"]);
        assert_eq!(repo.told()["branch"], Value::Null);
    }

    #[test]
    fn a_merged_branch_still_shows_what_it_brought() {
        let repo = Folder::new("merged");
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("a.txt", "one\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "first"]);
        repo.git(&["switch", "-qc", "feat/x"]);
        repo.write("a.txt", "one\ntwo\n");
        repo.git(&["commit", "-qam", "second"]);
        repo.git(&["switch", "-q", "main"]);
        repo.write("other.txt", "x\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "someone else's"]);
        repo.git(&["merge", "-q", "--no-ff", "--no-edit", "feat/x"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "later"]);
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert_eq!(repo.told()["files"], json!([]));
        repo.git(&["switch", "-q", "feat/x"]);
        let told = repo.told();
        assert_eq!(told["merged"], true);
        assert_eq!(told["files"], json!([file("a.txt", "changed", 1, 0)]));
        let (patch, _) = repo.open().patch("a.txt").unwrap();
        assert!(patch.ends_with(" one\n+two\n"), "{patch}");
        repo.write(".tool/shots/one.txt", "n\n");
        let told = repo.told();
        assert_eq!(
            (&told["merged"], &told["hidden"]),
            (&json!(true), &json!(1))
        );
        repo.write("new.txt", "n\n");
        let told = repo.told();
        assert_eq!(told["merged"], false);
        assert_eq!(told["files"], json!([file("new.txt", "added", 1, 0)]));
    }

    #[test]
    fn a_branch_is_compared_with_the_release_it_came_from() {
        let repo = Folder::new("release");
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo.write("release.txt", "r\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "only in the release"]);
        repo.git(&["update-ref", "refs/remotes/origin/release/1", "HEAD"]);
        repo.write("fix.txt", "f\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "fix"]);
        let told = repo.told();
        assert_eq!(told["against"], "origin/release/1");
        assert_eq!(told["files"], json!([file("fix.txt", "added", 1, 0)]));
    }

    #[test]
    fn a_conversations_worktrees_are_the_ones_its_tool_calls_name() {
        let around = Folder::new("named");
        let repo = Folder(around.0.join("app"));
        fs::create_dir(&repo.0).unwrap();
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        for name in ["wt/one", "wt/two", "wt/unnamed", "others/three"] {
            let (path, branch) = (format!("../{name}"), name.replace('/', "-"));
            repo.git(&["worktree", "add", "-q", "-b", &branch, &path]);
        }
        repo.git(&["worktree", "add", "-q", "--detach", "../wt/build"]);
        let at = around.0.display();
        let calls = [
            format!(r#"{{"command":"cd {at}/app && git status; ls {at}/others/three"}}"#),
            format!(r#"{{"path":"{at}/wt/one/src/new.ts"}}"#),
            format!(r#"{{"command":"W={at}/wt/two\\ncd \\"$W\\"; ls {at}/wt/build"}}"#),
            r#"{"command":"cat ~/wt/two/a; x=$HOME/wt/two; curl https://a.b/wt/one"}"#.into(),
        ];
        let calls = calls.map(|input| json!({ "tool": { "input": input } }));
        let found = named_worktrees(&calls, &around.0, &around.0.join("others"));
        assert_eq!(found, [around.0.join("wt/two"), around.0.join("wt/one")]);
    }

    #[test]
    fn no_program_a_repository_names_is_run() {
        let repo = Folder::new("filter");
        repo.git(&["init", "-q"]);
        repo.write("a.txt", "a\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-qm", "first"]);
        let ran = repo.0.join(".git/ran");
        let run = format!("touch '{}'; cat", ran.display());
        repo.write(".gitattributes", "*.txt filter=x.y diff=z\n");
        for key in [
            "filter.x.y.clean",
            "filter.x.y.process",
            "diff.z.textconv",
            "diff.z.command",
            "diff.external",
            "core.fsmonitor",
        ] {
            repo.git(&["config", key, &run]);
        }
        repo.git(&["config", "filter.x.y.required", "true"]);
        repo.write("a.txt", "b\n");
        repo.write("new.txt", "b\n");
        assert_eq!(repo.told()["files"].as_array().unwrap().len(), 3);
        for path in ["a.txt", "new.txt"] {
            let (patch, _) = repo.open().patch(path).unwrap();
            assert!(patch.ends_with("+b\n"), "{patch}");
        }
        assert!(!ran.exists());
    }

    #[test]
    fn no_program_a_repository_names_checks_a_signature() {
        let repo = Folder::new("signed");
        repo.git(&["init", "-q"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo.write("new.txt", "b\n");
        repo.git(&["add", "new.txt"]);
        let ran = repo.0.join(".git/ran");
        let program = |name: &str, does: &str| {
            let path = repo.0.join(".git").join(name);
            repo.write(&format!(".git/{name}"), &format!("#!/bin/sh\n{does}\n"));
            let runs = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            fs::set_permissions(&path, runs).unwrap();
            format!("gpg.program={}", path.display())
        };
        let signs = program(
            "signs",
            "cat >/dev/null; echo '[GNUPG:] SIG_CREATED ' >&2; echo '-----BEGIN PGP SIGNATURE-----'",
        );
        repo.git(&["-c", &signs, "commit", "-q", "-S", "-m", "signed"]);
        let checks = program("checks", &format!("touch '{}'", ran.display()));
        let (key, value) = checks.split_once('=').unwrap();
        repo.git(&["config", key, value]);
        repo.git(&["config", "log.showSignature", "true"]);
        repo.git(&["log"]);
        assert!(ran.exists());
        fs::remove_file(&ran).unwrap();
        let told = repo.open().history("new.txt").unwrap();
        assert!(told.commits.ends_with(" signed"), "{}", told.commits);
        assert!(!ran.exists());
    }

    #[test]
    fn nothing_outside_the_checkout_is_read() {
        let around = Folder::new("outside");
        around.write("secret.txt", "secret words\n");
        let repo = Folder(around.0.join("repo"));
        fs::create_dir(&repo.0).unwrap();
        repo.git(&["init", "-q"]);
        std::os::unix::fs::symlink("../secret.txt", repo.0.join("link")).unwrap();
        for path in ["link", "../secret.txt", ".git/config"] {
            let said = repo
                .open()
                .patch(path)
                .map_or(String::new(), |(patch, _)| patch);
            assert!(
                !said.contains("secret words") && !said.contains("[core]"),
                "{path}: {said}"
            );
        }
        let full = around.0.join("secret.txt");
        assert!(repo.open().patch(full.to_str().unwrap()).is_err());
    }

    #[test]
    fn checkouts_are_found_below_a_folder_or_around_it() {
        let folder = Folder::new("find");
        folder.write("plain/worktree/.git", "gitdir: elsewhere\n");
        folder.write("repo/.git/HEAD", "");
        folder.write("repo/src/nested/.git/HEAD", "");
        folder.write("node_modules/pack/.git/HEAD", "");
        folder.write("one/two/three/.git/HEAD", "");
        let at = |path: &str| folder.0.join(path);
        let found = checkouts(&folder.0, &[]);
        assert_eq!(found, [at("repo"), at("plain/worktree")]);
        assert_eq!(
            checkouts(&at("one/two/three/deep/er"), &[]),
            [at("one/two/three")]
        );
        folder.write(".git/HEAD", "");
        let home = folder.0.as_path();
        assert!(checkouts(&at("empty"), &[home]).is_empty());
    }
}
