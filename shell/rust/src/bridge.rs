use std::{path::PathBuf, process::Command};

use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use serde::Deserialize;
use serde_json::{Value, json};
use tao::{platform::macos::WindowExtMacOS, window::Window};

use crate::{links, notifications, notifications::Notifications};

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

    pub fn answer(&self, window: &Window) -> String {
        let text = |index: usize| self.args.get(index).and_then(Value::as_str);
        let (ok, value) = match self.name.as_str() {
            "capabilities" => Ok(capabilities()),
            "confirm" => Ok(json!(
                text(0).is_some_and(|message| confirm(window, message))
            )),
            "unreadCount" => {
                window.set_badge_label(badge(self.args.first()));
                Ok(Value::Null)
            }
            "notificationSettings" => open(notifications::SETTINGS).map(|()| json!(true)),
            "pickFolder" => Ok(json!(pick_folder(window, text(0)))),
            "openExternal" => open_external(text(0).unwrap_or_default()).map(Value::Bool),
            "permOpenSettings" => {
                open(&privacy_pane(text(0).unwrap_or_default())).map(|()| Value::Null)
            }
            "setCredential" => Err(
                "Error invoking remote method 'credential:set': Error: Unsupported credential"
                    .to_owned(),
            ),
            other => Err(format!("{other} is not available in this shell")),
        }
        .map_or_else(|message| (false, json!(message)), |value| (true, value));
        format!("__ombShellAnswer({}, {ok}, {value})", self.id)
    }
}

pub fn script(origin: &str, notifies: bool) -> String {
    include_str!("bridge.js")
        .replace("__ORIGIN__", origin)
        .replace("__NOTIFICATIONS__", if notifies { "true" } else { "false" })
}

pub fn notification_opened((bot, thread): &(String, String)) -> String {
    let target = json!({ "botId": bot, "threadId": thread });
    format!("window.__ombShellNotificationOpened?.({target})")
}

fn badge(count: Option<&Value>) -> Option<String> {
    count
        .and_then(Value::as_u64)
        .filter(|count| *count > 0)
        .map(|count| count.to_string())
}

fn capabilities() -> Value {
    let off = |reason: &str| json!({ "available": false, "reasonCode": reason });
    let mut dictation = off("unsupported-platform");
    dictation["engine"] = json!("none");
    dictation["onDevice"] = json!(false);
    let mut screen_preview = off("unsupported-platform");
    screen_preview["interaction"] = json!("none");
    let mut local_computer = off("unsupported-platform");
    local_computer["support"] = json!("unsupported");
    local_computer["enabled"] = json!(false);
    local_computer["status"] = json!("unavailable");
    json!({
        "host": {
            "platform": "darwin",
            "homeDir": std::env::var("HOME").ok(),
            "label": "macOS",
            "session": "unknown",
            "packaged": false,
        },
        "windowChrome": "native",
        "screenPreview": screen_preview,
        "dictation": dictation,
        "localComputer": local_computer,
    })
}

fn confirm(window: &Window, message: &str) -> bool {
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
        let told = capabilities();
        assert_eq!(told["windowChrome"], "native");
        for part in ["screenPreview", "dictation", "localComputer"] {
            assert_eq!(told[part]["available"], false, "{part}");
        }
    }

    #[test]
    fn the_page_script_names_only_the_servers_origin() {
        assert!(
            script("http://127.0.0.1:8799", true)
                .contains(r#"location.origin !== "http://127.0.0.1:8799""#)
        );
    }
}
