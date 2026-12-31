//! What became of a pull request on GitHub, asked with the person's own `gh`, for `wait_until`. Security: only states,
//! counts and times are asked for, so nothing another person wrote there reaches a bot through this.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::engine::signal_group;
use crate::programs;
use crate::routines::text;

pub const KIND: &str = "pull_request";
const QUERY: &str = include_str!("pull_request.graphql");
const ANSWER_WAIT: Duration = Duration::from_secs(10);
const ANSWER_MAX: u64 = 1024 * 1024;
/// GitHub needs a moment after a push to list the new commit's checks and to try the merge.
const SETTLES: f64 = 2.0 * 60_000.0;
const RUNNING: [&str; 6] = [
    "EXPECTED",
    "IN_PROGRESS",
    "PENDING",
    "QUEUED",
    "REQUESTED",
    "WAITING",
];

/// Why it was not read; `true` where asking again cannot help.
type Unread = (String, bool);

/// The address of the pull request itself, whichever of its pages was given.
pub fn address(given: &str) -> Option<String> {
    let url = Url::parse(given.trim()).ok()?;
    let plain = url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    let [owner, name, number] = parts(url.path()).filter(|_| plain)?;
    Some(format!("https://github.com/{owner}/{name}/pull/{number}"))
}

fn parts(path: &str) -> Option<[&str; 3]> {
    let mut parts = path.strip_prefix('/')?.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let number = parts.next().filter(|word| *word == "pull");
    let number = number.and_then(|_| parts.next())?;
    let named = |word: &str| {
        !word.is_empty()
            && word
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    let counted = number.parse::<i32>().is_ok_and(|number| number > 0);
    (named(owner) && named(name) && counted).then_some([owner, name, number])
}

/// The sentence about what was found, after the pull request's address, and its key in the app's language packs.
pub fn told(found: &str) -> (&'static str, &'static str) {
    match found {
        "merged" => ("was merged", "pullMerged"),
        "closed" => ("was closed without being merged", "pullClosed"),
        "conflict" => ("has conflicts with its base branch", "pullConflict"),
        "failed" => ("has failing checks", "pullFailed"),
        "words" => ("has a new review or comment", "pullWords"),
        "review" => (
            "has no failing checks and no conflicts, and waits for a reviewer",
            "pullReview",
        ),
        _ => ("has no failing checks and no conflicts", "pullReady"),
    }
}

/// One look at the pull request a condition follows. True once it holds something the bot was not told yet, which is
/// then in the condition's `found`.
pub fn look(condition: &mut Value, at: f64) -> Result<bool, Unread> {
    let pull = read(text(condition, "url"))?;
    Ok(met(&pull, condition, at))
}

fn read(address: &str) -> Result<Value, Unread> {
    let later = |why: &str| (why.to_owned(), false);
    let never = |why: &str| (why.to_owned(), true);
    let path = address.strip_prefix("https://github.com").and_then(parts);
    let [owner, name, number] = path.ok_or_else(|| never("That is not a pull request."))?;
    let mut command = Command::new("gh");
    command
        .args(["api", "graphql", "--hostname", "github.com"])
        .args(["-f", &format!("query={QUERY}")])
        .args(["-f", &format!("owner={owner}")])
        .args(["-f", &format!("name={name}")])
        .args(["-F", &format!("number={number}")])
        .current_dir("/")
        .env("PATH", programs::path())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env_remove("GH_DEBUG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|_| never("Following a pull request needs GitHub's gh program, which is not on this computer. Tell the person."))?;
    let out = child.stdout.take().expect("its output is piped");
    let (tell, hear) = mpsc::channel();
    thread::spawn(move || {
        let mut said = Vec::new();
        let read = out.take(ANSWER_MAX).read_to_end(&mut said);
        let _ = tell.send(read.map(|_| said));
    });
    let said = hear.recv_timeout(ANSWER_WAIT);
    if !matches!(said, Ok(Ok(_))) {
        signal_group(child.id(), libc::SIGKILL);
    }
    let ended = child.wait();
    let said = said
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| later("GitHub took too long to answer."))?;
    let said: Value = serde_json::from_slice(&said).unwrap_or_default();
    if ended.is_ok_and(|ended| ended.code() == Some(4)) || said["status"] == "401" {
        return Err(never(
            "gh is not signed in to GitHub on this computer. Ask the person to run gh auth login.",
        ));
    }
    let pull = &said["data"]["repository"]["pullRequest"];
    if pull.is_object() {
        return Ok(pull.clone());
    }
    Err(match said["errors"][0]["type"] == "NOT_FOUND" {
        true => {
            never("There is no such pull request, or the account gh is signed in to cannot see it.")
        }
        false => later("GitHub could not be reached."),
    })
}

/// When somebody else last wrote there. What the person's own account wrote may be the bot's own words, and a comment
/// by an app is mostly a report on the checks.
fn heard(pull: &Value) -> &str {
    let rows = |name: &str| pull[name]["nodes"].as_array().into_iter().flatten();
    let reviews = rows("reviews")
        .filter(|one| one["state"] == "COMMENTED" || one["state"] == "CHANGES_REQUESTED")
        .map(|one| (one, "submittedAt"));
    let comments = rows("comments")
        .filter(|one| one["author"]["__typename"] != "Bot")
        .map(|one| (one, "createdAt"));
    let theirs = reviews
        .chain(comments)
        .filter(|(one, _)| one["viewerDidAuthor"] == false);
    theirs
        .map(|(one, at)| text(one, at))
        .max()
        .unwrap_or_default()
}

/// How it stands: what is in the way of merging it, or that nothing is.
fn stands(pull: &Value) -> Vec<&'static str> {
    let checks = &pull["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
    let counts = ["checkRunCountsByState", "statusContextCountsByState"]
        .into_iter()
        .filter_map(|name| checks["contexts"][name].as_array())
        .flatten();
    let running = RUNNING.contains(&text(checks, "state"))
        || counts
            .filter(|one| one["count"].as_u64() > Some(0))
            .any(|one| RUNNING.contains(&text(one, "state")));
    let failed = !running && ["FAILURE", "ERROR"].contains(&text(checks, "state"));
    let mut found = Vec::new();
    if pull["mergeable"] == "CONFLICTING" {
        found.push("conflict");
    }
    if failed {
        found.push("failed");
    }
    if !running && !failed && pull["mergeable"] == "MERGEABLE" {
        let waits = ["REVIEW_REQUIRED", "CHANGES_REQUESTED"];
        found.push(match waits.contains(&text(pull, "reviewDecision")) {
            true => "review",
            false => "ready",
        });
    }
    found
}

fn met(pull: &Value, condition: &mut Value, at: f64) -> bool {
    let over = match text(pull, "state") {
        "MERGED" => Some("merged"),
        "CLOSED" => Some("closed"),
        _ => None,
    };
    if let Some(over) = over {
        condition["found"] = json!([over]);
        return true;
    }
    if condition["head"] != pull["headRefOid"] {
        condition["head"] = pull["headRefOid"].clone();
        condition["headAt"] = at.into();
        condition["told"] = json!([]);
    }
    let settled = at - condition["headAt"].as_f64().unwrap_or(at) >= SETTLES;
    let stands = stands(pull);
    let untried = pull["mergeable"] == "UNKNOWN";
    let mut told: Vec<Value> = condition["told"].as_array().cloned().unwrap_or_default();
    told.retain(|one| stands.iter().any(|now| one == now) || untried && one != "failed");
    let mut found = stands;
    found.retain(|one| (settled || *one == "failed") && !told.iter().any(|old| old == one));
    told.extend(found.iter().map(|one| Value::from(*one)));
    let heard = heard(pull);
    if condition["heard"].is_null() {
        condition["heard"] = heard.into();
    } else if heard > text(condition, "heard") {
        condition["heard"] = heard.into();
        found.insert(0, "words");
    }
    condition["told"] = told.into();
    condition["found"] = json!(found);
    !found.is_empty()
}

/// The condition after a look whose finds are left for the next look to tell; that it is over is kept.
pub fn untold(before: &Value, mut after: Value) -> Value {
    let found = after["found"].take();
    let found = found.as_array().map_or(&[][..], Vec::as_slice);
    if found.iter().any(|one| one == "merged" || one == "closed") {
        after["found"] = json!(found);
        return after;
    }
    if let Some(told) = after["told"].as_array_mut() {
        told.retain(|one| !found.contains(one));
    }
    if !before["heard"].is_null() {
        after["heard"] = before["heard"].clone();
    }
    after
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: f64 = 60_000.0;

    fn pull(head: &str, mergeable: &str, checks: Value) -> Value {
        json!({
            "state": "OPEN", "mergeable": mergeable, "reviewDecision": null, "headRefOid": head,
            "reviews": { "nodes": [] }, "comments": { "nodes": [] },
            "commits": { "nodes": [{ "commit": { "statusCheckRollup": checks } }] },
        })
    }

    fn checks(state: &str, runs: &[(&str, u64)]) -> Value {
        let runs: Vec<Value> = runs
            .iter()
            .map(|(state, count)| json!({ "state": state, "count": count }))
            .collect();
        json!({ "state": state, "contexts": { "checkRunCountsByState": runs, "statusContextCountsByState": null } })
    }

    #[test]
    fn only_a_pull_request_on_github_is_followed() {
        for given in [
            "https://github.com/a/b.c/pull/12",
            " https://github.com/a/b.c/pull/12/files?w=1#x ",
        ] {
            let found = address(given);
            assert_eq!(found.as_deref(), Some("https://github.com/a/b.c/pull/12"));
        }
        for wrong in [
            "https://github.com/a/b/issues/12",
            "https://github.com/a/b/pull/x",
            "https://github.com/a/b/pull/0",
            "https://github.com/a/b/pull",
            "https://github.com/a/b%20c/pull/1",
            "https://github.com.evil.dev/a/b/pull/1",
            "https://me@github.com/a/b/pull/1",
            "http://github.com/a/b/pull/1",
            "https://gitlab.com/a/b/pull/1",
            "a/b/pull/1",
        ] {
            assert_eq!(address(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_pushed_commit_is_followed_until_its_checks_end() {
        let mut condition = json!({});
        let bare = pull("a", "MERGEABLE", Value::Null);
        assert!(!met(&bare, &mut condition, 0.0));
        let running = checks("FAILURE", &[("IN_PROGRESS", 1), ("FAILURE", 1)]);
        let running = pull("a", "MERGEABLE", running);
        assert!(!met(&running, &mut condition, 5.0 * MINUTE));
        let failed = pull("a", "MERGEABLE", checks("FAILURE", &[("QUEUED", 0)]));
        assert!(met(&failed, &mut condition, 6.0 * MINUTE));
        assert_eq!(condition["found"], json!(["failed"]));
        assert!(!met(&failed, &mut condition, 7.0 * MINUTE));
        let passed = checks("SUCCESS", &[("SUCCESS", 3), ("SKIPPED", 1)]);
        let passed = pull("b", "MERGEABLE", passed);
        assert!(!met(&passed, &mut condition, 8.0 * MINUTE));
        assert!(met(&passed, &mut condition, 10.0 * MINUTE));
        assert_eq!(condition["found"], json!(["ready"]));
    }

    #[test]
    fn what_the_first_look_finds_is_still_told_by_the_next() {
        let before = json!({ "heard": "2026-01-01T00:00:00Z" });
        let mut now = pull("a", "MERGEABLE", checks("FAILURE", &[]));
        now["comments"]["nodes"] =
            json!([{ "createdAt": "2026-01-02T00:00:00Z", "viewerDidAuthor": false }]);
        let mut condition = before.clone();
        assert!(met(&now, &mut condition, 0.0));
        let mut condition = untold(&before, condition);
        assert!(met(&now, &mut condition, MINUTE));
        assert_eq!(condition["found"], json!(["words", "failed"]));
    }

    #[test]
    fn a_base_that_moves_tells_nothing_twice() {
        let mut condition = json!({ "head": "a", "headAt": 0, "heard": "" });
        let mut now = pull("a", "MERGEABLE", Value::Null);
        assert!(met(&now, &mut condition, 9.0 * MINUTE));
        for mergeable in ["UNKNOWN", "MERGEABLE"] {
            now["mergeable"] = mergeable.into();
            assert!(!met(&now, &mut condition, 9.0 * MINUTE), "{mergeable}");
        }
        now["mergeable"] = "CONFLICTING".into();
        assert!(met(&now, &mut condition, 9.0 * MINUTE));
        assert_eq!(condition["found"], json!(["conflict"]));
        now["state"] = "MERGED".into();
        assert!(met(&now, &mut condition, 9.0 * MINUTE));
        assert_eq!(condition["found"], json!(["merged"]));
    }

    #[test]
    fn what_others_write_is_told_once_and_ones_own_words_never() {
        let review = |state: &str, at: &str, own: bool| json!({ "state": state, "submittedAt": at, "viewerDidAuthor": own });
        let comment = |by: &str, at: &str, own: bool| json!({ "createdAt": at, "viewerDidAuthor": own, "author": { "__typename": by } });
        let mut now = pull("a", "UNKNOWN", Value::Null);
        now["reviews"]["nodes"] = json!([review("COMMENTED", "2026-01-01T00:00:00Z", false)]);
        let mut condition = json!({});
        assert!(!met(&now, &mut condition, 0.0));
        now["reviews"]["nodes"] = json!([review("APPROVED", "2026-01-02T00:00:00Z", false)]);
        now["comments"]["nodes"] = json!([
            comment("User", "2026-01-02T00:00:00Z", true),
            comment("Bot", "2026-01-02T00:00:00Z", false),
        ]);
        assert!(!met(&now, &mut condition, 0.0));
        now["comments"]["nodes"] = json!([comment("User", "2026-01-03T00:00:00Z", false)]);
        assert!(met(&now, &mut condition, 0.0));
        assert_eq!(condition["found"], json!(["words"]));
        assert!(!met(&now, &mut condition, 0.0));
        now["mergeable"] = "MERGEABLE".into();
        now["reviewDecision"] = "CHANGES_REQUESTED".into();
        assert!(met(&now, &mut condition, 3.0 * MINUTE));
        assert_eq!(condition["found"], json!(["review"]));
    }
}
