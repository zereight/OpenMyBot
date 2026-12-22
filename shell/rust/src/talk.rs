use std::{path::Path, thread, time::Duration};

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use objc2::{
    class,
    encode::{Encode, Encoding},
    msg_send,
    rc::Retained,
    runtime::AnyObject,
};
use serde_json::{Value, json};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event_loop::{EventLoopProxy, EventLoopWindowTarget},
    platform::macos::WindowExtMacOS,
    window::{Window, WindowBuilder},
};
use wry::{PageLoadEvent, WebView, WebViewBuilder};

use crate::{Wake, prefs::Prefs};

const WIDTH: f64 = 400.0;
const MARGIN: f64 = 24.0;
const HEIGHTS: (f64, f64) = (56.0, 240.0);
const FADE: Duration = Duration::from_millis(180);
const USUAL_KEY: &str = "ctrl-opt-space";

struct Key {
    id: &'static str,
    label: &'static str,
    with: Modifiers,
    /// What the speech helper watches: letting go of any of these sends.
    release: [&'static str; 2],
}

const KEYS: [Key; 3] = [
    Key {
        id: USUAL_KEY,
        label: "⌃⌥Space",
        with: Modifiers::CONTROL.union(Modifiers::ALT),
        release: ["control", "option"],
    },
    Key {
        id: "ctrl-shift-space",
        label: "⌃⇧Space",
        with: Modifiers::CONTROL.union(Modifiers::SHIFT),
        release: ["control", "shift"],
    },
    Key {
        id: "opt-shift-space",
        label: "⌥⇧Space",
        with: Modifiers::ALT.union(Modifiers::SHIFT),
        release: ["option", "shift"],
    },
];

pub fn is_key(id: &str) -> bool {
    KEYS.iter().any(|key| key.id == id)
}

/// The key that talks to MausBot from any app: held down it listens, let go it sends.
pub struct TalkKey {
    manager: GlobalHotKeyManager,
    held: Option<HotKey>,
    /// Another program has the key.
    taken: bool,
    prefs: Prefs,
}

impl TalkKey {
    pub fn install(prefs: Prefs, wake: EventLoopProxy<Wake>) -> Result<Self, String> {
        let wake = std::sync::Mutex::new(wake);
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                let wake = wake.lock().unwrap_or_else(|held| held.into_inner());
                let _ = wake.send_event(Wake::TalkPressed);
            }
        }));
        let mut this = Self {
            manager: GlobalHotKeyManager::new().map_err(|error| error.to_string())?,
            held: None,
            taken: false,
            prefs,
        };
        this.apply();
        Ok(this)
    }

    fn chosen(&self) -> &'static Key {
        let saved = self.prefs.talk_key();
        KEYS.iter()
            .find(|key| Some(key.id) == saved.as_deref())
            .unwrap_or(&KEYS[0])
    }

    fn apply(&mut self) {
        if let Some(held) = self.held.take() {
            let _ = self.manager.unregister(held);
        }
        self.taken = false;
        if self.prefs.talks() {
            let key = HotKey::new(Some(self.chosen().with), Code::Space);
            match self.manager.register(key) {
                Ok(()) => self.held = Some(key),
                Err(_) => self.taken = true,
            }
        }
    }

    pub fn state(&self) -> Value {
        let keys: Vec<Value> = KEYS
            .iter()
            .map(|key| json!({ "id": key.id, "label": key.label }))
            .collect();
        json!({
            "available": true, "enabled": self.prefs.talks(), "key": self.chosen().id,
            "keys": keys, "taken": self.taken, "release": self.chosen().release,
        })
    }

    pub fn set(&mut self, change: &Value) -> Result<Value, String> {
        self.prefs
            .choose_talk(change["enabled"].as_bool(), change["key"].as_str())
            .map_err(|error| error.to_string())?;
        self.apply();
        Ok(self.state())
    }
}

/// The small box over whatever is on the screen. It never takes the keyboard from the app in front.
pub struct TalkBox {
    page: String,
    open: Option<Open>,
    turn: u64,
}

struct Open {
    window: Window,
    webview: WebView,
    loaded: bool,
    view: Value,
    turn: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

unsafe impl Encode for Frame {
    const ENCODING: Encoding = Encoding::Struct(
        "CGRect",
        &[
            Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]),
            Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]),
        ],
    );
}

