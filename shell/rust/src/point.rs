use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    ptr::NonNull,
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSPanel, NSScreen, NSWindow, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde_json::{Value, json};
use tao::event_loop::EventLoopProxy;
use wry::{
    BackgroundThrottlingPolicy, NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder,
    WebViewBuilderExtDarwin,
    raw_window_handle::{
        AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
    },
};

use crate::{
    Wake,
    bridge::{self, Call},
    links,
};

const HELPER: &str = "OpenMausBot Pointer.app/Contents/MacOS/pointer-helper";
const PAGE: &str = "/point";
const PICTURES: &str = "omb-point-";
const PICTURE_LIMIT: u64 = 8 * 1024 * 1024;
const OVER_ALL_ELSE: isize = 1000;

/// Show and tell: hold ⌃⌥ and point, let go and ask. What it does is the desktop app's own code, run by the main
/// window's page; this is what that code has of the computer: the pointer helper, and the panel its input is in.
pub struct Point {
    helper: PathBuf,
    helpers: Helpers,
    pictures: PathBuf,
    panel: Retained<Panel>,
    page: Option<Page>,
    origin: String,
    wake: EventLoopProxy<Wake>,
}

type Helpers = Arc<Mutex<HashMap<String, Helper>>>;

struct Helper {
    child: Child,
    commands: Option<ChildStdin>,
}

struct Page {
    id: String,
    webview: WebView,
}

pub enum Heard {
    Line {
        id: String,
        line: String,
        jpeg: Option<Value>,
    },
    Closed {
        id: String,
        code: Option<i32>,
    },
    LeftPanel,
    Page {
        id: String,
        event: &'static str,
        told: Value,
    },
}

define_class!(
    /// Takes typing without bringing this app forward, which only a panel can, and a frameless one only when it says so.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmbPointPanel"]
    #[ivars = EventLoopProxy<Wake>]
    struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            let _ = self.ivars().send_event(Wake::Pointer(Heard::LeftPanel));
        }
    }
);

impl Panel {
    fn new(main: MainThreadMarker, wake: EventLoopProxy<Wake>) -> Retained<Self> {
        let panel = Self::alloc(main).set_ivars(wake);
        let panel: Retained<Self> = unsafe {
            msg_send![
                super(panel),
                initWithContentRect: NSRect::new(NSPoint::ZERO, NSSize::new(300.0, 76.0)),
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);
        panel.setExcludedFromWindowsMenu(true);
        panel.setSharingType(NSWindowSharingType::None);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        panel.setLevel(OVER_ALL_ELSE);
        panel
    }
}

struct Inside<'a>(&'a NSWindow);

impl HasWindowHandle for Inside<'_> {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let view = self.0.contentView().ok_or(HandleError::Unavailable)?;
        let handle = AppKitWindowHandle::new(NonNull::from(&*view).cast());
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::AppKit(handle)) })
    }
}

impl Point {
    pub fn of_app(resources: &Path, origin: &str, wake: EventLoopProxy<Wake>) -> Option<Self> {
        let helper = resources.join(HELPER);
        let main = MainThreadMarker::new().filter(|_| helper.is_file())?;
        let temporary = std::env::temp_dir();
        sweep(&temporary);
        Some(Self {
            helper,
            helpers: Arc::default(),
            pictures: temporary.join(format!("{PICTURES}{}-shell", std::process::id())),
            panel: Panel::new(main, wake.clone()),
            page: None,
            origin: origin.to_owned(),
            wake,
        })
    }

    /// What the main window's page is told of it.
    pub fn told(&self, words: &Value) -> Value {
        json!({ "texts": words, "pictures": self.pictures, "window": self.panel.windowNumber() })
    }

