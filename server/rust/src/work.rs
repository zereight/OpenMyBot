//! What is under way in a repository: every branch that is checked out somewhere, how it stands against the branch it goes
//! into, the conversations that worked on it, and which of the others it conflicts with. Nothing is written to the
//! repository: the trees git makes to tell a conflict go to a folder that is removed after.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Instant;

use hyper::StatusCode;
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};

use crate::changes::{DIFF, Git, LIST_BYTES, WAIT, is_checkout, paths_in};
use crate::messages::{Error, Messages};
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::sessions::now;
use crate::{admission, engine, programs};

const HOUR: f64 = 3_600_000.0;
const RECENT: f64 = 14.0 * 24.0 * HOUR;
const ROWS: usize = 2_000;
const AT_ONCE: usize = 8;
const ANSWERS_MAX: usize = 10_000;

#[derive(Default)]
pub struct Work {
    seen: Mutex<Seen>,
    /// What git said of commits, by what it was asked: a commit never changes, so neither does the answer.
    answers: Mutex<HashMap<Vec<String>, Vec<String>>>,
}

/// The checkouts the conversations' tool calls name.
#[derive(Default)]
struct Seen {
    uses: HashMap<(PathBuf, String), Use>,
    until: f64,
}

#[derive(Clone, Copy, Default)]
struct Use {
    at: f64,
    /// A file was edited or a commit was made there.
    wrote: bool,
}

struct Call {
    row: i64,
    at: f64,
    thread: String,
    tool: String,
    input: String,
}

struct Tree {
    path: PathBuf,
    branch: Option<String>,
}

struct Branch<'a> {
    tree: &'a Tree,
    name: &'a str,
    tip: String,
    at: f64,
    /// Which of the bases, and how many commits it is ahead of and behind it.
    base: Option<(usize, usize, usize)>,
}

