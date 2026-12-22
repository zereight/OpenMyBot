use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};

/// Updates this app from the checkout it was built from, since no one else publishes builds of it: only when the
/// person asks, it looks for commits on main that this build does not have, builds them beside the running app, and
/// swaps the new one in as the app opens again.
#[derive(Clone)]
pub struct Updater {
    built: Built,
    state: Arc<Mutex<Value>>,
    tell: Arc<dyn Fn(Value) + Send + Sync>,
}

#[derive(Clone)]
struct Built {
    checkout: PathBuf,
    commit: String,
}

fn built(resources: &Path) -> Option<Built> {
    let told: Value =
        serde_json::from_slice(&std::fs::read(resources.join("build.json")).ok()?).ok()?;
    let checkout = PathBuf::from(told["checkout"].as_str()?);
    let commit = told["commit"].as_str()?.to_owned();
    let sound = commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    (sound && checkout.join("scripts/local-release.mjs").exists())
        .then_some(Built { checkout, commit })
}

/// The person's own shell finds git, node, pnpm and cargo, which an app opened from Finder does not.
fn in_checkout(checkout: &Path, script: &str) -> Command {
    let mut shell = Command::new("/bin/zsh");
    shell
        .args(["-l", "-i", "-c", script])
        .current_dir(checkout)
        .stdin(Stdio::null());
    shell
}

/// How many commits main has that this build lacks.
fn newer(built: &Built) -> Result<u64, String> {
    let asked = Command::new("/usr/bin/git")
        .current_dir(&built.checkout)
        .args(["fetch", "--quiet", "origin", "main"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if !asked.status.success() {
        return Err(last_line(&asked.stderr));
    }
    let counted = Command::new("/usr/bin/git")
        .current_dir(&built.checkout)
        .args(["rev-list", "--count"])
        .arg(format!("{}..origin/main", built.commit))
        .output()
        .map_err(|error| error.to_string())?;
    String::from_utf8_lossy(&counted.stdout)
        .trim()
        .parse()
        .map_err(|_| last_line(&counted.stderr))
}

fn last_line(said: &[u8]) -> String {
    String::from_utf8_lossy(said)
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("The update failed.")
        .trim()
        .chars()
        .take(300)
        .collect()
}

/// scripts/local-release.mjs says what went wrong as `{ "error": … }`.
fn failure(said: &str) -> String {
    said.rfind("{\n  \"error\"")
        .and_then(|at| {
            serde_json::Deserializer::from_str(&said[at..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .and_then(|told| told["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| last_line(said.as_bytes()))
}

impl Updater {
    /// None for an app whose checkout is gone, which has nothing to update from.
    pub fn of_app(resources: &Path, tell: impl Fn(Value) + Send + Sync + 'static) -> Option<Self> {
        Some(Self {
            built: built(resources)?,
            state: Arc::new(Mutex::new(json!({ "status": "idle", "automatic": false }))),
            tell: Arc::new(tell),
        })
    }

    pub fn state(&self) -> Value {
        self.state
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone()
    }

    fn become_(&self, mut state: Value) {
        state["automatic"] = json!(false);
        *self.state.lock().unwrap_or_else(|held| held.into_inner()) = state.clone();
        (self.tell)(state);
    }

    pub fn check(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
            if matches!(
                state["status"].as_str(),
                Some("checking" | "downloading" | "downloaded" | "installing")
            ) {
                return;
            }
            state["status"] = json!("checking");
        }
        self.become_(json!({ "status": "checking" }));
        let this = self.clone();
        thread::spawn(move || {
            let ended = match newer(&this.built) {
                Ok(0) => json!({ "status": "idle" }),
                Ok(commits) => {
                    let version = format!("main +{commits}");
                    this.become_(json!({ "status": "downloading", "version": version }));
                    match this.build() {
                        Ok(()) => {
                            json!({ "status": "downloaded", "version": version, "installMode": "restart" })
                        }
                        Err(why) => json!({ "status": "error", "message": why, "retryable": true }),
                    }
                }
                Err(why) => json!({ "status": "error", "message": why, "retryable": true }),
            };
            this.become_(ended);
        });
    }

    fn build(&self) -> Result<(), String> {
        let mut building = in_checkout(
            &self.built.checkout,
            "exec node scripts/local-release.mjs build --rust 2>&1",
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
        let mut said = Vec::new();
        if let Some(output) = building.stdout.take() {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                eprintln!("update: {line}");
                said.push(line);
            }
        }
        let built = building.wait().map_err(|error| error.to_string())?;
        if built.success() {
            Ok(())
        } else {
            Err(failure(&said.join("\n")))
        }
    }

    /// Hands over to a process that outlives this app: it waits for the app to be gone, swaps the new one in and opens
    /// it. A swap that fails opens the app that is there. True when the app should now quit.
    pub fn install(&self, app: &Path) -> Result<bool, String> {
        if self.state()["status"] != "downloaded" {
            return Ok(false);
        }
        let mut handed = in_checkout(
            &self.built.checkout,
            "while kill -0 \"$OMB_UPDATING\" 2>/dev/null; do sleep 0.3; done; sleep 1; node scripts/local-release.mjs install --rust; exec /usr/bin/open \"$OMB_UPDATED\"",
        );
        handed
            .env("OMB_UPDATING", std::process::id().to_string())
            .env("OMB_UPDATED", app)
            .process_group(0)
            .spawn()
            .map_err(|error| error.to_string())?;
        self.become_(json!({ "status": "installing" }));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, process::Command};

    use serde_json::json;

    use super::{built, failure, newer};

    fn git(at: &Path, args: &[&str]) -> String {
        let ran = Command::new("/usr/bin/git")
            .current_dir(at)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8(ran.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn counts_what_main_has_that_this_build_lacks() {
        let root = std::env::temp_dir().join(format!("omb-shell-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (origin, checkout) = (root.join("origin"), root.join("checkout"));
        std::fs::create_dir_all(origin.join("scripts")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("scripts/local-release.mjs"), "").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "a"]);
        git(&root, &["clone", "-q", "origin", "checkout"]);
        let commit = git(&checkout, &["rev-parse", "HEAD"]);
        let told = json!({ "checkout": checkout, "commit": commit });
        std::fs::write(root.join("build.json"), told.to_string()).unwrap();
        let app = built(&root).unwrap();
        assert_eq!(newer(&app), Ok(0));
        for more in ["b", "c"] {
            git(&origin, &["commit", "-q", "--allow-empty", "-m", more]);
        }
        assert_eq!(newer(&app), Ok(2));
        std::fs::remove_dir_all(&origin).unwrap();
        assert!(newer(&app).is_err());

        std::fs::write(
            root.join("build.json"),
            r#"{"checkout":"/gone","commit":"a"}"#,
        )
        .unwrap();
        assert!(built(&root).is_none());
    }

    #[test]
    fn says_why_a_build_failed() {
        let said = "step one\n{\n  \"error\": \"This checkout is on 'x', not main.\"\n}\n";
        assert_eq!(failure(said), "This checkout is on 'x', not main.");
        assert_eq!(
            failure("a\nzsh: command not found: node\n\n"),
            "zsh: command not found: node"
        );
        assert_eq!(failure(""), "The update failed.");
    }
}
