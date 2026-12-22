//! Routines and webhooks as the app lists them, from the folder's own files on every request: nothing here runs, holds or
//! changes one.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use regress::Regex;
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;

use crate::fields::Fields;
use crate::messages::Error;
use crate::sessions::now;
use crate::stored::{self, Text};

const WEEK_MS: f64 = 7.0 * 24.0 * 3_600_000.0;
const NEWEST_RUNS: usize = 5;
const NO_STARTS_BEFORE_SPACING: usize = 3;
const NO_START: &str = "'s cloud desktop didn't start.";

/// Which runs a request asks for (server/routine-run-window.ts).
pub enum Runs {
    In(String),
    Between(Option<f64>, Option<f64>),
    Window(f64),
}

#[derive(Default, Deserialize)]
struct Routines<'a> {
    #[serde(borrow)]
    routines: Vec<&'a RawValue>,
    #[serde(borrow)]
    runs: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Routine {
    id: String,
    prompt: Text,
    run_on: String,
    updated_at: f64,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    path: Text,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    routine_id: String,
    thread_id: Option<String>,
    status: String,
    created_at: f64,
    scheduled_for: f64,
    finished_at: Option<f64>,
    #[serde(default)]
    seen_at: f64,
    error: Option<Text>,
    skipped: Option<Skipped>,
}

#[derive(Deserialize)]
struct Skipped {
    told: Option<bool>,
}

impl Run {
    fn is(&self, statuses: &[&str]) -> bool {
        statuses.contains(&self.status.as_str())
    }

    fn unfinished(&self) -> bool {
        self.is(&["queued", "running", "waiting"])
    }

    fn problem(&self) -> bool {
        self.is(&["failed", "missed"])
    }

    fn ended(&self) -> f64 {
        self.finished_at.unwrap_or(self.created_at)
    }

    fn never_started(&self) -> bool {
        let error = self.error.as_ref().map_or("", |error| &error.0);
        let line = error.split(['\n', '\r', '\u{2028}', '\u{2029}']).next();
        self.status == "failed"
            && line
                .and_then(|line| line.rfind(NO_START))
                .is_some_and(|bot| bot > 0)
    }
}

/// Takes the rows whose `member` goes out of `list`, and returns their ids.
fn split(
    file: &mut Fields,
    list: &'static str,
    member: &str,
    goes: impl Fn(&str) -> bool,
) -> Result<Vec<String>, Error> {
    let Some(rows) = file.get(list).map(str::to_owned) else {
        return Ok(Vec::new());
    };
    let rows: Vec<Box<RawValue>> = serde_json::from_str(&rows)?;
    let (mut left, mut gone) = (Vec::new(), Vec::new());
    for json in rows {
        let row: serde_json::Value = stored::lossy(json.get())?;
        if row
            .pointer(member)
            .and_then(|named| named.as_str())
            .is_some_and(&goes)
        {
            gone.push(row["id"].as_str().unwrap_or_default().to_owned());
        } else {
            left.push(json);
        }
    }
    file.put(list, &left);
    Ok(gone)
}

/// A deleted bot's routines with their runs, and its webhooks with what they received (`removeForBot` in
/// server/routines.ts and server/webhooks.ts). Returns the ids of both.
pub fn forget_bot(data: &Path, bot: &str) -> Result<(Vec<String>, Vec<String>), Error> {
    let (mut routines, mut webhooks) = (Vec::new(), Vec::new());
    if let Some(text) = stored::read(data, "routines.json")? {
        let mut file: Fields = serde_json::from_str(&text)?;
        routines = split(&mut file, "routines", "/botId", |id| id == bot)?;
        let runs = split(&mut file, "runs", "/botId", |id| id == bot)?;
        if !(routines.is_empty() && runs.is_empty()) {
            stored::write(data, "routines.json", &serde_json::to_string(&file)?)?;
        }
    }
    if let Some(text) = stored::read(data, "webhooks.json")? {
        let mut file: Fields = serde_json::from_str(&text)?;
        let received = file.get("webhooks").unwrap_or("[]").to_owned();
        let received: Vec<serde_json::Value> = stored::lossy(&received)?;
        let received = received.iter().filter(|webhook| webhook["botId"] == bot);
        let received: Vec<String> = received
            .filter_map(|webhook| Some(format!("{}:", webhook["endpointId"].as_str()?)))
            .collect();
        webhooks = split(&mut file, "webhooks", "/botId", |id| id == bot)?;
        let deleted = split(&mut file, "deleted", "/webhook/botId", |id| id == bot)?;
        split(&mut file, "attempts", "/webhookId", |id| {
            webhooks.iter().any(|gone| gone == id)
        })?;
        split(&mut file, "deliveries", "/key", |key| {
            received.iter().any(|endpoint| key.starts_with(endpoint))
        })?;
        if !(webhooks.is_empty() && deleted.is_empty()) {
            stored::write(data, "webhooks.json", &serde_json::to_string(&file)?)?;
        }
    }
    Ok((routines, webhooks))
}

