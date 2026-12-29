use std::{
    path::{Path, PathBuf},
    process::Command,
};

use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use tao::{platform::macos::WindowExtMacOS, window::Window};

use crate::{
    account::Account, bundle, computer, desktop::Desktop, links, microphone, notifications,
    notifications::Notifications, phone_link::PhoneLink, point, speech::Speech, talk,
};

const CONFIRM_LIMIT: usize = 4096;
const OK: &str = "OK";
const CANCEL: &str = "Cancel";

#[derive(Deserialize)]
pub struct Call {
    id: u64,
    name: String,
    args: Vec<Value>,
}

impl Call {
    pub fn parse(body: &str) -> Option<Self> {
        serde_json::from_str(body).ok()
    }

    /// The key this call asks to save, with its name and options; None for any other call.
    pub fn saves_key(&self) -> Option<(&str, &str, &Value)> {
        const NO_OPTIONS: Value = Value::Null;
        if self.name != "setCredential" {
            return None;
        }
        let text = |index: usize| self.args.get(index).and_then(Value::as_str);
        Some((
            text(0).unwrap_or_default(),
            text(1)?,
            self.args.get(2).unwrap_or(&NO_OPTIONS),
        ))
    }

    /// What the page is told a key save came to. A failure reads as the desktop app's does over its own channel, which
    /// the page tells a refused key from by its text.
    pub fn key_saved(&self, saved: Result<Value, (&str, String)>) -> String {
        let (ok, value) = match saved {
            Ok(status) => (true, status),
            Err((name, message)) => (
                false,
                json!(format!(
                    "Error invoking remote method 'credential:set': {name}: {message}"
                )),
            ),
        };
        format!("__ombShellAnswer({}, {ok}, {value})", self.id)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Has the app answer this call, off the main thread. What needs a dialog asks for it first, on this one.
    pub fn asks_desktop(
        &self,
        desktop: &Desktop,
        window: &Window,
        tell: impl Fn(String) + Send + 'static,
    ) {
        let (id, name, args) = (self.id, self.name.clone(), self.args.clone());
        let picked = match name.as_str() {
            "pickSkillFolder" => FileDialog::new().set_parent(window).pick_folder(),
            "exportDiagnostics" => FileDialog::new()
                .set_file_name("openmybot-diagnostics.txt")
                .set_parent(window)
                .save_file(),
            _ => None,
        };
        let desktop = desktop.clone();
        std::thread::spawn(move || {
            let answer = match (name.as_str(), picked) {
                ("pickSkillFolder", Some(folder)) => desktop.read_skill_folder(&folder),
                ("exportDiagnostics", Some(file)) => desktop.write_report(&file),
                ("pickSkillFolder" | "exportDiagnostics", None) => Ok(Value::Null),
                _ => desktop
                    .answer(&name, &args)
                    .unwrap_or_else(|| Err(not_available(&name))),
            };
            let (ok, value) = answer.map_or_else(|why| (false, json!(why)), |value| (true, value));
            tell(format!("__ombShellAnswer({id}, {ok}, {value})"));
        });
    }

    pub fn answered(&self, value: &Value) -> String {
        format!("__ombShellAnswer({}, true, {value})", self.id)
    }

    /// Has the phone link, or the sign-in it uses, answer this call; false when the call is not about phones.
    pub fn asks_phone_link(
        &self,
        (phone_link, account): (&PhoneLink, &Account),
        tell: impl Fn(String) + Send + 'static,
    ) -> bool {
        let id = self.id;
        let answer = Box::new(move |answer: Result<Value, String>| {
            let (ok, value) = match answer {
                Ok(state) => (true, state),
                Err(why) => (false, json!(why)),
            };
            tell(format!("__ombShellAnswer({id}, {ok}, {value})"));
        });
        match (self.name.as_str(), self.args.split_first()) {
            ("companion", _) => phone_link.ask(Value::Array(self.args.clone()), answer),
            ("companionAccount", Some((name, args))) => {
                account.ask(name.as_str().unwrap_or_default(), args, answer);
            }
            _ => return false,
        }
        true
    }

    /// Starts what this call asks for that goes on after its answer: dictation, or macOS's question about the
    /// microphone. False for any other call.
    pub fn starts_listening(
        &self,
        speech: Option<&Speech>,
        tell: impl Fn(String) + Clone + Send + 'static,
    ) -> bool {
        let id = self.id;
        match (self.name.as_str(), speech) {
            ("speechStart", Some(speech)) => {
                let options = self.args.first().unwrap_or(&Value::Null);
                let heard = tell.clone();
                speech.start(options, move |said| heard(said.script()));
                tell(format!("__ombShellAnswer({id}, true, null)"));
            }
            ("permRequestMic", _) => microphone::request(move |granted| {
                tell(format!("__ombShellAnswer({id}, true, {granted})"))
            }),
            _ => return false,
        }
        true
    }

    /// Has the system's notification center answer this call; false when the call is not about notifications.
    pub fn asks_notifications(
        &self,
        notifications: &Notifications,
        answered: impl Fn(String) + Clone + 'static,
    ) -> bool {
        let id = self.id;
        let answer = move |value: Value| answered(format!("__ombShellAnswer({id}, true, {value})"));
        let note = self.args.first().unwrap_or(&Value::Null);
        match self.name.as_str() {
            "notify" => notifications.show(note, answer),
            "notificationTest" => notifications.test(note, answer),
            "notificationStatus" => notifications.status(answer),
            _ => return false,
        }
        true
    }

    /// None for a call the window itself has no answer to.
    pub fn answer(&self, window: &Window, speech: Option<&Speech>) -> Option<String> {
        let text = |index: usize| self.args.get(index).and_then(Value::as_str);
        let (ok, value) = match self.name.as_str() {
            "capabilities" => Ok(capabilities(speech.map(Speech::engine))),
            "confirm" => Ok(json!(
                text(0).is_some_and(|message| confirm(window, message))
            )),
            "unreadCount" => {
                window.set_badge_label(badge(self.args.first()));
                Ok(Value::Null)
            }
            "notificationSettings" => open(notifications::SETTINGS).map(|()| json!(true)),
            "pickFolder" => Ok(json!(pick_folder(window, text(0)))),
            "speechStop" => {
                if let Some(speech) = speech {
                    speech.stop();
                }
                Ok(Value::Null)
            }
            "speechFinish" => {
                if let Some(speech) = speech {
                    speech.finish();
                }
                Ok(Value::Null)
            }
            "permStatus" => Ok(json!({ "mic": microphone::status(), "pageMic": "allowed" })),
            "openExternal" => open_external(text(0).unwrap_or_default()).map(Value::Bool),
            "permOpenSettings" => {
                open(&privacy_pane(text(0).unwrap_or_default())).map(|()| Value::Null)
            }
            "setCredential" => Err(
                "Error invoking remote method 'credential:set': Error: Unsupported credential"
                    .to_owned(),
            ),
            _ => return None,
        }
        .map_or_else(|message| (false, json!(message)), |value| (true, value));
        Some(format!("__ombShellAnswer({}, {ok}, {value})", self.id))
    }

    pub fn refused(&self) -> String {
        self.failed(&not_available(&self.name))
    }

    pub fn failed(&self, why: &str) -> String {
        format!("__ombShellAnswer({}, false, {})", self.id, json!(why))
    }

    pub fn argument(&self, at: usize) -> &Value {
        self.args.get(at).unwrap_or(&Value::Null)
    }

    pub fn text(&self, at: usize) -> Option<&str> {
        self.argument(at).as_str()
    }
}

fn not_available(name: &str) -> String {
    format!("{name} is not available in this shell")
}

/// The page's side of the bridge. `as_app`: what the page is told of the app this shell runs as, which macOS gives
/// notifications and a microphone; None outside one.
pub fn script(
    origin: &str,
    as_app: Option<&Value>,
    dictates: bool,
    phones: bool,
    page_settings: Option<&Value>,
) -> String {
    let transcript = include_str!("../../../electron/speech-transcript.mjs");
    include_str!("bridge.js")
        .replace("__ORIGIN__", origin)
        .replace("__NOTIFICATIONS__", &as_app.is_some().to_string())
        .replace("__DESKTOP__", &as_app.unwrap_or(&Value::Null).to_string())
        .replace(
            "__PAGE_SETTINGS__",
            &page_settings.unwrap_or(&Value::Null).to_string(),
        )
        .replace("__TALK__", &talk::script())
        .replace("__POINT__", &point::script())
        .replace("__DICTATES__", &dictates.to_string())
        .replace("__PHONES__", &phones.to_string())
        .replace(
            "__SPEECH_TRANSCRIPT__",
            &transcript.replace("export function", "function"),
        )
}

/// The desktop app's modules as one script a page can run: their code without what ties a file to other files.
pub fn page_code(modules: &[&str]) -> String {
    modules
        .iter()
        .flat_map(|module| module.lines())
        .filter(|line| !line.starts_with("import "))
        .map(|line| format!("{}\n", line.strip_prefix("export ").unwrap_or(line)))
        .collect()
}

pub fn notification_opened((bot, thread): &(String, String)) -> String {
    tell("notification", &json!({ "botId": bot, "threadId": thread }))
}

/// The page hears `told`, now or once it listens for `event`.
pub fn tell(event: &str, told: &Value) -> String {
    format!("window.__ombShellTell?.({}, {told})", json!(event))
}

fn badge(count: Option<&Value>) -> Option<String> {
    count
        .and_then(Value::as_u64)
        .filter(|count| *count > 0)
        .map(|count| count.to_string())
}

fn capabilities(engine: Option<&str>) -> Value {
    let computer = std::env::var_os("HOME").map(|home| computer::grant(Path::new(&home)));
    let has_computer = computer.is_some_and(|told| told["connection"]["mode"] == "standalone");
    let off = |reason: &str| json!({ "available": false, "reasonCode": reason });
    let dictation = if let Some(engine) = engine {
        json!({ "available": true, "engine": engine, "onDevice": true })
    } else {
        let mut dictation = off("unsupported-platform");
        dictation["engine"] = json!("none");
        dictation["onDevice"] = json!(false);
        dictation
    };
    let mut screen_preview = off("unsupported-platform");
    screen_preview["interaction"] = json!("none");
    let mut local_computer = off("unsupported-platform");
    local_computer["support"] = json!("unsupported");
    local_computer["enabled"] = json!(false);
    local_computer["status"] = json!("unavailable");
    if has_computer {
        local_computer = json!({ "available": true, "support": "supported", "enabled": true, "status": "ready" });
    }
    json!({
        "host": {
            "platform": "darwin",
            "homeDir": std::env::var("HOME").ok(),
            "label": "macOS",
            "session": "unknown",
            "packaged": bundle::resources().is_some(),
        },
        "windowChrome": "native",
        "screenPreview": screen_preview,
        "dictation": dictation,
        "localComputer": local_computer,
    })
}

pub fn confirm(window: &Window, message: &str) -> bool {
    if message.trim().is_empty() || message.len() > CONFIRM_LIMIT {
        return false;
    }
    let chosen = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title(message)
        .set_buttons(MessageButtons::OkCancelCustom(CANCEL.into(), OK.into()))
        .set_parent(window)
        .show();
    matches!(chosen, MessageDialogResult::Custom(label) if label == OK)
}

fn pick_folder(window: &Window, current: Option<&str>) -> Option<PathBuf> {
    let dialog = FileDialog::new()
        .set_title("Working folder")
        .set_can_create_directories(true)
        .set_parent(window);
    match current.filter(|path| !path.is_empty()) {
        Some(path) => dialog.set_directory(path),
        None => dialog,
    }
    .pick_folder()
}

fn open_external(raw: &str) -> Result<bool, String> {
    let url = links::external_web_url(raw).ok_or("Only web links can be opened")?;
    open(&url).map(|()| true)
}

fn privacy_pane(pane: &str) -> String {
    let anchor = match pane {
        "mic" => "Privacy_Microphone",
        "screen" => "Privacy_ScreenCapture",
        "speech" => "Privacy_SpeechRecognition",
        "accessibility" => "Privacy_Accessibility",
        _ => "Privacy",
    };
    format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")
}

pub fn open(target: &str) -> Result<(), String> {
    Command::new("/usr/bin/open")
        .arg(target)
        .spawn()
        .map(drop)
        .map_err(|error| format!("could not open {target}: {error}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Call, badge, capabilities, open_external, privacy_pane, script};

    #[test]
    fn reads_a_call_and_nothing_else() {
        let call = Call::parse(r#"{"id":7,"name":"confirm","args":["Delete?"]}"#).unwrap();
        assert_eq!(
            (call.id, call.name.as_str(), call.args.len()),
            (7, "confirm", 1)
        );
        for body in [
            "",
            "{}",
            r#"{"id":"7","name":"confirm","args":[]}"#,
            r#"{"id":7,"name":"confirm"}"#,
            r#"{"at":1}"#,
        ] {
            assert!(Call::parse(body).is_none(), "{body}");
        }
    }

    #[test]
    fn the_page_may_notify_whatever_the_web_view_says() {
        let as_app = json!({ "version": "1" });
        let ran = std::process::Command::new("node")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/notifications.mjs"
            ))
            .arg(script(
                "http://127.0.0.1:8799",
                Some(&as_app),
                false,
                false,
                None,
            ))
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }

    #[test]
    fn the_dock_shows_a_count_above_zero_only() {
        assert_eq!(badge(Some(&json!(3))), Some("3".to_owned()));
        for none in [json!(0), json!(-1), json!("3"), json!(null)] {
            assert_eq!(badge(Some(&none)), None, "{none}");
        }
        assert_eq!(badge(None), None);
    }

    #[test]
    fn refuses_what_is_not_a_web_link() {
        for raw in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "x-apple.systempreferences:x",
            "",
            "-a Calculator",
        ] {
            assert_eq!(
                open_external(raw),
                Err("Only web links can be opened".to_owned()),
                "{raw}"
            );
        }
    }

    #[test]
    fn any_pane_name_stays_inside_privacy_settings() {
        assert_eq!(
            privacy_pane("mic"),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        );
        for pane in ["", "__proto__", "mic&x=1", "../General"] {
            assert_eq!(
                privacy_pane(pane),
                "x-apple.systempreferences:com.apple.preference.security?Privacy"
            );
        }
    }

    #[test]
    fn says_what_this_shell_cannot_do() {
        let told = capabilities(None);
        assert_eq!(told["windowChrome"], "native");
        for part in ["screenPreview", "dictation"] {
            assert_eq!(told[part]["available"], false, "{part}");
        }
        let dictation = &capabilities(Some("tinyasr"))["dictation"];
        assert_eq!(dictation["available"], true);
        assert_eq!(dictation["engine"], "tinyasr");
    }

    #[test]
    fn the_page_script_names_only_the_servers_origin() {
        assert!(
            script("http://127.0.0.1:8799", Some(&json!({})), true, true, None)
                .contains(r#"location.origin !== "http://127.0.0.1:8799""#)
        );
    }
}
