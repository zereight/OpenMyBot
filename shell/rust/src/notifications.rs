use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use serde::Deserialize;
use serde_json::{Value, json};

const TEXT_LIMIT: usize = 1024;
const TEST: &str = "openmausbot:test";
pub const SETTINGS: &str = "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.openmausbot.rust-shell";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    silent: bool,
    #[serde(default)]
    bot_id: String,
    #[serde(default)]
    thread_id: String,
}

/// The bot and thread a banner was about, handed back when the person clicks it; None for a test banner.
pub type Clicked = Box<dyn Fn(Option<(String, String)>) + Send + Sync>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Clicks` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Clicked]
    struct Clicks;

    unsafe impl NSObjectProtocol for Clicks {}

    unsafe impl UNUserNotificationCenterDelegate for Clicks {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            present: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            present.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            let about = response
                .notification()
                .request()
                .content()
                .targetContentIdentifier()
                .and_then(|about| target(&about.to_string()));
            (self.ivars())(about);
            done.call(());
        }
    }
);

/// The system's notification center. Only an app has one: asking for it outside an app bundle ends the process.
pub struct Notifications {
    center: Retained<UNUserNotificationCenter>,
    _clicks: Retained<Clicks>,
}

impl Notifications {
    pub fn of_this_app(clicked: Clicked) -> Self {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let clicks = Clicks::alloc().set_ivars(clicked);
        let clicks: Retained<Clicks> = unsafe { msg_send![super(clicks), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*clicks)));
        Self {
            center,
            _clicks: clicks,
        }
    }

    pub fn status(&self, answer: impl Fn(Value) + 'static) {
        self.center
            .getNotificationSettingsWithCompletionHandler(&RcBlock::new(
                move |settings: std::ptr::NonNull<UNNotificationSettings>| {
                    answer(status(unsafe { settings.as_ref() }.authorizationStatus()));
                },
            ));
    }

    /// Answers whether the system took the banner; the first one is what makes macOS ask the person.
    pub fn show(&self, note: &Value, answer: impl Fn(Value) + Clone + 'static) {
        let Some(note) = shown(note) else {
            return answer(json!(false));
        };
        self.deliver(&note, move |outcome| answer(json!(outcome.is_ok())));
    }

    pub fn test(&self, note: &Value, answer: impl Fn(Value) + Clone + 'static) {
        let Ok(mut note) = Note::deserialize(note) else {
            return self.status(answer);
        };
        note.tag = Some(TEST.to_owned());
        note.bot_id.clear();
        self.deliver(&note, move |outcome| {
            let (outcome, answer) = (outcome.err(), answer.clone());
            UNUserNotificationCenter::currentNotificationCenter()
                .getNotificationSettingsWithCompletionHandler(&RcBlock::new(
                    move |settings: std::ptr::NonNull<UNNotificationSettings>| {
                        let mut told = status(unsafe { settings.as_ref() }.authorizationStatus());
                        told["tested"] = json!(if outcome.is_none() { "shown" } else { "failed" });
                        if let Some(why) = &outcome {
                            told["detail"] = json!(why);
                        }
                        answer(told);
                    },
                ));
        });
    }

    fn deliver(&self, note: &Note, done: impl Fn(Result<(), String>) + Clone + 'static) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&cut(&note.title)));
        content.setBody(&NSString::from_str(&cut(&note.body)));
        if !note.silent {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        if !note.bot_id.is_empty() {
            let about = format!("{}/{}", note.bot_id, note.thread_id);
            content.setTargetContentIdentifier(Some(&NSString::from_str(&about)));
        }
        let tag = note.tag.as_deref().unwrap_or(&note.thread_id);
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(tag),
            &content,
            None,
        );
        let allowed = move |granted: Bool, error: *mut NSError| {
            if !granted.as_bool() {
                return done(Err(
                    said(error).unwrap_or_else(|| "notifications are off for this app".to_owned())
                ));
            }
            let done = done.clone();
            UNUserNotificationCenter::currentNotificationCenter()
                .addNotificationRequest_withCompletionHandler(
                    &request,
                    Some(&RcBlock::new(move |error: *mut NSError| {
                        done(said(error).map_or(Ok(()), Err));
                    })),
                );
        };
        self.center
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert
                    | UNAuthorizationOptions::Sound
                    | UNAuthorizationOptions::Badge,
                &RcBlock::new(allowed),
            );
    }
}

fn said(error: *mut NSError) -> Option<String> {
    unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string())
}

fn status(granted: UNAuthorizationStatus) -> Value {
    let state = match granted {
        UNAuthorizationStatus::NotDetermined => "unasked",
        UNAuthorizationStatus::Denied => "blocked",
        _ => "on",
    };
    json!({ "state": state, "settings": true })
}

fn cut(text: &str) -> String {
    text.chars().take(TEXT_LIMIT).collect()
}

fn is_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn shown(note: &Value) -> Option<Note> {
    Note::deserialize(note)
        .ok()
        .filter(|note| !note.title.is_empty() && is_id(&note.bot_id) && is_id(&note.thread_id))
}

fn target(about: &str) -> Option<(String, String)> {
    let (bot, thread) = about.split_once('/')?;
    (is_id(bot) && is_id(thread)).then(|| (bot.to_owned(), thread.to_owned()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{cut, shown, target};

    #[test]
    fn shows_only_a_titled_note_about_a_bots_thread() {
        let note = json!({ "title": "Scout", "body": "Done", "botId": "b-1", "threadId": "t_2", "silent": true });
        let read = shown(&note).unwrap();
        assert_eq!(
            (read.bot_id.as_str(), read.thread_id.as_str(), read.silent),
            ("b-1", "t_2", true)
        );
        for (field, wrong) in [
            ("title", json!("")),
            ("title", json!(7)),
            ("botId", json!("a/b")),
            ("botId", json!("")),
            ("threadId", json!("x".repeat(129))),
            ("threadId", json!("\u{d55c}")),
        ] {
            let mut note = note.clone();
            note[field] = wrong.clone();
            assert!(shown(&note).is_none(), "{field} {wrong}");
        }
        assert!(shown(&json!(null)).is_none());
    }

    #[test]
    fn a_click_leads_to_the_thread_it_was_about_and_nowhere_else() {
        assert_eq!(target("b-1/t_2"), Some(("b-1".into(), "t_2".into())));
        for about in ["", "b-1", "b-1/", "/t", "b/t/u", "b/<script>"] {
            assert_eq!(target(about), None, "{about}");
        }
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(cut(&"\u{d55c}".repeat(2000)).chars().count(), 1024);
    }
}
