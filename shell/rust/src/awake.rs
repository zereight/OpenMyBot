use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const LOOK_EVERY: Duration = Duration::from_secs(60);

/// Keeps the computer from sleeping while it is on power, for as long as this process runs: always with "Use this
/// computer as an always-on home" on, and else while a routine is due or running, unless the person turned that off.
/// Both choices are kept where the desktop app keeps them.
#[derive(Clone)]
pub struct Awake {
    user_data: PathBuf,
    server: String,
    held: Arc<Mutex<Option<Child>>>,
}

fn saved(file: &Path) -> Value {
    fs::read(file)
        .ok()
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

fn save(file: &Path, value: &Value) -> io::Result<()> {
    let temporary = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, value.to_string())?;
    fs::rename(&temporary, file)
}

fn on_battery() -> bool {
    Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
        .is_ok_and(|told| String::from_utf8_lossy(&told.stdout).contains("'Battery Power'"))
}

impl Awake {
    pub fn start(user_data: &Path, server: String) -> Self {
        let this = Self {
            user_data: user_data.to_owned(),
            server,
            held: Arc::default(),
        };
        let own = this.clone();
        thread::spawn(move || {
            loop {
                own.look(&own.routines());
                thread::sleep(LOOK_EVERY);
            }
        });
        this
    }

    fn home_file(&self) -> PathBuf {
        self.user_data.join("always-on-home.json")
    }

    fn routines_file(&self) -> PathBuf {
        self.user_data.join("routine-wake.json")
    }

    fn always_on(&self) -> bool {
        let saved = saved(&self.home_file());
        saved["v"] == 1 && saved["on"] == true
    }

    fn for_routines(&self) -> bool {
        saved(&self.routines_file())["keepAwake"] != false
    }

    /// Whether a routine is due or running, as the server says it.
    fn routines(&self) -> Value {
        ureq::get(&format!("{}/api/routines/wake", self.server))
            .timeout(Duration::from_secs(5))
            .call()
            .ok()
            .and_then(|answer| answer.into_string().ok())
            .and_then(|body| serde_json::from_str(&body).ok())
            .unwrap_or_default()
    }

    fn look(&self, routines: &Value) {
        let wanted = self.always_on() || (self.for_routines() && routines["hold"] == true);
        let mut held = self.held.lock().unwrap_or_else(|held| held.into_inner());
        if wanted && held.is_none() {
            *held = Command::new("/usr/bin/caffeinate")
                .args(["-s", "-w", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .spawn()
                .ok();
        } else if !wanted && let Some(mut holding) = held.take() {
            let _ = holding.kill();
            let _ = holding.wait();
        }
    }

    pub fn routines_told(&self) -> Value {
        let (keep_awake, battery, routines) = (self.for_routines(), on_battery(), self.routines());
        self.look(&routines);
        let holds = keep_awake && !battery && routines["hold"] == true;
        let reason = if !keep_awake {
            "off"
        } else if battery {
            "battery"
        } else if !holds {
            "idle"
        } else if routines["reason"] == "running" {
            "running"
        } else {
            "due"
        };
        json!({
            "keepAwake": keep_awake, "hold": holds, "reason": reason, "onBattery": battery,
            "at": if holds { routines["at"].clone() } else { Value::Null },
        })
    }

    pub fn keep_for_routines(&self, on: bool) -> Result<Value, String> {
        save(&self.routines_file(), &json!({ "keepAwake": on }))
            .map_err(|error| error.to_string())?;
        Ok(self.routines_told())
    }

    /// `at_login`: whether this app opens at login; the switch counts on it and its own setting turns it on.
    pub fn home_told(&self, at_login: bool) -> Value {
        let on = self.always_on();
        let awake = match (on, on && on_battery()) {
            (false, _) => "off",
            (true, true) => "battery",
            (true, false) => "holding",
        };
        json!({
            "available": true, "on": on, "platform": "darwin",
            "openAtLogin": at_login, "awake": awake, "updates": "none",
        })
    }

    /// `added_login`: turning it on is what made the app open at login, so turning it off undoes that.
    pub fn keep_always_on(&self, on: bool, added_login: bool) -> Result<(), String> {
        save(
            &self.home_file(),
            &json!({ "v": 1, "on": on, "addedLogin": on && added_login }),
        )
        .map_err(|error| error.to_string())?;
        self.look(&self.routines());
        Ok(())
    }

    pub fn added_login(&self) -> bool {
        self.always_on() && saved(&self.home_file())["addedLogin"] == true
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Awake;

    #[test]
    fn holds_only_for_what_the_person_chose() {
        let folder = std::env::temp_dir().join(format!("omb-shell-awake-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let awake = Awake {
            user_data: folder.clone(),
            server: "http://127.0.0.1:1".to_owned(),
            held: Default::default(),
        };
        let holding = || awake.held.lock().unwrap().is_some();
        for (saved, on) in [
            (r#"{"v":1,"on":true,"addedLogin":true}"#, true),
            (r#"{"v":1,"on":false}"#, false),
            (r#"{"v":2,"on":true}"#, false),
            (r#"{"v":1,"on":"true"}"#, false),
            ("not json", false),
        ] {
            std::fs::write(folder.join("always-on-home.json"), saved).unwrap();
            awake.look(&json!({ "hold": false }));
            assert_eq!(holding(), on, "{saved}");
        }
        awake.look(&json!({ "hold": true }));
        assert!(holding(), "a routine is due");
        awake.keep_for_routines(false).unwrap();
        assert!(!holding());
        awake.look(&json!({ "hold": true }));
        assert!(!holding(), "turned off for routines");
        awake.keep_always_on(true, true).unwrap();
        assert!(holding() && awake.added_login());
        awake.keep_always_on(false, true).unwrap();
        assert!(!holding() && !awake.added_login());
    }
}
