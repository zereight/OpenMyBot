mod account;
mod app_links;
mod approvals;
mod awake;
mod bots_browser;
mod bridge;
mod bundle;
mod channel;
mod computer;
mod desktop;
mod folders;
mod keychain;
mod links;
mod login_item;
mod menu;
mod microphone;
mod notifications;
mod own_window;
mod page_settings;
mod phone_link;
mod phone_settings;
mod point;
mod prefs;
mod relay_token;
mod safe_storage;
mod saved_keys;
mod serve;
mod server;
mod speech;
mod tailnet;
mod talk;
mod updater;
mod views;
mod window_place;

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rfd::{MessageDialog, MessageLevel};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Window, WindowBuilder},
};
use wry::{
    BackgroundThrottlingPolicy, DragDropEvent, NewWindowResponse, PageLoadEvent, WebViewBuilder,
};

use awake::Awake;
use channel::Arrivals;
use desktop::Desktop;
use notifications::Notifications;
use own_window::OwnWindow;
use point::Point;
use prefs::Prefs;
use server::Server;
use speech::Speech;
use views::{ViewEvent, Views};

const USAGE: &str = "usage: omb-shell --server <dist-server/index.js> --ui <dist> [--port 8799] [--node node] [--user-data <dir>]\n       omb-shell --rust-server <omb-server> --pi-extension <file> [--browser <file>] --ui <dist> [--port 8799] [--user-data <dir>]";

enum Wake {
    ServerExited(Option<i32>),
    Asked(bridge::Call),
    Answered(String),
    NotificationClicked(Option<(String, String)>),
    MenuChosen(menu::Chosen),
    View(ViewEvent),
    TalkPressed,
    TalkLoaded(u64),
    TalkDrawn(u64, f64),
    TalkFaded,
    Pointer(point::Heard),
    AppTitled(String, String),
    LeftApp,
    Loaded,
    LookForWindow,
}

enum Serves {
    Node(PathBuf),
    Ported {
        program: PathBuf,
        extension: PathBuf,
        browser: Option<PathBuf>,
    },
}

struct Args {
    server: Serves,
    ui: PathBuf,
    port: u16,
    node: PathBuf,
    user_data: PathBuf,
    home: PathBuf,
}

fn args(resources: Option<&Path>) -> Result<Args, String> {
    let bundled = |name: &str| resources.map(|folder| folder.join(name));
    let mut server = bundled("server/desktop-entry.mjs");
    let mut ui = bundled("ui");
    let mut node = bundled("node").unwrap_or_else(|| PathBuf::from("node"));
    let mut port = 8799;
    let mut user_data = None;
    // An app packaged for Pi alone ships no Node server (scripts/package-rust-shell.mjs --rust-server).
    let mut ported = bundled("omb-server").filter(|program| program.exists());
    let mut extension = bundled("pi-extension.ts");
    let mut browser = bundled("browser-desk.mjs").filter(|program| program.exists());
    let mut given = std::env::args().skip(1);
    while let Some(flag) = given.next() {
        let value = given
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--server" => server = Some(PathBuf::from(value)),
            "--rust-server" => ported = Some(PathBuf::from(value)),
            "--pi-extension" => extension = Some(PathBuf::from(value)),
            "--browser" => browser = Some(PathBuf::from(value)),
            "--ui" => ui = Some(PathBuf::from(value)),
            "--port" => {
                port = value
                    .parse()
                    .map_err(|_| format!("--port takes a port number, not {value}"))?
            }
            "--node" => node = PathBuf::from(value),
            "--user-data" => user_data = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}\n{USAGE}")),
        }
    }
    let present = |path: Option<PathBuf>, flag: &str| {
        let path = path.ok_or_else(|| format!("{flag} is required\n{USAGE}"))?;
        std::fs::canonicalize(&path).map_err(|error| format!("{flag} {}: {error}", path.display()))
    };
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    Ok(Args {
        server: match ported {
            Some(program) => Serves::Ported {
                program: present(Some(program), "--rust-server")?,
                extension: present(extension, "--pi-extension")?,
                browser: browser
                    .map(|program| present(Some(program), "--browser"))
                    .transpose()?,
            },
            None => Serves::Node(present(server, "--server")?),
        },
        ui: present(ui, "--ui")?,
        port,
        node,
        user_data: user_data
            .unwrap_or_else(|| home.join("Library/Application Support/openmausbot")),
        home,
    })
}