struct Base {
    name: String,
    commit: String,
    tree: String,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum State {
    /// It holds work its base does not.
    #[default]
    Left,
    Landed,
    /// Its last commit is one of its base's own line: nothing was committed on it, or it was fast-forwarded.
    NoCommits,
}

/// How a branch stands against its base.
#[derive(Default)]
struct Standing {
    state: State,
    conflicts: Vec<String>,
    files: BTreeSet<String>,
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn calls_after(messages: &Messages, at: f64, row: i64) -> Result<Vec<Call>, Error> {
    messages.snapshot(|database| {
        let mut asked = database.prepare_cached(
            "SELECT rowid, at, thread_id, json_extract(json, '$.tool.name'), json_extract(json, '$.tool.input')
             FROM messages WHERE kind IN ('activity', 'digest', 'options') AND kind = 'activity'
             AND (at, rowid) > (?1, ?2) ORDER BY at, rowid LIMIT ?3",
        )?;
        let calls = asked.query_map(params![at, row, ROWS as i64], |row| {
            let text = |column| -> rusqlite::Result<String> {
                let text = row.get_ref(column)?.as_bytes_or_null()?;
                Ok(String::from_utf8_lossy(text.unwrap_or_default()).into_owned())
            };
            Ok(Call {
                row: row.get(0)?,
                at: row.get(1)?,
                thread: row.get(2)?,
                tool: text(3)?,
                input: text(4)?,
            })
        })?;
        Ok(calls.collect::<Result<_, _>>()?)
    })
}

/// The paths a call names, and whether it changed something there.
fn named(call: &Call, folder: Option<&PathBuf>, home: &Path) -> (Vec<PathBuf>, bool) {
    let tool = call.tool.to_lowercase();
    let tool = tool.rsplit('_').next().unwrap_or_default();
    if ["edit", "write", "multiedit"].contains(&tool) {
        let input: Value = serde_json::from_str(&call.input).unwrap_or_default();
        let path = input["path"].as_str().or(input["file_path"].as_str());
        let path = path.map(|path| folder.map_or(PathBuf::from(path), |folder| folder.join(path)));
        let path = path.or_else(|| paths_in(&call.input, home).into_iter().next());
        return (path.into_iter().collect(), true);
    }
    let commits = |command: &str| {
        let git = command.split_once("git ");
        git.is_some_and(|(_, words)| words.split_whitespace().any(|word| word == "commit"))
    };
    let wrote =
        ["edits", "patch"].contains(&tool) || call.input.split(['|', ';', '&']).any(commits);
    (paths_in(&call.input, home), wrote)
}

impl Seen {
    /// Reads on from where it stopped, and the hour before that again: a call is stored after it began.
    fn read_on(
        &mut self,
        messages: &Messages,
        folders: &HashMap<String, PathBuf>,
        home: &Path,
    ) -> Result<(), Error> {
        let oldest = now() - RECENT;
        self.uses.retain(|_, used| used.at >= oldest);
        let (mut at, mut row) = ((self.until - HOUR).max(oldest).floor(), 0);
        let mut known: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        let programs = programs::path();
        let programs: Vec<PathBuf> = std::env::split_paths(&programs).collect();
        loop {
            let calls = calls_after(messages, at, row)?;
            for call in &calls {
                (at, row) = (call.at, call.row);
                let (paths, wrote) = named(call, folders.get(&call.thread), home);
                for path in paths {
                    let checkout = known.entry(path).or_insert_with_key(|path| {
                        if programs.iter().any(|folder| path.starts_with(folder)) {
                            return None;
                        }
                        let mut above = path.ancestors().take_while(|above| *above != home);
                        above.find(|above| is_checkout(above))?.canonicalize().ok()
                    });
                    let Some(checkout) = checkout else { continue };
                    let used = (checkout.clone(), call.thread.clone());
                    let used = self.uses.entry(used).or_default();
                    used.at = used.at.max(call.at);
                    used.wrote |= wrote;
                }
            }
            if calls.len() < ROWS {
                self.until = self.until.max(at);
                return Ok(());
            }
        }
    }
}

/// The folder that stands for the repository a checkout is of: its main checkout, or the repository when it has none.
fn repository(checkout: &Path) -> Option<PathBuf> {
    let git = checkout.join(".git");
    if git.is_dir() {
        return Some(checkout.to_owned());
    }
    let to = fs::read_to_string(&git).ok()?;
    let own = checkout.join(to.trim().strip_prefix("gitdir: ")?);
    let Ok(shared) = fs::read_to_string(own.join("commondir")) else {
        return own.is_dir().then(|| checkout.to_owned());
    };
    let shared = own.join(shared.trim()).canonicalize().ok()?;
    match shared.ends_with(".git") {
        true => shared.parent().map(Path::to_owned),
        false => Some(shared),
    }
}

/// The repositories the conversations that are `there` changed something in: when last, and which of them did.
fn changed(
    uses: &HashMap<(PathBuf, String), Use>,
    there: impl Fn(&str) -> bool,
) -> HashMap<PathBuf, (f64, BTreeSet<&str>)> {
    let mut repos: HashMap<PathBuf, (f64, BTreeSet<&str>)> = HashMap::new();
    let mut known: HashMap<&Path, Option<PathBuf>> = HashMap::new();
    for ((checkout, thread), used) in uses {
        if !used.wrote || !there(thread) {
            continue;
        }
        let repo = known.entry(checkout);
        if let Some(repo) = repo.or_insert_with(|| repository(checkout)) {
            let (at, threads) = repos.entry(repo.clone()).or_default();
            *at = at.max(used.at);
            threads.insert(thread);
        }
    }
    repos
}

/// `one` of each, some at once, in their order.
fn each<T: Sync, R: Send>(all: &[T], one: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let take = || {
        let mut done = Vec::new();
        while let at = next.fetch_add(1, Ordering::Relaxed)
            && let Some(item) = all.get(at)
        {
            done.push((at, one(item)));
        }
        done
    };
    let mut done: Vec<(usize, R)> = thread::scope(|scope| {
        let hands: Vec<_> = (0..AT_ONCE.min(all.len()))
            .map(|_| scope.spawn(take))
            .collect();
        let done = hands.into_iter().map(|hand| hand.join());
        done.flat_map(|done| done.expect("asking git does not panic"))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, done)| done).collect()
}

fn words(said: &[u8]) -> Vec<String> {
    let said = String::from_utf8_lossy(said);
    let words = said.split('\0').filter(|word| !word.is_empty());
    words.map(str::to_owned).collect()
}

/// The folders that are there, the main checkout first.
fn trees(git: &Git<'_>) -> Result<Vec<Tree>, String> {
    let (said, _) = git.run(&["worktree", "list", "--porcelain", "-z"], LIST_BYTES, &[0])?;
    let mut trees = Vec::new();
    for word in words(&said) {
        if let Some(path) = word.strip_prefix("worktree ") {
            let path = PathBuf::from(path);
            trees.push(Tree {
                path: path.canonicalize().unwrap_or(path),
                branch: None,
            });
        } else if let Some(branch) = word.strip_prefix("branch refs/heads/")
            && let Some(tree) = trees.last_mut()
        {
            tree.branch = Some(branch.to_owned());
        }
    }
    trees.retain(|tree| is_checkout(&tree.path));
    Ok(trees)
}

fn bases(git: &Git<'_>) -> Vec<Base> {
    let base = |name: String| {
        let commit = git.line(&["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")])?;
        let tree = git.line(&["rev-parse", "-q", "--verify", &format!("{commit}^{{tree}}")])?;
        Some(Base { name, commit, tree })
    };
    let main = git.mains().find_map(base);
    main.into_iter()
        .chain(git.releases().into_iter().filter_map(base))
        .collect()
}

fn branches<'a>(
    git: &Git<'_>,
    trees: &'a [Tree],
    bases: &[Base],
) -> Result<Vec<Branch<'a>>, String> {
    let mut format =
        "--format=%(refname:lstrip=2)%00%(objectname)%00%(committerdate:unix)%00%(upstream:short)"
            .to_owned();
    for base in bases {
        format.push_str(&format!("%00%(ahead-behind:{})", base.commit));
    }
    let named = trees.iter().filter_map(|tree| tree.branch.as_ref());
    let refs: Vec<String> = named.map(|name| format!("refs/heads/{name}")).collect();
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let mut asked = vec!["for-each-ref", &format];
    asked.extend(refs.iter().map(String::as_str));
    let (said, _) = git.run(&asked, LIST_BYTES, &[0])?;
    let said = String::from_utf8_lossy(&said);
    let told = said.lines().filter_map(|line| {
        let words: Vec<&str> = line.split('\0').collect();
        let [name, tip, at, upstream, counts @ ..] = &words[..] else {
            return None;
        };
        let tree = trees
            .iter()
            .find(|tree| tree.branch.as_deref() == Some(name))?;
        let counts = counts.iter().enumerate().filter_map(|(base, count)| {
            let (ahead, behind) = count.split_once(' ')?;
            Some((base, ahead.parse().ok()?, behind.parse().ok()?))
        });
        let counts: Vec<(usize, usize, usize)> = counts.collect();
        let follows = counts
            .iter()
            .find(|(base, ..)| bases[*base].name == *upstream);
        let nearest = counts.iter().min_by_key(|(_, ahead, _)| *ahead);
        Some(Branch {
            tree,
            name: tree.branch.as_deref()?,
            tip: (*tip).to_owned(),
            at: at.parse::<f64>().ok()? * 1_000.0,
            base: follows.or(nearest).copied(),
        })
    });
    Ok(told.collect())
}