    /// None when the call is not one of these.
    pub fn answer(&mut self, call: &Call) -> Option<String> {
        let text = |at: usize| call.text(at).unwrap_or_default();
        let done = match call.name() {
            "pointPageBegan" => {
                held(&self.helpers).values_mut().for_each(Helper::end);
                self.close_page();
                Ok(())
            }
            "pointerStart" => self.start(text(0)).map_err(|error| error.to_string()),
            "pointerSend" => {
                if let Some(helper) = held(&self.helpers).get_mut(text(0)) {
                    helper.send(text(1));
                }
                Ok(())
            }
            "pointerEnd" => {
                if let Some(helper) = held(&self.helpers).get_mut(text(0)) {
                    helper.end();
                }
                Ok(())
            }
            "pointerKill" => {
                if let Some(helper) = held(&self.helpers).get_mut(text(0)) {
                    let _ = helper.child.kill();
                }
                Ok(())
            }
            "pointTrusted" => return Some(call.answered(&trusted().into())),
            "pointLog" => {
                eprintln!("omb-shell: {}", text(0));
                Ok(())
            }
            "openPointPage" => self.open_page(text(0)),
            "reloadPointPage" => {
                self.run("location.reload()");
                Ok(())
            }
            "tellPointPage" => {
                let (channel, value) = (call.argument(0), call.argument(1));
                self.run(&format!("window.__ombPointTell?.({channel}, {value})"));
                Ok(())
            }
            "closePointPage" => {
                self.close_page();
                Ok(())
            }
            "placePointWindow" => {
                if let Some((frame, height)) = asked_frame(call.argument(0)).zip(main_height()) {
                    self.panel.setFrame_display(turned(frame, height), true);
                }
                Ok(())
            }
            "showPointWindow" => {
                self.panel.orderFrontRegardless();
                Ok(())
            }
            "focusPointWindow" => {
                self.panel.makeKeyWindow();
                Ok(())
            }
            "hidePointWindow" => {
                self.panel.orderOut(None);
                Ok(())
            }
            _ => return None,
        };
        Some(match done {
            Ok(()) => call.answered(&Value::Null),
            Err(why) => call.failed(&why),
        })
    }

    /// The script that tells the main window's page.
    pub fn heard(&self, heard: Heard) -> Option<String> {
        Some(match heard {
            Heard::Line { id, line, jpeg } => bridge::tell(
                "pointerLine",
                &json!({ "id": id, "line": line, "jpeg": jpeg, "displays": displays() }),
            ),
            Heard::Closed { id, code } => {
                bridge::tell("pointerClosed", &json!({ "id": id, "code": code }))
            }
            Heard::LeftPanel => bridge::tell(
                "pointWindow",
                &json!({ "id": self.page.as_ref()?.id, "event": "blur" }),
            ),
            Heard::Page { id, event, told } => bridge::tell(
                "pointWindow",
                &json!({ "id": id, "event": event, "told": told }),
            ),
        })
    }

    /// Started directly, never through LaunchServices: macOS then counts it as part of this app, so it runs under this
    /// app's own Accessibility and Screen Recording grants. It ends when its commands do.
    fn start(&self, id: &str) -> io::Result<()> {
        if !self.pictures.is_dir() {
            fs::DirBuilder::new().mode(0o700).create(&self.pictures)?;
        }
        let mut child = Command::new(&self.helper)
            .args(["--owner-pid", &std::process::id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let commands = child.stdin.take();
        let output = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        held(&self.helpers).insert(id.to_owned(), Helper { child, commands });
        let (id, helpers) = (id.to_owned(), self.helpers.clone());
        let (wake, pictures) = (self.wake.clone(), self.pictures.clone());
        thread::spawn(move || {
            for mut line in BufReader::new(output).lines().map_while(Result::ok) {
                let jpeg = picture(&line, &pictures);
                line.push('\n');
                let id = id.clone();
                let _ = wake.send_event(Wake::Pointer(Heard::Line { id, line, jpeg }));
            }
            let ended = held(&helpers).remove(&id);
            let code = ended.and_then(|mut helper| helper.child.wait().ok()?.code());
            let _ = wake.send_event(Wake::Pointer(Heard::Closed { id, code }));
        });
        Ok(())
    }

    fn open_page(&mut self, id: &str) -> Result<(), String> {
        self.close_page();
        let hears = |event: &'static str| {
            let (id, wake) = (id.to_owned(), self.wake.clone());
            move |told: Value| {
                let id = id.clone();
                let _ = wake.send_event(Wake::Pointer(Heard::Page { id, event, told }));
            }
        };
        let (starts, loaded) = (hears("did-start-loading"), hears("did-finish-load"));
        let (gone, said) = (hears("render-process-gone"), hears("message"));
        let (app, from) = (self.origin.clone(), self.origin.clone());
        let builder = WebViewBuilder::new()
            .with_transparent(true)
            .with_accept_first_mouse(true)
            .with_background_throttling(BackgroundThrottlingPolicy::Disabled)
            .with_initialization_script(page_script(&self.origin))
            .with_ipc_handler(move |request| {
                if !links::within(&from, &request.uri().to_string()) {
                    return;
                }
                if let Ok(told) = serde_json::from_str(request.body()) {
                    said(told);
                }
            })
            .with_navigation_handler(move |to| {
                let stays = to.strip_prefix(&app) == Some(PAGE);
                if !stays {
                    open_web_link(&to);
                }
                stays
            })
            .with_new_window_req_handler(|to, _| {
                open_web_link(&to);
                NewWindowResponse::Deny
            })
            .with_on_page_load_handler(move |event, _| match event {
                PageLoadEvent::Started => starts(Value::Null),
                PageLoadEvent::Finished => loaded(Value::Null),
            })
            .with_on_web_content_process_terminate_handler(move || gone(Value::Null))
            .with_url(format!("{}{PAGE}", self.origin));
        #[cfg(feature = "probe")]
        let builder = crate::probe(builder);
        let webview = builder
            .build(&Inside(&self.panel))
            .map_err(|error| error.to_string())?;
        self.page = Some(Page {
            id: id.to_owned(),
            webview,
        });
        Ok(())
    }

    fn close_page(&mut self) {
        self.panel.orderOut(None);
        self.page = None;
    }

    fn run(&self, script: &str) {
        if let Some(page) = &self.page
            && let Err(error) = page.webview.evaluate_script(script)
        {
            eprintln!("omb-shell: could not reach the Show and tell input: {error}");
        }
    }
}

impl Drop for Point {
    fn drop(&mut self) {
        held(&self.helpers).values_mut().for_each(Helper::end);
        let _ = fs::remove_dir_all(&self.pictures);
    }
}

impl Helper {
    fn send(&mut self, line: &str) {
        if let Some(commands) = &mut self.commands
            && commands.write_all(line.as_bytes()).is_err()
        {
            self.commands = None;
        }
    }