fn fail(message: String) -> ! {
    eprintln!("omb-shell: {message}");
    if bundle::resources().is_some() {
        MessageDialog::new()
            .set_level(MessageLevel::Error)
            .set_title("OpenMyBot could not run")
            .set_description(message)
            .show();
    }
    std::process::exit(1)
}

/// What the desktop app tells its server about the files it ships with. Called before any thread is started.
fn name_resources(resources: &Path, args: &Args) {
    let set = [
        (
            "OMB_APP_VERSION",
            bundle::version().unwrap_or_default().into(),
        ),
        ("OMB_HOST_LOCALE", bundle::locale().into()),
        ("OMB_RESOURCES_PATH", resources.to_owned()),
        ("OMB_SKILLS_DIR", resources.join("skills")),
        (
            "OMB_SERVER_COMPILE_CACHE",
            args.user_data.join("server-compile-cache"),
        ),
    ];
    for (name, value) in set {
        unsafe { std::env::set_var(name, value) };
    }
    if Prefs::of(&args.user_data).usage_data_refused() {
        unsafe { std::env::set_var("OMB_USAGE_DATA_OPTED_OUT", "1") };
    }
}

const ZOOM: std::ops::RangeInclusive<f64> = 0.5..=3.0;

fn zoom_to(webview: &wry::WebView, zoom: &mut f64, by: f64) {
    *zoom = (*zoom + by).clamp(*ZOOM.start(), *ZOOM.end());
    if let Err(error) = webview.zoom(*zoom) {
        eprintln!("omb-shell: could not zoom: {error}");
    }
}

fn reset_saved_keys(server: &Server, window: &Window) -> &'static str {
    if !server.saved_keys_unreadable() {
        return "readable";
    }
    let question = "Reset the saved keys? The keys that cannot be read are set aside, and the app opens again without them.";
    if !bridge::confirm(window, question) {
        return "cancelled";
    }
    match server.set_saved_keys_aside() {
        Ok(()) => "reset",
        Err(error) => {
            eprintln!("omb-shell: the saved keys were not set aside: {error}");
            "failed"
        }
    }
}

fn reveal(window: &Window) {
    window.set_visible(true);
    window.set_minimized(false);
    window.set_focus();
}

/// WebKit's own low-memory mode for its page processes: garbage is collected sooner. macOS hands a variable with this
/// prefix to them, but only from the environment this process was started with, so the shell starts itself again with it.
/// `LSEnvironment` in Info.plist would do, but macOS 27 refuses to open an app that has it.
fn keep_pages_small() {
    const LOW_MEMORY: &str = "__XPC_JSC_forceMiniVMMode";
    if std::env::var_os(LOW_MEMORY).is_some() {
        return;
    }
    let again = std::env::current_exe().map(|own| {
        Command::new(own)
            .args(std::env::args_os().skip(1))
            .env(LOW_MEMORY, "1")
            .exec()
    });
    let (Ok(error) | Err(error)) = again;
    eprintln!("omb-shell: pages run without the low-memory mode: {error}");
}