/// The files changed and not committed, and the new ones: a new folder counts once, and a hidden one, where agents'
/// tools keep their own, not at all.
fn uncommitted(tree: &Path, until: Instant) -> Result<(usize, usize), String> {
    let asked = [
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=normal",
        "--ignore-submodules=dirty",
    ];
    let (said, _) = Git::open(tree, until)?.run(&asked, LIST_BYTES, &[0])?;
    let files = words(&said);
    let (new, changed): (Vec<&String>, Vec<&String>) =
        files.iter().partition(|file| file.starts_with("?? "));
    let own = |file: &&&String| !(file.starts_with("?? .") && file.ends_with('/'));
    Ok((changed.len(), new.iter().filter(own).count()))
}

impl Work {
    fn answer(&self, git: &Git<'_>, asked: &[&str], fine: &[i32]) -> Result<Vec<String>, String> {
        let key: Vec<String> = asked.iter().map(|word| (*word).to_owned()).collect();
        let answers = || self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = answers().get(&key) {
            return Ok(known.clone());
        }
        let (said, whole) = git.run(asked, LIST_BYTES, fine)?;
        if !whole {
            return Err(format!("git {}: too much to read", asked[0]));
        }
        let said = words(&said);
        let mut answers = answers();
        if answers.len() >= ANSWERS_MAX {
            answers.clear();
        }
        answers.insert(key, said.clone());
        Ok(said)
    }

