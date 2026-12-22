use std::{
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use serde_json::{Value, json};

use crate::{
    approvals::Approvals, awake::Awake, bundle, folders, login_item, page_settings, prefs::Prefs,
    server::Server, updater::Updater,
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
    pub updater: Option<Updater>,
    pub user_data: PathBuf,
    pub logs: PathBuf,
}

const READ_SKILL_FOLDER: &str = r#"
const { readChosenSkillFolder } = await import(`${process.argv[1]}/skill-folder-import.mjs`);
const read = await readChosenSkillFolder(process.argv[2]).catch(() => ({ error: "unreadable" }));
process.stdout.write(JSON.stringify(read));
"#;

const PHONE: &str = r#"
const [, tools, op, serial, payload, resourcesPath] = process.argv;
const { createAndroidDeviceController } = await import(`${tools}/android-device.mjs`);
const phone = createAndroidDeviceController({ resourcesPath });
const answer = await (op === "status" ? phone.status({ fresh: true }) : op === "frame" ? phone.frame(serial) : phone.input(serial, JSON.parse(payload)))
  .then((value) => ({ value: value ?? null }), (error) => ({ error: error.message }));
process.stdout.write(JSON.stringify(answer));
"#;

const LAUNCHERS: &str = r#"
const [, tools, op, given, userData, hostBundleId] = process.argv;
const [{ createAppInstaller }, path, fs, { execFile }, { homedir }] = await Promise.all([import(`${tools}/app-install/installer.mjs`),
  import("node:path"), import("node:fs/promises"), import("node:child_process"), import("node:os")]);
const input = JSON.parse(given), id = typeof input === "string" ? input : "";
const installer = createAppInstaller({
  platform: "darwin", path: path.default, home: homedir(), userData, desktop: path.join(homedir(), "Desktop"), executable: process.execPath, hostBundleId, enabled: true, fs: fs.default,
  run: (file, args) => new Promise((resolve) => { execFile(file, args, { timeout: 20_000 }, (error, stdout) => resolve({ code: error ? 1 : 0, stdout: String(stdout ?? "") })); }),
});
const ids = Array.isArray(input) && input.length <= 10_000 && input.every((one) => typeof one === "string") ? input : [];
const answer = await ({
  install: () => installer.installApp({ id: String(input?.id ?? ""), name: String(input?.name ?? "").slice(0, 512), iconPng: input?.iconPng ? new Uint8Array(Buffer.from(input.iconPng, "base64")) : undefined, desktopShortcut: input?.desktopShortcut === true }),
  uninstall: () => installer.uninstallApp(id),
  addToDesktop: () => installer.addToDesktop(id),
  removeFromDesktop: () => installer.removeFromDesktop(id),
  list: async () => ({ available: installer.available(), apps: await installer.installedApps() }),
  cleanup: () => installer.cleanup(ids),
})[op]();
process.stdout.write(JSON.stringify(answer ?? null));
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
    /// What the shell's own small windows say, in the person's language. None where the app was packaged without it.
    pub fn words(&self) -> Option<Value> {
        let texts: Value =
            serde_json::from_slice(&std::fs::read(self.tools.join("texts.json")).ok()?).ok()?;
        let language = self.prefs.language().unwrap_or_else(bundle::locale);
        Some(in_language(&texts, &language).clone())
    }

    /// What the page needs to talk to MausBot from anywhere: the box's words and the conversation asks go to.
    pub fn talk(&self, data_dir: &Path, words: &Value, key: &Value) -> Value {
        let data_dir = data_dir.to_string_lossy();
        json!({
            "texts": words, "labels": { "reply": "MausBot", "error": "" },
            "quickAsks": self.prefs.quick_asks(&data_dir), "dataDir": data_dir, "release": key["release"],
        })
    }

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
            "cookieSources" => Ok(self.server.bots_browser.sources()),
            "cookieOffer" => self.server.bots_browser.offer(arg(0)),
            "cookieImport" => self.server.bots_browser.import(arg(0)),
            "phoneStatus" => self.phone("status", arg(0), arg(1)),
            "phoneFrame" => self.phone("frame", arg(0), arg(1)),
            "phoneInput" => self.phone("input", arg(0), arg(1)),
            "installApp" => self.launchers("install", arg(0)),
            "appLaunchers" => match arg(0).as_str() {
                Some(
                    op @ ("uninstall" | "addToDesktop" | "removeFromDesktop" | "list" | "cleanup"),
                ) => self.launchers(op, arg(1)),
                _ => return None,
            },
            "pageSettingsBrought" => done(page_settings::brought(&self.user_data)),
            "updateState" => Ok(self.updater.as_ref().map_or(Value::Null, Updater::state)),
            "checkForUpdate" => {
                if let Some(updater) = &self.updater {
                    updater.check();
                }
                Ok(Value::Null)
            }
            "keepQuickAsks" => done(
                self.prefs
                    .keep_quick_asks(arg(0).as_str().unwrap_or_default(), arg(1)),
            ),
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

    fn phone(&self, op: &str, serial: &Value, payload: &Value) -> Result<Value, String> {
        let resources = self.tools.parent().unwrap_or(&self.tools);
        let (serial, payload) = (serial.as_str().unwrap_or_default(), payload.to_string());
        let told = self.run(
            PHONE,
            &[
                Path::new(op),
                Path::new(serial),
                Path::new(&payload),
                resources,
            ],
        )?;
        let told: Value = serde_json::from_slice(&told).map_err(|error| error.to_string())?;
        match told["error"].as_str() {
            Some(why) => Err(why.to_owned()),
            None => Ok(told["value"].clone()),
        }
    }

    /// Saved apps as launchers in the Applications folder, which open this app.
    fn launchers(&self, op: &str, given: &Value) -> Result<Value, String> {
        let given = given.to_string();
        let told = self.run(
            LAUNCHERS,
            &[
                Path::new(op),
                Path::new(&given),
                &self.user_data,
                Path::new(bundle::ID),
            ],
        )?;
        serde_json::from_slice(&told).map_err(|error| error.to_string())
    }

    fn run(&self, script: &str, args: &[&Path]) -> Result<Vec<u8>, String> {
        let ran = Command::new(&self.node)
            .args(["--input-type=module", "-e", script])
            .arg(&self.tools)
            .args(args)
            .env_clear()
            .envs(
                ["HOME", "TMPDIR", "PATH"]
                    .map(|name| (name, std::env::var_os(name).unwrap_or_default())),
            )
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

/// The pack for a language, or for what it is a kind of ("pt-BR", then "pt"), else English.
fn in_language<'a>(texts: &'a Value, language: &str) -> &'a Value {
    let mut named = language.to_ascii_lowercase();
    loop {
        if let Some(pack) = texts.get(&named) {
            return pack;
        }
        match named.rfind('-') {
            Some(cut) => named.truncate(cut),
            None => return &texts["en"],
        }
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

    use serde_json::json;

    use super::{READ_SKILL_FOLDER, REPORT, in_language};

    #[test]
    fn finds_the_nearest_language() {
        let texts = json!({ "en": 1, "ko": 2, "pt-br": 3 });
        for (asked, pack) in [("ko-KR", 2), ("pt-BR", 3), ("pt", 1), ("xx", 1), ("", 1)] {
            assert_eq!(in_language(&texts, asked), &json!(pack), "{asked}");
        }
    }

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