fn main() {
    keep_pages_small();
    let resources = bundle::resources();
    let args = args(resources.as_deref()).unwrap_or_else(|message| fail(message));
    if let Some(resources) = &resources {
        let log = bundle::logs(&args.home).join("server.log");
        if let Err(error) = bundle::print_into(&log) {
            fail(format!("could not write {}: {error}", log.display()));
        }
        name_resources(resources, &args);
    }
    let event_loop = EventLoopBuilder::<Wake>::with_user_event().build();

    let own_window = OwnWindow::default();
    let look_again = event_loop.create_proxy();
    let made_by_window = {
        let own_window = own_window.clone();
        move |connection: &_| {
            own_window.made(connection, || {
                let _ = look_again.send_event(Wake::LookForWindow);
            })
        }
    };
    let data_dir = std::env::var_os("OMB_DATA_DIR")
        .map_or_else(|| args.home.join(".openmausbot"), PathBuf::from);
    let wake = event_loop.create_proxy();
    let ended = move |code| {
        let _ = wake.send_event(Wake::ServerExited(code));
    };
    let taken = |error: std::io::Error| -> ! {
        fail(if error.kind() == std::io::ErrorKind::AddrInUse {
            format!(
                "Another OpenMyBot is open, or another program uses its port ({error}). Quit OpenMausBot.app (Cmd+Q), then open this app again."
            )
        } else {
            format!("could not listen: {error}")
        })
    };
    let server = match &args.server {
        Serves::Node(entry) => {
            let arrivals =
                Arrivals::bind(args.port, made_by_window).unwrap_or_else(|error| taken(error));
            Server::start(
                &args.node,
                entry,
                &args.ui,
                &args.user_data,
                &args.home,
                arrivals,
                ended,
            )
        }
        Serves::Ported {
            program,
            extension,
            browser,
        } => {
            drop(
                std::net::TcpListener::bind(("127.0.0.1", args.port))
                    .unwrap_or_else(|error| taken(error)),
            );
            Server::start_ported(
                program,
                extension,
                browser.as_deref(),
                &data_dir,
                &args.ui,
                &args.user_data,
                args.port,
                ended,
            )
        }
    }
    .unwrap_or_else(|error| fail(format!("could not start the server: {error}")));
    let stop_and_fail = |message: String| -> ! {
        server.stop();
        fail(message)
    };

    let mut signals =
        Signals::new([SIGINT, SIGTERM]).unwrap_or_else(|error| stop_and_fail(error.to_string()));
    let stopped = server.clone();
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            stopped.stop();
            std::process::exit(0);
        }
    });

    server
        .wait_until_listening()
        .unwrap_or_else(|message| stop_and_fail(message));

    let clicked = event_loop.create_proxy();
    let notifications = resources.is_some().then(|| {
        let clicked = std::sync::Mutex::new(clicked);
        Notifications::of_this_app(Box::new(move |about| {
            let clicked = clicked.lock().unwrap_or_else(|held| held.into_inner());
            let _ = clicked.send_event(Wake::NotificationClicked(about));
        }))
    });
    let phone_link = resources.as_deref().and_then(|resources| {
        server.open_phone_link(
            &args.node,
            &resources.join("companion/index.js"),
            &args.home,
        )
    });
    let phone_link = resources
        .as_deref()
        .zip(phone_link)
        .map(|(resources, link)| {
            let version = bundle::version().unwrap_or_default();
            let account = server.account(
                &args.node,
                &resources.join("shell-tools"),
                version,
                link.clone(),
            );
            (link, account)
        });
    let speech = resources.as_deref().and_then(Speech::of_app);
    let updating = std::sync::Mutex::new(event_loop.create_proxy());
    let updater = resources.as_deref().and_then(|resources| {
        updater::Updater::of_app(resources, move |state| {
            let updating = updating.lock().unwrap_or_else(|held| held.into_inner());
            let _ = updating.send_event(Wake::Answered(bridge::tell("updater", &state)));
        })
    });
    let desktop = resources.as_deref().map(|resources| Desktop {
        approvals: server.approvals.clone(),
        awake: Awake::start(&args.user_data, server.origin()),
        prefs: Prefs::of(&args.user_data),
        server: server.clone(),
        updater: updater.clone(),
        node: args.node.clone(),
        tools: resources.join("shell-tools"),
        user_data: args.user_data.clone(),
        logs: bundle::logs(&args.home),
    });
    let chosen = event_loop.create_proxy();
    let chosen = std::sync::Mutex::new(chosen);
    let menu = menu::install(move |item| {
        let chosen = chosen.lock().unwrap_or_else(|held| held.into_inner());
        let _ = chosen.send_event(Wake::MenuChosen(item));
    })
    .unwrap_or_else(|error| stop_and_fail(error.to_string()));
    let window = WindowBuilder::new()
        .with_title("OpenMyBot")
        .with_visible(false)
        .build(&event_loop)
        .unwrap_or_else(|error| stop_and_fail(error.to_string()));
    window_place::restore(&window, &args.user_data);
    window.set_visible(true);
    let origin = server.origin();
    let wake = event_loop.create_proxy();
    let app = origin.clone();
    let listening = speech.clone();
    let builder = WebViewBuilder::new().with_on_page_load_handler(move |event, url| {
        if let (PageLoadEvent::Started, Some(speech)) = (&event, &listening) {
            speech.stop();
        }
        if matches!(event, PageLoadEvent::Started) && !links::within(&app, &url) {
            let _ = wake.send_event(Wake::LeftApp);
        }
        if matches!(event, PageLoadEvent::Finished) && links::within(&app, &url) {
            let _ = wake.send_event(Wake::Loaded);
        }
    });
    let builder = builder.with_new_window_req_handler(|url, _| {
        let opened = links::external_web_url(&url)
            .ok_or_else(|| "refused to open a link that is not a web address".to_owned())
            .and_then(|url| bridge::open(&url));
        if let Err(message) = opened {
            eprintln!("omb-shell: {message}");
        }
        NewWindowResponse::Deny
    });
    let mut talk_box = resources
        .as_deref()
        .filter(|_| speech.is_some())
        .and_then(|resources| talk::TalkBox::from(&resources.join("shell-tools")));
    let mut talk_key = talk_box.as_ref().and_then(|_| {
        talk::TalkKey::install(Prefs::of(&args.user_data), event_loop.create_proxy())
            .inspect_err(|error| eprintln!("omb-shell: no talk shortcut: {error}"))
            .ok()
    });
    let page_settings = resources
        .as_deref()
        .and_then(|_| page_settings::to_bring(&args.user_data));
    let mut point = resources
        .as_deref()
        .and_then(|resources| Point::of_app(resources, &origin, event_loop.create_proxy()));
    let told_of_app = desktop.as_ref().map(|desktop| {
        let mut told = desktop.prefs.for_the_page();
        told["version"] = serde_json::json!(bundle::version());
        told["updates"] = updater.is_some().into();
        let words = desktop.words();
        told["talk"] = talk_key
            .as_ref()
            .zip(words.as_ref())
            .map(|(key, words)| desktop.talk(&data_dir, words, &key.state()))
            .into();
        told["point"] = point
            .as_ref()
            .zip(words.as_ref())
            .map(|(point, words)| point.told(words))
            .into();
        told
    });
    let wake = event_loop.create_proxy();
    let app = origin.clone();
    let builder = builder
        .with_background_throttling(BackgroundThrottlingPolicy::Disabled)
        .with_initialization_script(bridge::script(
            &origin,
            told_of_app.as_ref(),
            speech.is_some(),
            phone_link.is_some(),
            page_settings.as_ref(),
        ))
        .with_ipc_handler(move |request| {
            let from = request.uri().to_string();
            if !links::within(&app, &from) {
                eprintln!("omb-shell: refused a call from {from}");
                return;
            }
            match bridge::Call::parse(request.body()) {
                Some(call) => drop(wake.send_event(Wake::Asked(call))),
                None => heard(request.body()),
            }
        });
    let dragged = event_loop.create_proxy();
    let builder = builder.with_drag_drop_handler(move |event| {
        if let DragDropEvent::Enter { paths, .. } = event {
            let told = bridge::tell("dropping", &serde_json::json!(paths));
            let _ = dragged.send_event(Wake::Answered(told));
        }
        false
    });
    #[cfg(feature = "probe")]
    let builder = probe(builder);
    let webview = builder
        .build(&window)
        .unwrap_or_else(|error| stop_and_fail(error.to_string()));

    let earlier_sessions = webview
        .cookies()
        .unwrap_or_else(|error| stop_and_fail(error.to_string()));
    for session in earlier_sessions {
        if session.domain() == Some("127.0.0.1") {
            webview
                .delete_cookie(&session)
                .unwrap_or_else(|error| stop_and_fail(error.to_string()));
        }
    }
    if let Some(token) = &server.window_token {
        let cookie = wry::cookie::Cookie::build(("omb_window", token.as_str()))
            .domain("127.0.0.1")
            .path("/")
            .http_only(true)
            .build();
        webview
            .set_cookie(&cookie)
            .unwrap_or_else(|error| stop_and_fail(error.to_string()));
    }
    own_window
        .look(&webview)
        .and_then(|()| webview.load_url(&origin).map_err(|error| error.to_string()))
        .unwrap_or_else(|message| stop_and_fail(message));

    let mut exit_code = 0;
    let (mut opens_again, mut loaded, mut zoom) = (false, false, 1.0);
    let mut links: Vec<String> = Vec::new();
    let own_wake = event_loop.create_proxy();
    let mut views = Views::new(
        origin.clone(),
        args.user_data.clone(),
        event_loop.create_proxy(),
    );
    let answers = event_loop.create_proxy();
    event_loop.run(move |event, target, control_flow| {
        let _ = &menu;
        let run = |script: &str| {
            if let Err(error) = webview.evaluate_script(script) {
                eprintln!("omb-shell: could not reach the page: {error}");
            }
        };
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                window_id,
                ref event,
                ..
            } if window_id != window.id() => {
                views
                    .window_event(window_id, event)
                    .iter()
                    .for_each(|script| run(script));
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window.fullscreen().is_some() {
                    window.set_fullscreen(None);
                } else {
                    window_place::keep(&window, &args.user_data);
                    window.set_visible(false);
                    if let Some(speech) = &speech {
                        speech.stop();
                    }
                }
            }
            Event::Reopen { .. } => reveal(&window),
            Event::UserEvent(Wake::NotificationClicked(about)) => {
                reveal(&window);
                if let Some(about) = about {
                    run(&bridge::notification_opened(&about));
                }
            }
            Event::UserEvent(Wake::Asked(call)) if call.saves_key().is_some() => {
                let (server, answers) = (server.clone(), answers.clone());
                std::thread::spawn(move || {
                    let saved = call.saves_key().map(|(name, value, options)| {
                        server
                            .save_key(name, value, options)
                            .map_err(|refused| (refused.name, refused.message))
                    });
                    if let Some(saved) = saved {
                        let _ = answers.send_event(Wake::Answered(call.key_saved(saved)));
                    }
                });
            }
            Event::UserEvent(Wake::Asked(call))
                if notifications.as_ref().is_some_and(|notifications| {
                    let answers = answers.clone();
                    call.asks_notifications(notifications, move |script| {
                        let _ = answers.send_event(Wake::Answered(script));
                    })
                }) => {}
            Event::UserEvent(Wake::Asked(call))
                if phone_link.as_ref().is_some_and(|(link, account)| {
                    let answers = answers.clone();
                    call.asks_phone_link((link, account), move |script| {
                        let _ = answers.send_event(Wake::Answered(script));
                    })
                }) => {}
            Event::UserEvent(Wake::Asked(call))
                if call.starts_listening(speech.as_ref(), {
                    let answers = answers.clone();
                    move |script| {
                        let _ = answers.send_event(Wake::Answered(script));
                    }
                }) => {}
            Event::UserEvent(Wake::Asked(call)) => {
                let call = match views.answer(call, &window, target) {
                    Ok(told) => return told.iter().for_each(|script| run(script)),
                    Err(call) => call,
                };
                if let Some(told) = point.as_mut().and_then(|point| point.answer(&call)) {
                    return run(&told);
                }
                let answers = answers.clone();
                let answered = move |script| {
                    let _ = answers.send_event(Wake::Answered(script));
                };
                match (call.name(), &desktop) {
                    ("talkPanel", _) => {
                        if let Some(talk_box) = &mut talk_box {
                            talk_box.render(call.argument(0).clone(), target, &own_wake);
                        }
                        run(&call.answered(&serde_json::Value::Null));
                    }
                    ("closeTalkPanel", _) => {
                        if let Some(talk_box) = &mut talk_box {
                            talk_box.close(&own_wake);
                        }
                        run(&call.answered(&serde_json::Value::Null));
                    }
                    ("showWindow", _) => {
                        reveal(&window);
                        run(&call.answered(&serde_json::Value::Null));
                    }
                    ("talkShortcut" | "setTalkShortcut", _) if talk_key.is_some() => {
                        let changes = call.name() == "setTalkShortcut";
                        let told = talk_key.as_mut().map(|key| {
                            if changes {
                                key.set(call.argument(0))
                            } else {
                                Ok(key.state())
                            }
                        });
                        match told {
                            Some(Err(why)) => run(&call.failed(&why)),
                            told => run(&call.answered(&told.and_then(Result::ok).into())),
                        }
                    }
                    ("installUpdate", Some(_)) => {
                        let app = resources.as_deref().and_then(bundle::app);
                        let handed = updater
                            .as_ref()
                            .zip(app)
                            .map(|(updater, app)| updater.install(app));
                        match handed.unwrap_or(Ok(false)) {
                            Ok(quits) => {
                                run(&call.answered(&serde_json::Value::Null));
                                if quits {
                                    *control_flow = ControlFlow::Exit;
                                }
                            }
                            Err(why) => run(&call.failed(&why)),
                        }
                    }
                    ("relaunch", Some(_)) => {
                        answered(call.answered(&true.into()));
                        opens_again = true;
                        *control_flow = ControlFlow::Exit;
                    }
                    ("resetSavedKeys", Some(_)) => {
                        let outcome = reset_saved_keys(&server, &window);
                        answered(call.answered(&outcome.into()));
                        if outcome == "reset" {
                            opens_again = true;
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                    (_, desktop) => match (call.answer(&window, speech.as_ref()), desktop) {
                        (Some(script), _) => run(&script),
                        (None, Some(desktop)) => call.asks_desktop(desktop, &window, answered),
                        (None, None) => run(&call.refused()),
                    },
                }
            }
            Event::UserEvent(Wake::Answered(script)) => run(&script),
            Event::UserEvent(Wake::Loaded) => {
                views.page_left();
                if let Some(talk_box) = &mut talk_box {
                    talk_box.close(&own_wake);
                }
                loaded = true;
                for script in links.drain(..) {
                    run(&script);
                }
            }
            Event::UserEvent(Wake::MenuChosen(item)) => match item {
                menu::Chosen::Settings => {
                    reveal(&window);
                    run(&bridge::tell("settings", &"general".into()));
                }
                menu::Chosen::Reload => run("location.reload()"),
                menu::Chosen::ZoomIn => zoom_to(&webview, &mut zoom, 0.1),
                menu::Chosen::ZoomOut => zoom_to(&webview, &mut zoom, -0.1),
                menu::Chosen::ActualSize => {
                    let back = 1.0 - zoom;
                    zoom_to(&webview, &mut zoom, back);
                }
            },
            Event::UserEvent(Wake::TalkPressed) => {
                run(&bridge::tell("talkPress", &serde_json::Value::Null));
            }
            Event::UserEvent(Wake::TalkLoaded(turn)) => {
                if let Some(talk_box) = &mut talk_box {
                    talk_box.loaded(turn, &own_wake);
                }
            }
            Event::UserEvent(Wake::TalkDrawn(turn, height)) => {
                if let Some(talk_box) = &talk_box {
                    talk_box.drawn(turn, height);
                }
            }
            Event::UserEvent(Wake::TalkFaded) => talk::faded(),
            Event::UserEvent(Wake::Pointer(heard)) => {
                if let Some(script) = point.as_ref().and_then(|point| point.heard(heard)) {
                    run(&script);
                }
            }
            Event::UserEvent(Wake::AppTitled(id, title)) => views.titled(&id, &title),
            Event::UserEvent(Wake::View(event)) => {
                let (told, chat) = views.heard(event, &window);
                told.iter().for_each(|script| run(script));
                if let Some(app_links::Link::Chat(link)) = chat {
                    reveal(&window);
                    run(&bridge::tell("chatLink", &link.into()));
                }
            }
            Event::Opened { urls } => {
                for link in urls.iter().filter_map(|url| app_links::read(url.as_str())) {
                    if let app_links::Link::AppWindow(id) = &link {
                        if let Err(error) = views.open_app(id, target) {
                            eprintln!("omb-shell: an app's window did not open: {error}");
                        }
                        continue;
                    }
                    reveal(&window);
                    let script = match link {
                        app_links::Link::AppWindow(_) => continue,
                        app_links::Link::Chat(link) => bridge::tell("chatLink", &link.into()),
                        app_links::Link::Package(url) => bridge::tell("package", &url.into()),
                    };
                    if loaded {
                        run(&script);
                    } else {
                        links.push(script);
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(false),
                ..
            } => window_place::keep(&window, &args.user_data),
            Event::UserEvent(Wake::LeftApp) => {
                eprintln!("omb-shell: the window left the app; returning to it");
                if let Err(error) = webview.load_url(&origin) {
                    eprintln!("omb-shell: could not return to the app: {error}");
                    exit_code = 1;
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(Wake::LookForWindow) => {
                if let Err(why) = own_window.look(&webview) {
                    eprintln!("omb-shell: {why}");
                }
            }
            Event::UserEvent(Wake::ServerExited(code)) => {
                eprintln!("omb-shell: the server exited ({code:?})");
                exit_code = 1;
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                window_place::keep(&window, &args.user_data);
                server.stop();
                drop(point.take());
                if opens_again
                    && let Some(app) = resources.as_deref().and_then(bundle::app)
                    && let Err(error) = desktop::open_again(app)
                {
                    eprintln!("omb-shell: could not open again: {error}");
                }
                std::process::exit(exit_code);
            }
            _ => {}
        }
    });
}

#[cfg(feature = "probe")]
fn heard(body: &str) {
    println!("{body}");
    if body == "close" {
        let app: objc2::rc::Retained<objc2::runtime::AnyObject> =
            unsafe { objc2::msg_send![objc2::class!(NSApplication), sharedApplication] };
        let windows: objc2::rc::Retained<objc2::runtime::AnyObject> =
            unsafe { objc2::msg_send![&*app, windows] };
        let window: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> =
            unsafe { objc2::msg_send![&*windows, firstObject] };
        if let Some(window) = window {
            let _: () = unsafe {
                objc2::msg_send![&*window, performClose: None::<&objc2::runtime::AnyObject>]
            };
        }
    }
}

#[cfg(not(feature = "probe"))]
fn heard(_body: &str) {
    eprintln!("omb-shell: the page sent something that is not a call");
}

#[cfg(feature = "probe")]
fn probe(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    let Ok(path) = std::env::var("OMB_SHELL_PROBE") else {
        return builder;
    };
    let script = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| fail(format!("OMB_SHELL_PROBE {path}: {error}")));
    builder.with_initialization_script(script)
}