/// `history` names a routine whose past occurrences are asked for too; they are kept in a ledger that is not ported.
pub fn routines(
    data: &Path,
    asked: &Runs,
    history: Option<&str>,
    left_alone: &dyn Fn(&serde_json::Value) -> Option<&'static str>,
) -> Result<Option<impl serde::Serialize + use<>>, Error> {
    let text = stored::read(data, "routines.json")?
        .unwrap_or_else(|| r#"{"routines":[],"runs":[]}"#.into());
    let file: Routines = serde_json::from_str(&text)?;
    let runs = file
        .runs
        .iter()
        .map(|json| serde_json::from_str(json.get()))
        .collect::<Result<Vec<Run>, _>>()?;
    let mut own: HashMap<&str, Vec<&Run>> = HashMap::new();
    for run in &runs {
        own.entry(&run.routine_id).or_default().push(run);
    }
    let mut listed = Vec::new();
    for json in &file.routines {
        let routine: Routine = serde_json::from_str(json.get())?;
        if history == Some(routine.id.as_str()) {
            return Ok(None);
        }
        let own = own.get(routine.id.as_str()).map_or(&[][..], Vec::as_slice);
        let mut shown = with_health(json, &routine, own)?;
        if let Some(why) = left_alone(&stored::lossy(json.get())?) {
            let mut warned: Fields = serde_json::from_str(shown.get())?;
            warned.put("warning", &not_run(why));
            shown = serde_json::value::to_raw_value(&warned)?;
        }
        listed.push(shown);
    }
    let mut newest: Vec<usize> = (0..runs.len()).collect();
    newest.sort_by(|a, b| runs[*b].scheduled_for.total_cmp(&runs[*a].scheduled_for));
    let kept = match asked {
        Runs::In(thread) => {
            newest.retain(|run| runs[*run].thread_id.as_ref() == Some(thread));
            newest
        }
        Runs::Between(from, to) => {
            newest.retain(|run| {
                let due = runs[*run].scheduled_for;
                from.is_none_or(|from| due >= from) && to.is_none_or(|to| due <= to)
            });
            newest
        }
        Runs::Window(since) => window(&runs, newest, *since),
    };
    let shown = kept
        .into_iter()
        .map(|run| {
            let mut run: Fields = serde_json::from_str(file.runs[run].get())?;
            if run
                .get("attachments")
                .is_none_or(|attachments| attachments == "null")
            {
                run.put("attachments", &json!([]));
            }
            Ok(serde_json::value::to_raw_value(&run)?)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Listing {
        routines: Vec<Box<RawValue>>,
        runs: Vec<Box<RawValue>>,
        run_limits: serde_json::Value,
    }
    Ok(Some(Listing {
        routines: listed,
        runs: shown,
        run_limits: json!({ "runMinutes": 180, "goalMinutes": 720 }),
    }))
}

/// The runs the app loads at start: recent ones, and whatever their age each routine's newest back to a settled one that
/// was no problem, every unfinished one and every problem not yet seen.
fn window(runs: &[Run], mut newest: Vec<usize>, since: f64) -> Vec<usize> {
    let mut reached: HashMap<&str, (usize, bool)> = HashMap::new();
    newest.retain(|run| {
        let run = &runs[*run];
        let (count, settled) = reached.entry(&run.routine_id).or_default();
        let within = *count < NEWEST_RUNS || !*settled;
        *count += 1;
        *settled |= !run.is(&["cancelled"]) && !run.unfinished() && !run.problem();
        within
            || run.scheduled_for >= since
            || run.unfinished()
            || (run.problem() && run.seen_at == 0.0)
    });
    newest
}

/// One automation as clients are told of it; `left_alone` says why this server does not run it.
pub fn one(
    routine: &serde_json::Value,
    runs: &[serde_json::Value],
    left_alone: Option<&str>,
) -> Result<serde_json::Value, Error> {
    let own = runs.iter().filter(|run| run["routineId"] == routine["id"]);
    let own = own
        .map(|run| serde_json::from_value(run.clone()))
        .collect::<Result<Vec<Run>, _>>()?;
    let json = serde_json::value::to_raw_value(routine)?;
    let read: Routine = serde_json::from_str(json.get())?;
    let shown = with_health(&json, &read, &own.iter().collect::<Vec<_>>())?;
    let mut shown: serde_json::Value = serde_json::from_str(shown.get())?;
    if let Some(why) = left_alone {
        shown["warning"] = not_run(why).into();
    }
    Ok(shown)
}

pub fn not_run(why: &str) -> String {
    format!("This app does not run this automation: {why}.")
}

/// `routineWithHealth` in server/routine-list.ts; `runs` are the routine's own, in the order they are held.
fn with_health(json: &RawValue, routine: &Routine, runs: &[&Run]) -> Result<Box<RawValue>, Error> {
    let mut outcomes: Vec<&Run> = runs
        .iter()
        .rev()
        .copied()
        .filter(|run| run.is(&["failed", "completed"]))
        .collect();
    outcomes.sort_by(|a, b| {
        b.ended()
            .total_cmp(&a.ended())
            .then(b.created_at.total_cmp(&a.created_at))
    });
    let failures = outcomes
        .iter()
        .take_while(|run| run.status != "completed")
        .count();
    let no_starts = outcomes
        .iter()
        .take_while(|run| run.never_started() && run.created_at >= routine.updated_at)
        .count();
    let week_ago = now() - WEEK_MS;
    let week: Vec<&&Run> = runs
        .iter()
        .filter(|run| run.is(&["completed", "failed", "missed"]) && run.ended() >= week_ago)
        .filter(|run| {
            run.skipped
                .as_ref()
                .is_none_or(|skipped| skipped.told == Some(true))
        })
        .collect();
    let mut shown: Fields = serde_json::from_str(json.get())?;
    shown.remove("installedPackage");
    if shown
        .get("attachments")
        .is_none_or(|attachments| attachments == "null")
    {
        shown.put("attachments", &json!([]));
    }
    if failures > 0 {
        shown.put("failureStreak", &failures);
    }
    if no_starts >= NO_STARTS_BEFORE_SPACING {
        shown.put("noStartStreak", &no_starts);
    }
    if !week.is_empty() {
        let ok = week.iter().filter(|run| run.status == "completed").count();
        shown.put("weekRuns", &json!({ "ok": ok, "total": week.len() }));
    }
    if let Some(warning) = host_warning(routine) {
        shown.put("warning", &warning);
    }
    Ok(serde_json::value::to_raw_value(&shown)?)
}

/// Paths written for another operating system, which the computer that runs the routine cannot open
/// (server/routine-execution.ts). A routine runs on this Mac or on a cloud computer, which is Linux.
fn host_warning(routine: &Routine) -> Option<String> {
    let attached = routine
        .attachments
        .iter()
        .map(|attachment| attachment.path.0.as_str());
    let texts = std::iter::once(routine.prompt.0.as_str()).chain(attached);
    let cloud = routine.run_on == "cloud";
    let found = foreign_paths(texts, cloud);
    let host = if cloud { "Linux" } else { "macOS" };
    let them = if found.len() > 1 { "them" } else { "it" };
    (!found.is_empty()).then(|| {
        format!(
            "This routine names {}, which cannot exist on the {host} computer that runs it. Change {them} to a path on that computer, or attach the file to the routine.",
            found.join(", ")
        )
    })
}

/// The first few paths in `texts` that the computer a run is on cannot have.
pub fn foreign_paths<'a>(texts: impl Iterator<Item = &'a str>, linux_host: bool) -> Vec<&'a str> {
    static PATHS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r#"(?<![\w/\\:])(?:[A-Za-z]:[\\/](?![\\/])|\\\\[\w.$-]+\\)[^\s"'`<>|)\]]*"#,
            r#"(?<![\w.~:/\\-])/home/[^\s"'`<>|)\]]*"#,
            r#"(?<![\w.~:/\\-])/(?:Users|Volumes)/[^\s"'`<>|)\]]*"#,
        ]
        .map(|pattern| Regex::new(pattern).expect("the pattern is fixed"))
    });
    let [windows, linux, mac] = &*PATHS;
    let foreign = if linux_host {
        [windows, mac]
    } else {
        [windows, linux]
    };
    let mut found: Vec<&str> = Vec::new();
    for text in texts {
        for path in foreign.iter().flat_map(|pattern| pattern.find_iter(text)) {
            let path = text[path.range()].trim_end_matches(['.', ',', ';', ':']);
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found.truncate(3);
    found
}

/// Security: a webhook's secret, even hashed or sealed, never leaves this function.
pub fn webhooks(data: &Path) -> Result<impl serde::Serialize + use<>, Error> {
    #[derive(Deserialize)]
    struct Webhooks {
        webhooks: Vec<Box<RawValue>>,
        #[serde(default)]
        attempts: Vec<Box<RawValue>>,
    }
    let text = stored::read(data, "webhooks.json")?.unwrap_or_else(|| r#"{"webhooks":[]}"#.into());
    let file: Webhooks = serde_json::from_str(&text)?;
    let webhooks = file
        .webhooks
        .iter()
        .map(|json| {
            let mut webhook: Fields = serde_json::from_str(json.get())?;
            for key in ["secretHash", "sealedSecret"] {
                webhook.remove(key);
            }
            Ok(serde_json::value::to_raw_value(&webhook)?)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    #[derive(serde::Serialize)]
    struct Listing {
        webhooks: Vec<Box<RawValue>>,
        attempts: Vec<Box<RawValue>>,
        ingress: serde_json::Value,
    }
    Ok(Listing {
        webhooks,
        attempts: file.attempts,
        ingress: json!({ "available": false, "baseUrl": "", "error": "omb-server receives no webhooks yet" }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routine(prompt: &str, run_on: &str) -> Routine {
        Routine {
            id: "r".into(),
            prompt: Text(prompt.into()),
            run_on: run_on.into(),
            updated_at: 5.0,
            attachments: vec![],
        }
    }

    #[test]
    fn a_path_from_another_system_is_named() {
        let named = |prompt, run_on| host_warning(&routine(prompt, run_on));
        assert_eq!(
            named("read /Users/me/a.md, C://x and https://x/home/y", "maus"),
            None
        );
        assert!(named(r"open C:\work\a.txt. Then /home/me/b", "maus").unwrap().starts_with(r"This routine names C:\work\a.txt, /home/me/b, which cannot exist on the macOS computer that runs it. Change them "));
        assert!(named("read /Users/me/a.md.", "cloud").unwrap().contains("names /Users/me/a.md, which cannot exist on the Linux computer that runs it. Change it "));
    }

    fn run(status: &str, at: f64, more: &str) -> Run {
        serde_json::from_str(&format!(
            r#"{{"routineId":"r","status":"{status}","createdAt":{at},"scheduledFor":{at}{more}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_cloud_computer_that_never_started_is_counted_since_the_last_change() {
        let failed = r#","error":"Bot's cloud desktop didn't start. Try again""#;
        let runs = [
            run("completed", 1.0, ""),
            run("failed", 4.0, failed),
            run("failed", 6.0, failed),
            run("failed", 7.0, failed),
            run("failed", 8.0, failed),
        ];
        let shown = |runs: &[&Run]| {
            with_health(
                RawValue::from_string("{}".into()).unwrap().as_ref(),
                &routine("", "cloud"),
                runs,
            )
            .unwrap()
            .get()
            .to_owned()
        };
        assert_eq!(
            shown(&runs.iter().collect::<Vec<_>>()),
            r#"{"attachments":[],"failureStreak":4,"noStartStreak":3}"#
        );
        assert_eq!(
            shown(&runs[..4].iter().collect::<Vec<_>>()),
            r#"{"attachments":[],"failureStreak":3}"#
        );
    }

    #[test]
    fn a_webhooks_secret_stays() {
        let dir = std::env::temp_dir().join(format!("omb-webhooks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("webhooks.json"),
            r#"{"webhooks":[{"id":"w","secretHash":"h","sealedSecret":"s","name":"n"}]}"#,
        )
        .unwrap();
        let told = serde_json::to_string(&webhooks(&dir).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(
            told.starts_with(r#"{"webhooks":[{"id":"w","name":"n"}],"attempts":[],"#),
            "{told}"
        );
    }
}
