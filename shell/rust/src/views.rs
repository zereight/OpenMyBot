use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Map, Value, json};
use tao::{
    dpi::LogicalSize,
    event::WindowEvent,
    event_loop::{EventLoopProxy, EventLoopWindowTarget},
    window::{Window, WindowBuilder, WindowId},
};
use url::Url;
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebView, WebViewBuilder};

use crate::{Wake, app_links, bridge, links};

const APP_SIZE: (f64, f64) = (1100.0, 760.0);
const APP_SMALLEST: (f64, f64) = (420.0, 360.0);
const APP_SIZES: &str = "app-window-sizes.json";
const APP_SIZES_KEPT: usize = 100;
const VIEWER_SIZE: (f64, f64) = (1220.0, 820.0);
const VIEWER_SMALLEST: (f64, f64) = (760.0, 520.0);
const MOST_PANES: usize = 2;
const PANE_WAIT: Duration = Duration::from_secs(20);

/// What this window or pane of its own reports to the main thread.
pub enum ViewEvent {
    /// A call from a saved app's window.
    AppAsked(String, bridge::Call),
    AppLeft(String),
    PaneLoaded(String),
    PaneLate(String, u64),
}

struct AppWindow {
    window: Window,
    webview: WebView,
    address: String,
}

struct Viewer {
    window: Window,
    _webview: WebView,
    context: Option<String>,
}

/// A Local VM's desktop over the main window's page. It is only looked at until the person takes it over.
struct Pane {
    webview: WebView,
    identity: String,
    interactive: bool,
    ready: bool,
    turn: u64,
    /// The page's call that waits for this load.
    asked: Option<bridge::Call>,
}

/// The windows and panes beside the main window: saved apps, one live desktop, and up to two Local VM desktops.
pub struct Views {
    origin: String,
    user_data: PathBuf,
    wake: EventLoopProxy<Wake>,
    apps: HashMap<String, AppWindow>,
    viewer: Option<Viewer>,
    panes: HashMap<String, Pane>,
    /// The pane to take over once the ones given back have loaded, and the call that asked.
    promote: Option<(Option<String>, bridge::Call)>,
    turns: u64,
}

/// What a page call came to: scripts for the main window's page.
type Told = Vec<String>;

fn open_outside(raw: &str) {
    let opened = links::external_web_url(raw)
        .ok_or_else(|| "refused to open a link that is not a web address".to_owned())
        .and_then(|url| bridge::open(&url));
    if let Err(message) = opened {
        eprintln!("omb-shell: {message}");
    }
}

/// A live desktop's address: https, or http on this computer.
fn desktop_address(raw: &str) -> Result<Url, String> {
    if raw.len() > 16_384 {
        return Err("The desktop viewer address is too long".to_owned());
    }
    let url = Url::parse(raw).map_err(|_| "The desktop viewer address is invalid")?;
    if url.scheme() != "https" && !(url.scheme() == "http" && is_here(&url)) {
        return Err("The desktop viewer must use HTTPS or the local VM address".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Desktop viewer credentials must not use URL user info".to_owned());
    }
    Ok(url)
}

fn is_here(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| ["localhost", "127.0.0.1", "[::1]"].contains(&host))
}

/// noVNC reads view_only once as its page loads, so it goes in the query: a change of the fragment loads nothing.
fn pane_address(raw: &str, interactive: bool) -> Result<Url, String> {
    let mut url = desktop_address(raw)?;
    if !is_here(&url) {
        return Err("Local VM desktops must use a loopback address".to_owned());
    }
    let without = |pairs: &str| {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                url::form_urlencoded::parse(pairs.as_bytes())
                    .filter(|(name, _)| name != "view_only"),
            )
            .finish()
    };
    let (fragment, query) = (
        without(url.fragment().unwrap_or_default()),
        without(url.query().unwrap_or_default()),
    );
    let only_viewed = format!("view_only={}", !interactive);
    url.set_query(Some(&if query.is_empty() {
        only_viewed
    } else {
        format!("{query}&{only_viewed}")
    }));
    url.set_fragment(
        Some(&fragment)
            .filter(|fragment| !fragment.is_empty())
            .map(String::as_str),
    );
    Ok(url)
}

fn context_id(raw: &Value) -> Result<String, String> {
    raw.as_str()
        .filter(|id| {
            (1..=120).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
        })
        .map(str::to_owned)
        .ok_or_else(|| "The desktop workspace context is invalid".to_owned())
}