/// The part of the screen in use that the Dock and the menu bar leave free, and the main screen's height, from which
/// AppKit counts up and windows are placed down.
fn free_screen() -> Option<(Frame, f64)> {
    let screens: Retained<AnyObject> = unsafe { msg_send![class!(NSScreen), screens] };
    let first: Option<Retained<AnyObject>> = unsafe { msg_send![&*screens, firstObject] };
    let used: Option<Retained<AnyObject>> = unsafe { msg_send![class!(NSScreen), mainScreen] };
    let whole: Frame = unsafe { msg_send![&*first?, frame] };
    let free: Frame = unsafe { msg_send![&*used?, visibleFrame] };
    Some((free, whole.height))
}

/// Bottom centre of the free part, `height` tall within bounds.
fn place(free: Frame, screen: f64, height: f64) -> (f64, f64, f64) {
    let height = height.clamp(HEIGHTS.0, HEIGHTS.1);
    (
        (free.x + (free.width - WIDTH) / 2.0).round(),
        (screen - free.y - MARGIN - height).round(),
        height,
    )
}

const PAGE: &str = r#"
window.talk = { open: () => window.ipc.postMessage("open"), dismiss: () => window.ipc.postMessage("dismiss") };
document.addEventListener("mouseenter", () => window.ipc.postMessage("over"));
document.addEventListener("mouseleave", () => window.ipc.postMessage("out"));
"#;

impl TalkBox {
    pub fn from(tools: &Path) -> Option<Self> {
        let page = std::fs::read_to_string(tools.join("talk-panel.html")).ok()?;
        Some(Self {
            page,
            open: None,
            turn: 0,
        })
    }

    pub fn render(
        &mut self,
        view: Value,
        target: &EventLoopWindowTarget<Wake>,
        wake: &EventLoopProxy<Wake>,
    ) {
        if self.open.is_none() {
            self.turn += 1;
            match open(&self.page, self.turn, target, wake) {
                Ok((window, webview)) => {
                    self.open = Some(Open {
                        window,
                        webview,
                        loaded: false,
                        view: Value::Null,
                        turn: self.turn,
                    });
                }
                Err(error) => return eprintln!("omb-shell: the talk box did not open: {error}"),
            }
        }
        if let Some(open) = &mut self.open {
            open.view = view;
            open.paint(wake);
        }
    }

    pub fn loaded(&mut self, turn: u64, wake: &EventLoopProxy<Wake>) {
        if let Some(open) = self.open.as_mut().filter(|open| open.turn == turn) {
            open.loaded = true;
            open.paint(wake);
        }
    }

    /// The page drew its view this tall: it shows now, in place.
    pub fn drawn(&self, turn: u64, height: f64) {
        let Some(open) = self.open.as_ref().filter(|open| open.turn == turn) else {
            return;
        };
        if let Some((free, screen)) = free_screen() {
            let (x, y, height) = place(free, screen, height);
            open.window.set_inner_size(LogicalSize::new(WIDTH, height));
            open.window.set_outer_position(LogicalPosition::new(x, y));
        }
        open.window.set_visible(true);
    }

    /// Fades, then goes.
    pub fn close(&mut self, wake: &EventLoopProxy<Wake>) {
        if let Some(open) = self.open.take() {
            let _ = open.webview.evaluate_script("fadeOut()");
            let wake = wake.clone();
            let gone = Faded(open.window, open.webview);
            thread::spawn(move || {
                thread::sleep(FADE);
                let _ = wake.send_event(Wake::TalkFaded);
            });
            FADING.with_borrow_mut(|fading| fading.push(gone));
        }
    }
}