    /// The tree a merge of two commits makes, and the files it leaves in conflict.
    fn merged(
        &self,
        git: &Git<'_>,
        one: &str,
        other: &str,
    ) -> Result<(String, Vec<String>), String> {
        let asked = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            one,
            other,
        ];
        let mut said = self.answer(git, &asked, &[0, 1])?.into_iter();
        let tree = said.next().ok_or("git merge-tree: said nothing")?;
        Ok((tree, said.collect()))
    }

    fn standing(
        &self,
        git: &Git<'_>,
        base: &Base,
        tip: &str,
        ahead: usize,
    ) -> Result<Standing, String> {
        if ahead == 0 {
            let since = format!("{tip}..{}", base.commit);
            let asked = ["rev-list", "--first-parent", "--parents", &since];
            let merges = self.answer(git, &asked, &[0])?;
            let first = merges.first().and_then(|merges| merges.lines().last());
            let onto = first.and_then(|first| first.split(' ').nth(1));
            return Ok(Standing {
                state: match onto.is_none_or(|onto| onto == tip) {
                    true => State::NoCommits,
                    false => State::Landed,
                },
                ..Standing::default()
            });
        }
        let (tree, conflicts) = self.merged(git, &base.commit, tip)?;
        let since = format!("{}...{tip}", base.commit);
        let files = [&DIFF[..], &["--name-only", "-z", &since, "--"]].concat();
        Ok(Standing {
            state: match conflicts.is_empty() && tree == base.tree {
                true => State::Landed,
                false => State::Left,
            },
            conflicts,
            files: self.answer(git, &files, &[0])?.into_iter().collect(),
        })
    }

    /// `threads` tells the conversations of a checkout, and whether it is the main one. `only` a checkout: its branch
    /// and those in conflict with it, without what is not committed, which takes the longest to read.
    fn told(
        &self,
        repo: &Path,
        only: Option<&Path>,
        threads: impl Fn(&Path, bool) -> Value,
    ) -> Result<Value, String> {
        let until = Instant::now() + WAIT;
        let mut git = Git::open(repo, until)?;
        let objects = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ];
        let objects = git.line(&objects).ok_or("git found no objects")?;
        let scratch = std::env::temp_dir().join(format!("omb-work-{}", engine::uuid()));
        fs::create_dir(&scratch).map_err(|why| why.to_string())?;
        let scratch = Scratch(scratch);
        git.scratch = Some((scratch.0.clone(), objects.into()));

        let trees = trees(&git)?;
        let bases = bases(&git);
        let branches = branches(&git, &trees, &bases)?;
        let left = each(&branches, |branch| {
            let standing = branch
                .base
                .map(|(base, ahead, _)| self.standing(&git, &bases[base], &branch.tip, ahead));
            let standing = standing.transpose();
            let uncommitted = only
                .is_none()
                .then(|| uncommitted(&branch.tree.path, until));
            (standing, uncommitted)
        });

        let recent = now() - RECENT;
        let live = |at: usize| {
            let standing = left[at].0.as_ref().ok()?.as_ref()?;
            let (base, ..) = branches[at].base?;
            (standing.state == State::Left && branches[at].at >= recent)
                .then_some((base, &standing.files))
        };
        let asked = |at: usize| only.is_none_or(|only| branches[at].tree.path == only);
        let mut pairs = Vec::new();
        for one in 0..branches.len() {
            for other in one + 1..branches.len() {
                if (asked(one) || asked(other))
                    && let (Some((base, files)), Some((others, theirs))) = (live(one), live(other))
                    && base == others
                    && !files.is_disjoint(theirs)
                {
                    pairs.push((one, other, files, theirs));
                }
            }
        }
        let found = each(&pairs, |(one, other, files, theirs)| {
            let (_, conflicts) = self.merged(&git, &branches[*one].tip, &branches[*other].tip)?;
            let both = conflicts.into_iter();
            let both = both.filter(|file| files.contains(file) && theirs.contains(file));
            Ok::<Vec<String>, String>(both.collect())
        });
        let mut conflicts: Vec<Vec<Value>> = branches.iter().map(|_| Vec::new()).collect();
        for ((one, other, ..), files) in pairs.iter().zip(found) {
            let files = files?;
            if !files.is_empty() {
                let with = |at: usize| json!({ "branch": branches[at].name, "files": files });
                conflicts[*one].push(with(*other));
                conflicts[*other].push(with(*one));
            }
        }

        let told = branches.iter().zip(left).zip(conflicts).enumerate();
        let told = told.filter(|(at, (_, conflicts))| asked(*at) || !conflicts.is_empty());
        let told = told.map(|(_, ((branch, (standing, uncommitted)), conflicts))| {
            let unread = |why: String| {
                eprintln!("omb-server: {} was not read: {why}", branch.name);
            };
            let standing = standing.map_err(unread);
            let standing = standing.ok().flatten();
            let state = standing.as_ref().map(|standing| standing.state);
            let with_base = standing.map(|standing| standing.conflicts);
            let (changed, new) = uncommitted
                .and_then(|read| read.map_err(unread).ok())
                .unzip();
            let main = branch.tree.path == trees[0].path;
            json!({
                "branch": branch.name, "path": branch.tree.path, "main": main, "at": branch.at, "state": state,
                "base": branch.base.map(|(base, ..)| &bases[base].name),
                "ahead": branch.base.map(|(_, ahead, _)| ahead), "behind": branch.base.map(|(.., behind)| behind),
                "changed": changed, "new": new, "baseConflicts": with_base.unwrap_or_default(), "conflicts": conflicts,
                "threads": threads(&branch.tree.path, main),
            })
        });
        let told: Vec<Value> = told.collect();
        let detached = trees.iter().filter(|tree| tree.branch.is_none()).count();
        Ok(json!({ "path": repo, "branches": told, "detached": detached }))
    }
}

