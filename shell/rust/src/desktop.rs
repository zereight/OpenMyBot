use std::{
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use serde_json::{Value, json};

use crate::{
    approvals::Approvals, awake::Awake, bundle, folders, login_item, prefs::Prefs, server::Server,
};

/// What the page asks of the app it runs in, beyond its window: each call is answered off the main thread.
#[derive(Clone)]
pub struct Desktop {
    pub approvals: Arc<Approvals>,
    pub awake: Awake,
    pub prefs: Prefs,
    pub server: Server,
    pub node: PathBuf,
    /// The desktop app's own scripts this shell runs with that Node, one run per call.
    pub tools: PathBuf,
    pub user_data: PathBuf,
    pub logs: PathBuf,
}

const READ_SKILL_FOLDER: &str = r#"
const { readChosenSkillFolder } = await import(`${process.argv[1]}/skill-folder-import.mjs`);
const read = await readChosenSkillFolder(process.argv[2]).catch(() => ({ error: "unreadable" }));
process.stdout.write(JSON.stringify(read));
"#;

const REPORT: &str = r#"
const [, tools, log, origin, version] = process.argv;
const { buildDiagnosticsReport, readSafeLogTail } = await import(`${tools}/diagnostics.mjs`);
const ask = (path, read) => fetch(origin + path, { signal: AbortSignal.timeout(3000) }).then((answer) => (answer.ok ? read(answer) : null)).catch(() => null);
const performance = await ask("/api/diagnostics/performance", (answer) => answer.json());
process.stdout.write(buildDiagnosticsReport({
  appInfo: { version, platform: process.platform, arch: process.arch, node: process.versions.node, packaged: true },
  configSummary: (await ask("/api/config", (answer) => answer.json())) ?? {},
  performance: typeof performance === "string" ? performance : performance?.text,
  logTail: readSafeLogTail(log)?.tail ?? "",
}));
"#;

impl Desktop {
    /// None when the call is not one of these.
    pub fn answer(&self, name: &str, args: &[Value]) -> Option<Result<Value, String>> {
        let arg = |at: usize| args.get(at).unwrap_or(&Value::Null);
        let done = |kept: std::io::Result<()>| {
            kept.map(|()| Value::Null)
                .map_err(|error| error.to_string())
        };
        Some(match name {
            "setApprovalMode" => self.approvals.set(arg(0), arg(1), arg(2)),
            "revealInFolder" => Ok(folders::reveal(arg(0))),
            "openFolder" => Ok(folders::open_folder(arg(0))),
            "openLogsFolder" => Ok(folders::open_logs(&self.logs)),
            "openHtmlInBrowser" => {
                folders::open_html(arg(0), arg(1), &self.user_data.join("open-html"))
            }
            "copyText" => Ok(json!(folders::copy(arg(0)))),
            "openInstallTerminal" => Ok(json!(folders::open_terminal(arg(0)))),
            "openAtLogin" => Ok(json!({ "available": true, "on": login_item::is_on() })),
            "setOpenAtLogin" => login_item::turn(arg(0) == true).and_then(|()| {
                // The login item is the person's own from here on, so the always-on home leaves it alone.
                if self.awake.added_login() {
                    self.awake.keep_always_on(true, false)?;
                }
                Ok(json!({ "available": true, "on": login_item::is_on() }))
            }),
            "alwaysOnHome" => Ok(self.awake.home_told(login_item::is_on())),
            "setAlwaysOnHome" => self.always_on(arg(0) == true),
            "routineWake" => Ok(self.awake.routines_told()),
            "setRoutineWake" => self.awake.keep_for_routines(arg(0) == true),
            "savedKeysUnreadable" => Ok(json!(self.server.saved_keys_unreadable())),
            "chooseUsageData" => done(self.prefs.choose_usage_data(arg(0) == true)),
            "chooseLanguage" => self
                .prefs
                .choose_language(arg(0).as_str().unwrap_or("?"))
                .map(Value::Bool)
                .map_err(|error| error.to_string()),
            "notices" => Ok(self.prefs.notices()),
            "noticeSeen" => done(self.prefs.notice_seen(arg(0).as_str().unwrap_or_default())),
            _ => return None,
        })
    }

    fn always_on(&self, on: bool) -> Result<Value, String> {
        let had = login_item::is_on();
        if on {
            login_item::turn(true)?;
            self.awake
                .keep_always_on(true, !had || self.awake.added_login())?;
        } else {
            if self.awake.added_login() {
                login_item::turn(false)?;
            }
            self.awake.keep_always_on(false, false)?;
        }
        Ok(self.awake.home_told(login_item::is_on()))
    }

    fn run(&self, script: &str, args: &[&Path]) -> Result<Vec<u8>, String> {
        let ran = Command::new(&self.node)
            .args(["--input-type=module", "-e", script])
            .arg(&self.tools)
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        if ran.status.success() {
            return Ok(ran.stdout);
        }
        eprintln!("omb-shell: {}", String::from_utf8_lossy(&ran.stderr));
        Err("That could not be read.".to_owned())
    }

    /// The skill in a folder the person picked, within the limits a skill has.
    pub fn read_skill_folder(&self, folder: &Path) -> Result<Value, String> {
        self.run(READ_SKILL_FOLDER, &[folder])
            .and_then(|read| serde_json::from_slice(&read).map_err(|error| error.to_string()))
    }

    /// Writes what a bug report needs, with secrets taken out, where the person chose.
    pub fn write_report(&self, to: &Path) -> Result<Value, String> {
        let version = bundle::version().unwrap_or_default();
        let origin = self.server.origin();
        let log = self.logs.join("server.log");
        let report = self.run(REPORT, &[&log, Path::new(&origin), Path::new(&version)])?;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(to)
            .and_then(|mut file| std::io::Write::write_all(&mut file, &report))
            .map_err(|error| format!("The report could not be saved: {error}"))?;
        Ok(json!(to))
    }
}

/// Opens this app again once this process is gone.
pub fn open_again(app: &Path) -> std::io::Result<()> {
    Command::new("/bin/sh")
        .args([
            "-c",
            "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$2\"",
            "sh",
        ])
        .arg(std::process::id().to_string())
        .arg(app)
        .stdin(Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{READ_SKILL_FOLDER, REPORT};

    const TOOLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../electron");

    fn run(script: &str, args: &[&str]) -> String {
        let ran = Command::new("node")
            .args(["--input-type=module", "-e", script, TOOLS])
            .args(args)
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8(ran.stdout).unwrap()
    }

    #[test]
    fn the_desktop_apps_scripts_answer_as_they_are_run() {
        let folder = std::env::temp_dir().join(format!("omb-shell-skill-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        let path = folder.to_str().unwrap();
        assert_eq!(run(READ_SKILL_FOLDER, &[path]), r#"{"error":"missing"}"#);
        std::fs::write(folder.join("SKILL.md"), "# a").unwrap();
        assert!(run(READ_SKILL_FOLDER, &[path]).contains(r#""path":"SKILL.md","base64":"IyBh""#));

        let log = folder.join("server.log");
        std::fs::write(
            &log,
            "a line\nOPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwxyz123456\n",
        )
        .unwrap();
        let report = run(
            REPORT,
            &[log.to_str().unwrap(), "http://127.0.0.1:1", "1.2.3"],
        );
        assert!(report.contains("version=1.2.3") && report.contains("a line"));
        assert!(!report.contains("abcdefghijklmnop"), "{report}");
    }
}