/// A pane's place within the page, never outside the window.
fn within(raw: &Value, window: (f64, f64)) -> Result<(f64, f64, f64, f64), String> {
    let part = |name: &str| raw[name].as_f64().map(f64::round);
    let (Some(x), Some(y), Some(width), Some(height)) =
        (part("x"), part("y"), part("width"), part("height"))
    else {
        return Err("Desktop workspace bounds are invalid".to_owned());
    };
    if width < 1.0 || height < 1.0 {
        return Err("Desktop workspace bounds are empty".to_owned());
    }
    let (most_wide, most_high) = (window.0.floor().max(1.0), window.1.floor().max(1.0));
    let (x, y) = (x.clamp(0.0, most_wide - 1.0), y.clamp(0.0, most_high - 1.0));
    Ok((x, y, width.min(most_wide - x), height.min(most_high - y)))
}

fn place(raw: &Value, window: &Window) -> Result<Rect, String> {
    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
    let (x, y, width, height) = within(raw, (size.width, size.height))?;
    Ok(Rect {
        position: wry::dpi::LogicalPosition::new(x, y).into(),
        size: wry::dpi::LogicalSize::new(width, height).into(),
    })
}

fn sizes(user_data: &Path) -> Map<String, Value> {
    fs::read(user_data.join(APP_SIZES))
        .ok()
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

/// The size this app's window last had, or the usual one.
fn app_size(kept: &Map<String, Value>, id: &str) -> (f64, f64) {
    let part = |name: &str| kept.get(id).and_then(|size| size[name].as_f64());
    match (part("width"), part("height")) {
        (Some(width), Some(height)) => (width.max(APP_SMALLEST.0), height.max(APP_SMALLEST.1)),
        _ => APP_SIZE,
    }
}

impl Views {
    pub fn new(origin: String, user_data: PathBuf, wake: EventLoopProxy<Wake>) -> Self {
        Self {
            origin,
            user_data,
            wake,
            apps: HashMap::new(),
            viewer: None,
            panes: HashMap::new(),
            promote: None,
            turns: 0,
        }
    }

    /// Opens a saved app in a window of its own, or brings the one it has forward.
    pub fn open_app(
        &mut self,
        id: &str,
        target: &EventLoopWindowTarget<Wake>,
    ) -> Result<bool, String> {
        if !app_links::is_app_id(id) {
            return Ok(false);
        }
        if let Some(open) = self.apps.get(id) {
            open.window.set_minimized(false);
            open.window.set_focus();
            return Ok(true);
        }
        let (width, height) = app_size(&sizes(&self.user_data), id);
        let window = WindowBuilder::new()
            .with_title("OpenMyBot")
            .with_inner_size(LogicalSize::new(width, height))
            .with_min_inner_size(LogicalSize::new(APP_SMALLEST.0, APP_SMALLEST.1))
            .build(target)
            .map_err(|error| error.to_string())?;
        let address = format!("{}/local-app?id={id}", self.origin);
        let (asked, left, origin, own) = (
            self.wake.clone(),
            self.wake.clone(),
            self.origin.clone(),
            address.clone(),
        );
        let (asked_by, left_by) = (id.to_owned(), id.to_owned());
        let builder = WebViewBuilder::new()
            .with_initialization_script(bridge::script(&origin, None, false, false, None))
            .with_ipc_handler(move |request| {
                if !links::within(&origin, &request.uri().to_string()) {
                    return;
                }
                if let Some(call) = bridge::Call::parse(request.body()) {
                    let event = ViewEvent::AppAsked(asked_by.clone(), call);
                    let _ = asked.send_event(Wake::View(event));
                }
            })
            .with_on_page_load_handler(move |event, url| {
                if matches!(event, PageLoadEvent::Started) && url != own {
                    let _ = left.send_event(Wake::View(ViewEvent::AppLeft(left_by.clone())));
                }
            })
            .with_new_window_req_handler(|url, _| {
                open_outside(&url);
                NewWindowResponse::Deny
            })
            .with_document_title_changed_handler({
                let (wake, id) = (self.wake.clone(), id.to_owned());
                move |title| {
                    let _ = wake.send_event(Wake::AppTitled(id.clone(), title));
                }
            })
            .with_url(&address);
        #[cfg(feature = "probe")]
        let builder = crate::probe(builder);
        let webview = builder.build(&window).map_err(|error| error.to_string())?;
        window.set_focus();
        self.apps.insert(
            id.to_owned(),
            AppWindow {
                window,
                webview,
                address,
            },
        );
        Ok(true)
    }

    pub fn titled(&self, id: &str, title: &str) {
        if let Some(app) = self.apps.get(id) {
            app.window.set_title(title);
        }
    }

    /// A chat link one of these windows asked the main window for.
    pub fn heard(&mut self, event: ViewEvent, main: &Window) -> (Told, Option<app_links::Link>) {
        match event {
            ViewEvent::AppAsked(id, call) => {
                let Some(app) = self.apps.get(&id) else {
                    return Default::default();
                };
                let link = (call.name() == "openAppChat")
                    .then(|| call.text(0).and_then(app_links::read))
                    .flatten()
                    .filter(|link| matches!(link, app_links::Link::Chat(_)));
                let answer = if call.name() == "openAppChat" {
                    call.answered(&json!(link.is_some()))
                } else {
                    call.answer(&app.window, None)
                        .unwrap_or_else(|| call.refused())
                };
                if let Err(error) = app.webview.evaluate_script(&answer) {
                    eprintln!("omb-shell: could not answer an app's window: {error}");
                }
                (Vec::new(), link)
            }
            ViewEvent::AppLeft(id) => {
                if let Some(app) = self.apps.get(&id)
                    && let Err(error) = app.webview.load_url(&app.address)
                {
                    eprintln!("omb-shell: could not return an app's window to its app: {error}");
                }
                Default::default()
            }
            ViewEvent::PaneLoaded(id) => (self.pane_loaded(&id), None),
            ViewEvent::PaneLate(id, turn) => {
                let late = self
                    .panes
                    .get(&id)
                    .is_some_and(|pane| pane.turn == turn && !pane.ready);
                let told = if late {
                    self.close_pane(&id, "error", main)
                } else {
                    Vec::new()
                };
                (told, None)
            }
        }
    }

    /// One of these windows' own events; what the main window's page is told of it.
    pub fn window_event(&mut self, window: WindowId, event: &WindowEvent) -> Told {
        if !matches!(event, WindowEvent::CloseRequested) {
            return Vec::new();
        }
        if self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.window.id() == window)
        {
            return self.close_viewer(None);
        }
        let closed = self
            .apps
            .iter()
            .find(|(_, app)| app.window.id() == window)
            .map(|(id, _)| id.clone());
        if let Some((id, app)) = closed.and_then(|id| self.apps.remove_entry(&id)) {
            self.keep_size(&id, &app.window);
        }
        Vec::new()
    }

    fn keep_size(&self, id: &str, window: &Window) {
        if window.is_maximized() || window.fullscreen().is_some() {
            return;
        }
        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
        let mut kept = sizes(&self.user_data);
        kept.remove(id);
        while kept.len() >= APP_SIZES_KEPT {
            let Some(oldest) = kept.keys().next().cloned() else {
                break;
            };
            kept.remove(&oldest);
        }
        kept.insert(
            id.to_owned(),
            json!({ "width": size.width.round(), "height": size.height.round() }),
        );
        let saved = fs::write(
            self.user_data.join(APP_SIZES),
            Value::Object(kept).to_string(),
        );
        if let Err(error) = saved {
            eprintln!("omb-shell: an app window's size was not kept: {error}");
        }
    }

    /// Answers a call about these windows; None when it is not one.
    pub fn answer(
        &mut self,
        call: bridge::Call,
        main: &Window,
        target: &EventLoopWindowTarget<Wake>,
    ) -> Result<Told, bridge::Call> {
        let done = |call: &bridge::Call, answer: Result<Value, String>| match answer {
            Ok(value) => call.answered(&value),
            Err(why) => call.failed(&why),
        };
        let arg = |at: usize| call.argument(at).clone();
        Ok(match call.name() {
            "openAppWindow" => {
                let id = arg(0).as_str().unwrap_or_default().to_owned();
                vec![done(&call, self.open_app(&id, target).map(Value::Bool))]
            }
            "openViewer" => {
                let mut told = Vec::new();
                let opened = self.open_viewer(&arg(0), &arg(1), &arg(2), target, &mut told);
                told.push(done(&call, opened.map(|()| json!(true))));
                told
            }
            "closeViewer" => {
                let context = arg(0);
                let open = self.viewer.as_ref().is_some_and(|viewer| {
                    viewer.context.is_some() && viewer.context.as_deref() == context.as_str()
                });
                let mut told = if open {
                    self.close_viewer(None)
                } else {
                    Vec::new()
                };
                told.push(call.answered(&json!(open)));
                told
            }
            "viewer" => {
                let context = self.viewer.as_ref().map(|viewer| viewer.context.clone());
                vec![call.answered(
                    &json!({ "open": context.is_some(), "contextId": context.flatten() }),
                )]
            }
            "openPane" => match self.open_pane(&arg(0), main) {
                Ok(id) => {
                    let told = self.pane_told(&id, "opening");
                    if let Some(pane) = self.panes.get_mut(&id) {
                        pane.asked = Some(call);
                    }
                    told
                }
                Err(why) => vec![call.failed(&why)],
            },
            "layoutPanes" => vec![done(
                &call,
                self.layout(&arg(0), main).map(|()| json!(true)),
            )],
            "takePane" => return Ok(self.take_over(call)),
            "closePane" => {
                let ids: Vec<String> = match arg(0).as_str() {
                    Some(id) => vec![id.to_owned()],
                    None => self.panes.keys().cloned().collect(),
                };
                let mut told: Told = ids
                    .iter()
                    .flat_map(|id| self.close_pane(id, "closed", main))
                    .collect();
                told.push(call.answered(&json!(true)));
                told
            }
            _ => return Err(call),
        })
    }

    fn open_viewer(
        &mut self,
        url: &Value,
        title: &Value,
        context: &Value,
        target: &EventLoopWindowTarget<Wake>,
        told: &mut Told,
    ) -> Result<(), String> {
        let url = desktop_address(url.as_str().unwrap_or_default())?;
        let title: String = title
            .as_str()
            .unwrap_or_default()
            .trim()
            .chars()
            .take(80)
            .collect();
        let context: Option<String> = context.as_str().map(|id| id.chars().take(120).collect());
        told.extend(self.close_viewer(context.as_deref()));
        let window = WindowBuilder::new()
            .with_title(if title.is_empty() { "Desktop" } else { &title })
            .with_inner_size(LogicalSize::new(VIEWER_SIZE.0, VIEWER_SIZE.1))
            .with_min_inner_size(LogicalSize::new(VIEWER_SMALLEST.0, VIEWER_SMALLEST.1))
            .build(target)
            .map_err(|error| error.to_string())?;
        let origin = url.origin();
        // Its cookies are its own and go with it.
        let webview = WebViewBuilder::new()
            .with_incognito(true)
            .with_navigation_handler(move |to| {
                let stays =
                    Url::parse(&to).is_ok_and(|to| to.origin() == origin || to.scheme() == "about");
                if !stays {
                    open_outside(&to);
                }
                stays
            })
            .with_new_window_req_handler(|url, _| {
                open_outside(&url);
                NewWindowResponse::Deny
            })
            .with_url(url.as_str())
            .build(&window)
            .map_err(|error| error.to_string())?;
        window.set_focus();
        if let Err(error) = webview.focus() {
            eprintln!("omb-shell: the live desktop did not take the keyboard: {error}");
        }
        told.push(viewer_told(true, context.as_deref()));
        self.viewer = Some(Viewer {
            window,
            _webview: webview,
            context,
        });
        Ok(())
    }

    /// `next`: the bot whose desktop takes its place, whose page is then not told that it closed.
    fn close_viewer(&mut self, next: Option<&str>) -> Told {
        match self.viewer.take() {
            Some(closed) if next.is_none() || closed.context.as_deref() != next => {
                vec![viewer_told(false, closed.context.as_deref())]
            }
            _ => Vec::new(),
        }
    }

    fn open_pane(&mut self, input: &Value, main: &Window) -> Result<String, String> {
        let id = context_id(&input["contextId"])?;
        if self.panes.contains_key(&id) {
            return Err("That desktop workspace slot is already open".to_owned());
        }
        if self.panes.len() >= MOST_PANES {
            return Err("Only two Local VM desktops can be open together".to_owned());
        }
        let url = pane_address(input["url"].as_str().unwrap_or_default(), false)?;
        let identity = url[..url::Position::AfterPath].to_owned();
        if self.panes.values().any(|pane| pane.identity == identity) {
            return Err("That Local VM desktop is already open".to_owned());
        }
        let bounds = place(&input["bounds"], main)?;
        let (wake, loaded, origin) = (self.wake.clone(), id.clone(), url.origin());
        let webview = WebViewBuilder::new()
            .with_incognito(true)
            .with_visible(false)
            .with_bounds(bounds)
            .with_navigation_handler(move |to| {
                Url::parse(&to).is_ok_and(|to| to.origin() == origin || to.scheme() == "about")
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_on_page_load_handler(move |event, _| {
                if matches!(event, PageLoadEvent::Finished) {
                    let event = ViewEvent::PaneLoaded(loaded.clone());
                    let _ = wake.send_event(Wake::View(event));
                }
            })
            .with_url(url.as_str())
            .build_as_child(main)
            .map_err(|error| error.to_string())?;
        let turn = self.wait_for(&id);
        self.panes.insert(
            id.clone(),
            Pane {
                webview,
                identity,
                interactive: false,
                ready: false,
                turn,
                asked: None,
            },
        );
        Ok(id)
    }

    /// A load that never ends is told as failed.
    fn wait_for(&mut self, id: &str) -> u64 {
        self.turns += 1;
        let (wake, id, turn) = (self.wake.clone(), id.to_owned(), self.turns);
        std::thread::spawn(move || {
            std::thread::sleep(PANE_WAIT);
            let _ = wake.send_event(Wake::View(ViewEvent::PaneLate(id, turn)));
        });
        turn
    }

    fn layout(&self, items: &Value, main: &Window) -> Result<(), String> {
        let items = items
            .as_array()
            .filter(|items| items.len() <= MOST_PANES)
            .ok_or("Desktop workspace layout is invalid")?;
        for item in items {
            let pane = self
                .panes
                .get(&context_id(&item["contextId"])?)
                .ok_or("That desktop workspace slot is not open")?;
            let bounds = place(&item["bounds"], main)?;
            pane.webview
                .set_bounds(bounds)
                .and_then(|()| pane.webview.set_visible(item["visible"] == true))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// One desktop at a time takes the person's input: the others are given back, and have loaded so, before it does.
    fn take_over(&mut self, call: bridge::Call) -> Told {
        let wanted = match call.argument(0) {
            Value::Null => None,
            given => match context_id(given) {
                Ok(id) if self.panes.contains_key(&id) => Some(id),
                Ok(_) => return vec![call.failed("That desktop workspace slot is not open")],
                Err(why) => return vec![call.failed(&why)],
            },
        };
        let mut told = Vec::new();
        if let Some((_, earlier)) = self.promote.take() {
            told.push(earlier.answered(&json!(false)));
        }
        let given_back: Vec<String> = self
            .panes
            .iter()
            .filter(|(id, pane)| pane.interactive && Some(*id) != wanted.as_ref())
            .map(|(id, _)| id.clone())
            .collect();
        for id in given_back {
            told.extend(self.load(&id, false));
        }
        self.promote = Some((wanted, call));
        told.extend(self.go_on());
        told
    }

    fn go_on(&mut self) -> Told {
        if self.panes.values().any(|pane| !pane.ready) {
            return Vec::new();
        }
        match self.promote.take() {
            None => Vec::new(),
            Some((Some(id), call)) if self.panes.get(&id).is_some_and(|pane| !pane.interactive) => {
                let told = self.load(&id, true);
                self.promote = Some((Some(id), call));
                told
            }
            Some((_, call)) => vec![call.answered(&json!(true))],
        }
    }

    fn load(&mut self, id: &str, interactive: bool) -> Told {
        let turn = self.wait_for(id);
        let Some(pane) = self.panes.get_mut(id) else {
            return Vec::new();
        };
        let loading = pane
            .webview
            .url()
            .map_err(|error| error.to_string())
            .and_then(|url| pane_address(&url, interactive))
            .and_then(|url| {
                pane.webview
                    .load_url(url.as_str())
                    .map_err(|error| error.to_string())
            });
        if let Err(why) = loading {
            // One that did not go back to being looked at must not go on taking input.
            eprintln!("omb-shell: a Local VM desktop did not load: {why}");
            self.panes.remove(id);
            return vec![pane_script(id, "error", false, Some("load-failed"))];
        }
        (pane.interactive, pane.ready, pane.turn) = (interactive, false, turn);
        self.pane_told(id, "opening")
    }

    fn pane_loaded(&mut self, id: &str) -> Told {
        let Some(pane) = self.panes.get_mut(id) else {
            return Vec::new();
        };
        pane.ready = true;
        let state = pane_state(id, "ready", pane.interactive, None);
        let mut told: Told = pane
            .asked
            .take()
            .map(|call| call.answered(&state))
            .into_iter()
            .collect();
        told.extend(self.pane_told(id, "ready"));
        told.extend(self.go_on());
        told
    }

    fn pane_told(&self, id: &str, status: &str) -> Told {
        self.panes
            .get(id)
            .map(|pane| pane_script(id, status, pane.interactive, None))
            .into_iter()
            .collect()
    }

    fn close_pane(&mut self, id: &str, status: &str, main: &Window) -> Told {
        let Some(pane) = self.panes.remove(id) else {
            return Vec::new();
        };
        let code = (status == "error").then_some("load-failed");
        let mut told = Vec::new();
        if let Some(call) = &pane.asked {
            told.push(call.failed("The Local VM desktop did not load"));
        }
        told.push(pane_script(id, status, pane.interactive, code));
        if self
            .promote
            .as_ref()
            .is_some_and(|(wanted, _)| wanted.as_deref() == Some(id))
            && let Some((_, call)) = self.promote.take()
        {
            told.push(call.failed("That desktop workspace slot is not open"));
        }
        drop(pane);
        main.set_focus();
        told.extend(self.go_on());
        told
    }

    /// The main window's page is gone, and with it what these panes were laid over.
    pub fn page_left(&mut self) {
        self.panes.clear();
        self.promote = None;
    }
}

fn viewer_told(open: bool, context: Option<&str>) -> String {
    bridge::tell("viewer", &json!({ "open": open, "contextId": context }))
}

fn pane_state(id: &str, status: &str, interactive: bool, code: Option<&str>) -> Value {
    let mut state = json!({
        "contextId": id, "open": !matches!(status, "closed" | "error"),
        "status": status, "interactive": interactive,
    });
    if let Some(code) = code {
        state["code"] = json!(code);
    }
    state
}

fn pane_script(id: &str, status: &str, interactive: bool, code: Option<&str>) -> String {
    bridge::tell("pane", &pane_state(id, status, interactive, code))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{app_size, context_id, desktop_address, pane_address, within};

    #[test]
    fn shows_only_desktops_over_https_or_on_this_computer() {
        for sound in [
            "https://desk.example/vnc?x=1#password=p",
            "http://127.0.0.1:6080/vnc.html",
            "http://[::1]:6080/",
        ] {
            assert!(desktop_address(sound).is_ok(), "{sound}");
        }
        for odd in [
            "",
            "http://desk.example/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://u:p@desk.example/",
            &format!("https://a.example/{}", "x".repeat(16_384)),
        ] {
            assert!(desktop_address(odd).is_err(), "{odd}");
        }
    }

    #[test]
    fn a_local_desktop_is_looked_at_until_taken_over() {
        let given =
            "http://127.0.0.1:6080/vnc.html?a=1&view_only=false#password=p%26q&view_only=false";
        let viewed = pane_address(given, false).unwrap();
        assert_eq!(
            viewed.as_str(),
            "http://127.0.0.1:6080/vnc.html?a=1&view_only=true#password=p%26q"
        );
        assert_eq!(
            pane_address(viewed.as_str(), true).unwrap().query(),
            Some("a=1&view_only=false")
        );
        assert!(pane_address("https://desk.example/", false).is_err());
    }

    #[test]
    fn an_app_opens_at_its_last_size_and_at_the_usual_one_first() {
        let kept = json!({ "a": { "width": 900, "height": 10 }, "b": 7 });
        let kept = kept.as_object().unwrap();
        assert_eq!(app_size(kept, "a"), (900.0, 360.0));
        assert_eq!(app_size(kept, "b"), (1100.0, 760.0));
        assert_eq!(app_size(kept, "never opened"), (1100.0, 760.0));
    }

    #[test]
    fn a_pane_stays_inside_the_window() {
        let size = (1000.0, 700.0);
        let bounds =
            |x, y, width, height| json!({ "x": x, "y": y, "width": width, "height": height });
        assert_eq!(
            within(&bounds(10.4, 20.0, 300.0, 200.0), size),
            Ok((10.0, 20.0, 300.0, 200.0))
        );
        assert_eq!(
            within(&bounds(-5.0, 650.0, 5000.0, 200.0), size),
            Ok((0.0, 650.0, 1000.0, 50.0))
        );
        for odd in [
            bounds(0.0, 0.0, 0.0, 10.0),
            json!({ "x": 0 }),
            json!(null),
            json!({ "x": "0", "y": 0, "width": 1, "height": 1 }),
        ] {
            assert!(within(&odd, size).is_err(), "{odd}");
        }
        assert!(context_id(&json!("vm:a-1_b")).is_ok());
        assert!(context_id(&json!("a b")).is_err() && context_id(&json!(null)).is_err());
    }
}