fn unread(why: String) -> Refused {
    eprintln!("omb-server: the work in a repository was not read: {why}");
    let why = "Couldn't read this repository. Try again.";
    Refused::Asked(StatusCode::BAD_GATEWAY, why.into())
}

impl Server {
    fn working_folders(&self) -> Result<HashMap<String, PathBuf>, Error> {
        let roster = self.roster();
        let mut threads: HashMap<&str, Vec<&str>> = HashMap::new();
        for (thread, spot) in roster.spots()? {
            if let Some(bot) = spot.bot {
                threads.entry(bot).or_default().push(thread);
            }
        }
        let mut folders = HashMap::new();
        for (bot, threads) in threads {
            let bot = roster.bot(bot).expect("a conversation's bot is there");
            let bot = bot.record()?;
            for thread in threads {
                if let Ok(folder) = admission::working_folder(&self.data, &bot, thread) {
                    folders.insert(thread.to_owned(), folder);
                }
            }
        }
        Ok(folders)
    }

    pub(crate) fn work(
        &self,
        repo: Option<String>,
        checkout: Option<String>,
    ) -> Result<Reply, Refused> {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let folders = self.working_folders()?;
        let uses = {
            let seen = self.work.seen.lock();
            let mut seen = seen.unwrap_or_else(PoisonError::into_inner);
            seen.read_on(&self.messages, &folders, &home)?;
            seen.uses.clone()
        };
        let spots: HashMap<String, Value> = {
            let roster = self.roster();
            let spots = roster.spots()?.into_iter();
            let told = spots.map(|(thread, spot)| {
                let spot = json!({
                    "threadId": thread, "botId": spot.bot, "groupId": spot.group, "title": spot.title, "closed": spot.closed,
                });
                (thread.to_owned(), spot)
            });
            told.collect()
        };
        let repos = changed(&uses, |thread| spots.contains_key(thread));
        let only = checkout.map(|checkout| {
            let checkout = PathBuf::from(checkout);
            checkout.canonicalize().unwrap_or(checkout)
        });
        let of = only
            .as_deref()
            .map(|only| repository(only).unwrap_or_default());
        let Some(asked) = of.or(repo.map(PathBuf::from)) else {
            let mut repos: Vec<_> = repos.into_iter().collect();
            repos.sort_by(|(a, (first, _)), (b, (then, _))| then.total_cmp(first).then(a.cmp(b)));
            let repos: Vec<Value> = repos
                .into_iter()
                .map(|(path, (at, threads))| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    json!({ "path": path, "name": name, "at": at, "threads": threads.len() })
                })
                .collect();
            return Ok(reply::json(StatusCode::OK, &json!({ "repos": repos })));
        };
        let (repo, _) = repos
            .get_key_value(&asked)
            .ok_or_else(|| missing("no conversation changed this repository"))?;
        let own = self.data.join("task-workspaces");
        let own = own.canonicalize().unwrap_or(own);
        let threads = |checkout: &Path, main: bool| {
            let here = uses.iter().filter(|((path, _), _)| path == checkout);
            let mut here: HashMap<&str, Use> =
                here.map(|((_, thread), used)| (&**thread, *used)).collect();
            let inside = checkout.strip_prefix(&own).ok();
            let maker = inside.and_then(|inside| inside.iter().nth(1)?.to_str());
            if let Some(maker) = maker {
                here.entry(maker).or_default().wrote = true;
            }
            let mut here: Vec<(&str, Use)> = here.into_iter().collect();
            here.retain(|(_, used)| used.wrote || !main);
            here.sort_by(|(a, one), (b, other)| {
                let wrote = Reverse(one.wrote).cmp(&Reverse(other.wrote));
                wrote.then(other.at.total_cmp(&one.at)).then(a.cmp(b))
            });
            let told = here.into_iter().filter_map(|(thread, used)| {
                let mut told = spots.get(thread)?.clone();
                told["wrote"] = json!(used.wrote);
                told["at"] = json!((used.at > 0.0).then_some(used.at));
                Some(told)
            });
            Value::Array(told.collect())
        };
        let told = self
            .work
            .told(repo, only.as_deref(), threads)
            .map_err(unread)?;
        Ok(reply::json(StatusCode::OK, &told))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::process::Command;