struct Faded(#[allow(dead_code)] Window, #[allow(dead_code)] WebView);

thread_local! {
    /// Boxes on their way out, kept by the main thread until they have faded.
    static FADING: std::cell::RefCell<Vec<Faded>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn faded() {
    FADING.with_borrow_mut(|fading| {
        if !fading.is_empty() {
            fading.remove(0);
        }
    });
}

impl Open {
    fn paint(&self, wake: &EventLoopProxy<Wake>) {
        if !self.loaded || self.view.is_null() {
            return;
        }
        let (wake, turn) = (wake.clone(), self.turn);
        let drawn = move |height: String| {
            if let Ok(height) = height.parse() {
                let _ = wake.send_event(Wake::TalkDrawn(turn, height));
            }
        };
        let view = format!("render({})", self.view);
        if let Err(error) = self.webview.evaluate_script_with_callback(&view, drawn) {
            eprintln!("omb-shell: the talk box did not draw: {error}");
        }
    }
}

fn open(
    page: &str,
    turn: u64,
    target: &EventLoopWindowTarget<Wake>,
    wake: &EventLoopProxy<Wake>,
) -> Result<(Window, WebView), String> {
    let window = WindowBuilder::new()
        .with_title("MausBot")
        .with_inner_size(LogicalSize::new(WIDTH, HEIGHTS.0))
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_focusable(false)
        .with_focused(false)
        .with_always_on_top(true)
        .with_visible_on_all_workspaces(true)
        .with_visible(false)
        .build(target)
        .map_err(|error| error.to_string())?;
    over_everything(&window);
    let (heard, loaded) = (wake.clone(), wake.clone());
    let webview = WebViewBuilder::new()
        .with_incognito(true)
        .with_transparent(true)
        .with_accept_first_mouse(true)
        .with_initialization_script(PAGE)
        .with_ipc_handler(move |request| {
            let told = match request.body().as_str() {
                "open" => ("talkOpen", Value::Null),
                "dismiss" => ("talkDismiss", Value::Null),
                "over" => ("talkHover", json!(true)),
                "out" => ("talkHover", json!(false)),
                _ => return,
            };
            let _ = heard.send_event(Wake::Answered(crate::bridge::tell(told.0, &told.1)));
        })
        .with_navigation_handler(|to| to.starts_with("about:"))
        .with_on_page_load_handler(move |event, _| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = loaded.send_event(Wake::TalkLoaded(turn));
            }
        })
        .with_html(page)
        .build(&window)
        .map_err(|error| error.to_string())?;
    Ok((window, webview))
}

/// On every space, over a full-screen app too, and out of Mission Control.
pub fn over_everything(window: &Window) {
    const ALL_SPACES: usize = 1 << 0;
    const TRANSIENT: usize = 1 << 3;
    const OVER_FULL_SCREEN: usize = 1 << 8;
    const SCREEN_SAVER: isize = 1000;
    let window: *mut AnyObject = window.ns_window().cast();
    if let Some(window) = unsafe { window.as_ref() } {
        let _: () = unsafe {
            msg_send![window, setCollectionBehavior: ALL_SPACES | TRANSIENT | OVER_FULL_SCREEN]
        };
        let _: () = unsafe { msg_send![window, setLevel: SCREEN_SAVER] };
    }
}

/// electron/talk-*.mjs as the page runs them: their code without what ties a file to other files.
pub fn script() -> String {
    let modules = [
        include_str!("../../../electron/talk-reply.mjs"),
        include_str!("../../../electron/talk-server.mjs"),
        include_str!("../../../electron/talk-session.mjs"),
    ];
    let code: String = modules
        .iter()
        .flat_map(|module| module.lines())
        .filter(|line| !line.starts_with("import "))
        .map(|line| format!("{}\n", line.strip_prefix("export ").unwrap_or(line)))
        .collect();
    let modules = format!(
        "(randomUUID) => {{\n{code}return {{ createTalkServer, createTalkSession, replyPreview }};\n}}"
    );
    include_str!("talk.js")
        .trim_start_matches("export default ")
        .trim_end_matches([';', '\n'])
        .replace("__TALK_MODULES__", &modules)
}

#[cfg(test)]
mod tests {
    use super::{Frame, KEYS, is_key, place, script};

    #[test]
    fn sits_at_the_bottom_of_what_the_dock_leaves_free() {
        let free = Frame {
            x: 0.0,
            y: 80.0,
            width: 1728.0,
            height: 1000.0,
        };
        assert_eq!(place(free, 1117.0, 100.0), (664.0, 913.0, 100.0));
        assert_eq!(place(free, 1117.0, 9_000.0).2, 240.0);
        assert_eq!(place(free, 1117.0, 1.0).2, 56.0);
    }

    #[test]
    fn offers_the_desktop_apps_keys() {
        let theirs = include_str!("../../../electron/talk-keys.mjs");
        for key in &KEYS {
            assert!(theirs.contains(&format!("\"{}\"", key.id)) && theirs.contains(key.label));
        }
        assert_eq!(theirs.matches("accelerator:").count(), KEYS.len());
        assert!(is_key("ctrl-opt-space") && !is_key("space"));
    }

    #[test]
    fn the_modules_stand_on_their_own_in_a_page() {
        let script = script();
        for tie in ["\nimport ", "\nexport ", "import.meta", "__TALK_MODULES__"] {
            assert!(!script.contains(tie), "{tie}");
        }
        for part in [
            "function createTalkSession",
            "function createTalkServer",
            "function replyPreview",
        ] {
            assert_eq!(script.matches(part).count(), 1, "{part}");
        }
    }
}