    fn end(&mut self) {
        self.commands = None;
    }
}

fn held(helpers: &Helpers) -> MutexGuard<'_, HashMap<String, Helper>> {
    helpers.lock().unwrap_or_else(|held| held.into_inner())
}

fn trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }
    unsafe { AXIsProcessTrusted() != 0 }
}

fn open_web_link(raw: &str) {
    if let Some(url) = links::external_web_url(raw)
        && let Err(error) = bridge::open(&url)
    {
        eprintln!("omb-shell: {error}");
    }
}

/// Removes the picture folders of runs that ended before they could, each named for its process.
fn sweep(temporary: &Path) {
    for entry in fs::read_dir(temporary).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let pid: Option<i32> = name
            .to_str()
            .and_then(|name| name.strip_prefix(PICTURES)?.split('-').next()?.parse().ok());
        if pid.is_some_and(|pid| !runs(pid)) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn runs(pid: i32) -> bool {
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The picture a line of the helper's names, read once and removed: only a file directly inside `folder` is taken.
fn picture(line: &str, folder: &Path) -> Option<Value> {
    if !line.contains("\"picture\"") {
        return None;
    }
    let told: Value = serde_json::from_str(line).ok()?;
    let file = Path::new(told["file"].as_str()?);
    let name = file.file_name()?.to_str()?;
    let numbers = name.strip_prefix("screen-")?.strip_suffix(".jpg")?;
    let numbered = numbers
        .chars()
        .all(|char| char.is_ascii_digit() || char == '-');
    let found = fs::symlink_metadata(file).ok()?;
    if told["type"] != "picture"
        || !numbered
        || file.parent()? != folder
        || !found.is_file()
        || found.len() > PICTURE_LIMIT
    {
        return None;
    }
    let bytes = fs::read(file).ok()?;
    fs::remove_file(file).ok()?;
    (!bytes.is_empty()).then(|| json!({ "file": file, "bytes": STANDARD.encode(bytes) }))
}

fn main_height() -> Option<f64> {
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    Some(screens.firstObject()?.frame().size.height)
}

/// Every display as Electron's `screen` tells it: points from the top left of the main one.
fn displays() -> Value {
    let Some((main, height)) = MainThreadMarker::new().zip(main_height()) else {
        return json!([]);
    };
    let rect = |frame: NSRect| {
        let NSRect { origin, size } = turned(frame, height);
        json!({ "x": origin.x, "y": origin.y, "width": size.width, "height": size.height })
    };
    NSScreen::screens(main)
        .iter()
        .map(|screen| {
            json!({ "bounds": rect(screen.frame()), "workArea": rect(screen.visibleFrame()) })
        })
        .collect()
}

/// AppKit counts up from the bottom of the main display, the page down from its top: the same turn goes both ways.
fn turned(frame: NSRect, main_height: f64) -> NSRect {
    let y = main_height - frame.origin.y - frame.size.height;
    NSRect::new(NSPoint::new(frame.origin.x, y), frame.size)
}

fn asked_frame(asked: &Value) -> Option<NSRect> {
    let number = |name: &str| asked[name].as_f64();
    Some(NSRect::new(
        NSPoint::new(number("x")?, number("y")?),
        NSSize::new(number("width")?.max(1.0), number("height")?.max(1.0)),
    ))
}

/// electron/point-preload.cjs in the input's page, with the shell where it asks for Electron.
fn page_script(origin: &str) -> String {
    let preload = include_str!("../../../electron/point-preload.cjs");
    let page = include_str!("point-page.js")
        .trim_start_matches("export default ")
        .trim_end_matches([';', '\n'])
        .replace("__ORIGIN__", origin)
        .replace(
            "__POINT_PRELOAD__",
            &format!("(require) => {{\n{preload}}}"),
        );
    format!("({page})();")
}

/// electron/point-*.mjs as the main window's page runs them.
pub fn script() -> String {
    let code = bridge::page_code(&[
        include_str!("../../../electron/point-protocol.mjs"),
        include_str!("../../../electron/point-helper.mjs"),
        include_str!("../../../electron/point-panels.mjs"),
        include_str!("../../../electron/point-route.mjs"),
        include_str!("../../../electron/point-main.mjs"),
    ])
    .replace("import.meta.url", "location.href");
    let modules = format!(
        "({{ isAbsolute, fileURLToPath, addTalkPanel, isTalkPanel }}) => {{\n{code}return {{ createPointAndAsk }};\n}}"
    );
    include_str!("point.js")
        .trim_start_matches("export default ")
        .trim_end_matches([';', '\n'])
        .replace("__POINT_MODULES__", &modules)
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use serde_json::json;

    use super::{asked_frame, page_script, picture, script, sweep, turned};

    #[test]
    fn places_count_from_the_top_left_of_the_main_display() {
        let asked = json!({ "x": -100, "y": 40, "width": 300, "height": 76 });
        let frame = turned(asked_frame(&asked).unwrap(), 900.0);
        let there = NSRect::new(NSPoint::new(-100.0, 784.0), NSSize::new(300.0, 76.0));
        assert_eq!(frame, there);
        assert_eq!(turned(frame, 900.0).origin.y, 40.0);
        assert!(asked_frame(&json!({ "x": 1, "y": "2" })).is_none());
    }

    #[test]
    fn takes_a_picture_once_and_only_from_its_folder() {
        let base = std::env::temp_dir().join(format!("omb-shell-point-{}", std::process::id()));
        let folder = base.join("pictures");
        fs::create_dir_all(&folder).unwrap();
        let line = |file: &str| json!({ "type": "picture", "id": 1, "file": file }).to_string();
        let inside = folder.join("screen-1-5.jpg");
        let outside = base.join("screen-1-5.jpg");
        for file in [&inside, &outside, &folder.join("notes.txt")] {
            fs::write(file, "jpeg").unwrap();
        }
        std::os::unix::fs::symlink(&outside, folder.join("screen-2-5.jpg")).unwrap();
        for refused in [
            outside.clone(),
            folder.join("notes.txt"),
            folder.join("../screen-1-5.jpg"),
            folder.join("screen-2-5.jpg"),
        ] {
            assert!(picture(&line(refused.to_str().unwrap()), &folder).is_none());
        }
        let taken = picture(&line(inside.to_str().unwrap()), &folder).unwrap();
        assert_eq!(taken["bytes"], "anBlZw==");
        assert!(!inside.exists() && outside.exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn sweeps_the_folders_of_processes_that_are_gone() {
        let base = std::env::temp_dir().join(format!("omb-shell-sweep-{}", std::process::id()));
        let mut ended = Command::new("true").spawn().unwrap();
        let gone = base.join(format!("omb-point-{}-shell", ended.id()));
        ended.wait().unwrap();
        let own = base.join(format!("omb-point-{}-shell", std::process::id()));
        let other = base.join("omb-point-x");
        for folder in [&gone, &own, &other] {
            fs::create_dir_all(folder).unwrap();
        }
        sweep(&base);
        assert!(!gone.exists() && own.exists() && other.exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn the_desktop_apps_code_takes_a_capture_to_the_input() {
        let ran = Command::new("node")
            .args([
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/point.mjs"),
                &script(),
                &page_script("http://127.0.0.1:8799"),
            ])
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{told}");
    }
}