    struct Repo(PathBuf);

    impl Repo {
        fn new(main: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("omb-work-test-{}", engine::uuid()));
            fs::create_dir_all(folder.join("app")).unwrap();
            let repo = Self(folder.canonicalize().unwrap());
            repo.git("app", &["init", "-q", "-b", main]);
            repo.commit(
                "app",
                &[("a.txt", "one\ntwo\nthree\nfour\nfive\n"), ("b.txt", "b\n")],
            );
            repo.remote(main, "HEAD");
            repo
        }

        fn git(&self, at: &str, args: &[&str]) -> String {
            let set = ["user.name=a", "user.email=a@b.c", "commit.gpgsign=false"];
            let set = set.iter().flat_map(|set| ["-c", set]);
            let mut git = Command::new("git");
            git.arg("-C").arg(self.0.join(at)).args(set).args(args);
            let done = git.env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
            String::from_utf8(done.stdout).unwrap()
        }

        fn commit(&self, at: &str, files: &[(&str, &str)]) {
            for (path, text) in files {
                fs::write(self.0.join(at).join(path), text).unwrap();
            }
            self.git(at, &["add", "."]);
            self.git(at, &["commit", "-qm", "work"]);
        }

        fn remote(&self, branch: &str, commit: &str) {
            let name = format!("refs/remotes/origin/{branch}");
            self.git("app", &["update-ref", &name, commit]);
        }

        fn branch(&self, name: &str, from: &str, files: &[(&str, &str)]) {
            let path = format!("../{name}");
            self.git(
                "app",
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--no-track",
                    "-b",
                    name,
                    &path,
                    from,
                ],
            );
            if !files.is_empty() {
                self.commit(name, files);
            }
        }

        fn told(&self) -> HashMap<String, Value> {
            self.told_of(None)
        }

        fn told_of(&self, only: Option<&Path>) -> HashMap<String, Value> {
            let told = Work::default().told(&self.0.join("app"), only, |_, _| json!([]));
            let told = told.unwrap()["branches"].as_array().unwrap().clone();
            let named = told.into_iter();
            named
                .map(|told| (told["branch"].as_str().unwrap().to_owned(), told))
                .collect()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const FIRST: &str = "ONE\ntwo\nthree\nfour\nfive\n";

    #[test]
    fn two_branches_conflict_only_over_what_both_changed() {
        let repo = Repo::new("main");
        repo.branch("one", "main", &[("a.txt", FIRST)]);
        repo.branch("other", "main", &[("a.txt", "1\ntwo\nthree\nfour\nfive\n")]);
        repo.branch(
            "apart",
            "main",
            &[("a.txt", "one\ntwo\nthree\nfour\nFIVE\n")],
        );
        repo.branch("onwards", "one", &[("c.txt", "c\n")]);
        let told = repo.told();
        let with = |name: &str| told[name]["conflicts"].clone();
        let over = |name: &str| json!({ "branch": name, "files": ["a.txt"] });
        assert_eq!(with("one"), json!([over("other")]));
        assert_eq!(with("other"), json!([over("one"), over("onwards")]));
        assert_eq!(with("apart"), json!([]));
        assert_eq!(told["one"]["state"], "left");
        assert_eq!(told["one"]["base"], "origin/main");
    }

    #[test]
    fn one_checkout_is_told_with_those_it_conflicts_with_and_nothing_else() {
        let repo = Repo::new("main");
        repo.branch("one", "main", &[("a.txt", FIRST), ("b.txt", "one\n")]);
        repo.branch("other", "main", &[("a.txt", "1\ntwo\nthree\nfour\nfive\n")]);
        repo.branch("third", "main", &[("b.txt", "third\n")]);
        let told = repo.told_of(Some(&repo.0.join("other")));
        let over = |name: &str| json!([{ "branch": name, "files": ["a.txt"] }]);
        assert_eq!(told.len(), 2);
        assert_eq!(told["other"]["conflicts"], over("one"));
        assert_eq!(told["one"]["conflicts"], over("other"));
        assert_eq!(told["other"]["changed"], Value::Null);
        let told = repo.told_of(Some(&repo.0.join("app")));
        assert_eq!(told.keys().collect::<Vec<_>>(), ["main"]);
    }

    #[test]
    fn a_conflict_with_the_base_is_not_one_with_a_branch_that_left_it_later() {
        let repo = Repo::new("main");
        repo.branch("early", "main", &[("a.txt", FIRST), ("b.txt", "early\n")]);
        repo.commit("app", &[("a.txt", "1\ntwo\nthree\nfour\nfive\n")]);
        repo.remote("main", "main");
        repo.branch("late", "main", &[("b.txt", "early\n")]);
        let told = repo.told();
        assert_eq!(told["early"]["baseConflicts"], json!(["a.txt"]));
        assert_eq!(told["early"]["conflicts"], json!([]));
        assert_eq!(told["late"]["baseConflicts"], json!([]));
    }

    #[test]
    fn a_branch_is_landed_however_it_was_merged() {
        let repo = Repo::new("develop");
        repo.git(
            "app",
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        repo.branch("squashed", "develop", &[("s.txt", "s\n")]);
        repo.branch("merged", "develop", &[("m.txt", "m\n")]);
        repo.branch("empty", "develop", &[]);
        repo.git("app", &["merge", "-q", "--squash", "squashed"]);
        repo.git("app", &["commit", "-qm", "squashed"]);
        repo.git("app", &["merge", "-q", "--no-ff", "--no-edit", "merged"]);
        repo.remote("develop", "develop");
        repo.commit("app", &[("r.txt", "r\n")]);
        repo.remote("release/1", "develop");
        repo.branch("released", "develop", &[("f.txt", "f\n")]);
        fs::write(repo.0.join("squashed/s.txt"), "again\n").unwrap();
        fs::write(repo.0.join("squashed/new.txt"), "n\n").unwrap();
        fs::create_dir(repo.0.join("squashed/.tool")).unwrap();
        fs::write(repo.0.join("squashed/.tool/x"), "x\n").unwrap();
        let told = repo.told();
        let state = |name: &str| (told[name]["state"].clone(), told[name]["base"].clone());
        assert_eq!(
            state("squashed"),
            (json!("landed"), json!("origin/develop"))
        );
        assert_eq!(state("merged"), (json!("landed"), json!("origin/develop")));
        assert_eq!(
            state("empty"),
            (json!("noCommits"), json!("origin/develop"))
        );
        assert_eq!(
            state("released"),
            (json!("left"), json!("origin/release/1"))
        );
        let uncommitted = (&told["squashed"]["changed"], &told["squashed"]["new"]);
        assert_eq!(uncommitted, (&json!(1), &json!(1)));
    }

    #[test]
    fn nothing_is_written_to_the_repository_and_no_program_it_names_is_run() {
        let repo = Repo::new("main");
        let ran = repo.0.join("ran");
        let driver = format!("touch '{}'", ran.display());
        repo.git("app", &["config", "merge.own.driver", &driver]);
        repo.commit("app", &[(".gitattributes", "a.txt merge=own\n")]);
        repo.remote("main", "main");
        repo.branch("one", "main", &[("a.txt", FIRST)]);
        repo.branch("other", "main", &[("a.txt", "1\ntwo\nthree\nfour\nfive\n")]);
        let count = || repo.git("app", &["count-objects", "-v"]);
        let before = count();
        let told = repo.told();
        assert_eq!(count(), before);
        assert_eq!(told["one"]["conflicts"][0]["branch"], "other");
        assert!(!ran.exists());
    }

    #[test]
    fn a_call_names_where_it_worked_and_whether_it_wrote() {
        let call = |tool: &str, input: &str| {
            let (tool, input) = (tool.to_owned(), input.to_owned());
            let call = Call {
                row: 1,
                at: 1.0,
                thread: "t".into(),
                tool,
                input,
            };
            named(&call, Some(&"/work".into()), Path::new("/home/me"))
        };
        let at = |path: &str| vec![PathBuf::from(path)];
        let edit = r#"{"path":"app/a.rs","edits":[{"newText":"see /etc/hosts"}]}"#;
        assert_eq!(call("edit", edit), (at("/work/app/a.rs"), true));
        assert_eq!(
            call("write", r#"{"path":"/x/a.rs","content":"cut o"#),
            (at("/x/a.rs"), true)
        );
        let commit = r#"{"command":"cd /x && git -C . commit -qm 'a'"}"#;
        assert_eq!(call("bash", commit), (at("/x"), true));
        let look = r#"{"command":"cd ~/x && git log; echo commit"}"#;
        assert_eq!(call("bash", look), (at("/home/me/x"), false));
    }

    #[test]
    fn a_worktree_is_of_the_repository_it_was_added_to() {
        let repo = Repo::new("main");
        repo.branch("one", "main", &[]);
        let app = repo.0.join("app");
        assert_eq!(repository(&repo.0.join("one")), Some(app.clone()));
        assert_eq!(repository(&app), Some(app));
        assert_eq!(repository(&repo.0), None);
    }

    #[test]
    fn a_repository_that_was_only_read_or_whose_conversations_are_gone_is_not_told() {
        let repo = Repo::new("main");
        repo.branch("one", "main", &[]);
        let used = |folder: &str, thread: &str, at, wrote| {
            let checkout = (repo.0.join(folder), thread.to_owned());
            (checkout, Use { at, wrote })
        };
        let there = |thread: &str| thread != "gone";
        let read = HashMap::from([
            used("app", "reader", 3.0, false),
            used("app", "gone", 4.0, true),
        ]);
        assert!(changed(&read, there).is_empty());
        let mut wrote = read;
        wrote.extend([used("one", "a", 1.0, true), used("app", "b", 2.0, true)]);
        let told = HashMap::from([(repo.0.join("app"), (2.0, BTreeSet::from(["a", "b"])))]);
        assert_eq!(changed(&wrote, there), told);
    }
}
