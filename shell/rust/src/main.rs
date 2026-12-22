mod awake;
mod bridge;
mod bundle;
mod channel;
mod computer;
mod keychain;
mod links;
mod menu;
mod microphone;
mod notifications;
mod own_window;
mod phone_link;
mod phone_settings;
mod relay_token;
mod safe_storage;
mod saved_keys;
mod server;
mod speech;
mod tailnet;

use std::path::{Path, PathBuf};

use rfd::{MessageDialog, MessageLevel};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Window, WindowBuilder},
};
use wry::{BackgroundThrottlingPolicy, NewWindowResponse, PageLoadEvent, WebViewBuilder};

use channel::Arrivals;
use notifications::Notifications;
use own_window::OwnWindow;
use server::Server;
use speech::Speech;

const USAGE: &str = "usage: omb-shell --server <dist-server/index.js> --ui <dist> [--port 8799] [--node node] [--user-data <dir>]";

enum Wake {
    ServerExited(Option<i32>),
    Asked(bridge::Call),
    Answered(String),
    NotificationClicked(Option<(String, String)>),
    LeftApp,
    LookForWindow,
}

struct Args {
    server: PathBuf,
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
    let mut given = std::env::args().skip(1);
    while let Some(flag) = given.next() {
        let value = given
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--server" => server = Some(PathBuf::from(value)),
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
        server: present(server, "--server")?,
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
}

fn reveal(window: &Window) {
    window.set_visible(true);
    window.set_minimized(false);
    window.set_focus();
}

fn main() {
    let resources = bundle::resources();
    let args = args(resources.as_deref()).unwrap_or_else(|message| fail(message));
    if let Some(resources) = &resources {
        let log = bundle::log_file(&args.home);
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
    let arrivals = Arrivals::bind(args.port, made_by_window)
        .unwrap_or_else(|error| {
            fail(if error.kind() == std::io::ErrorKind::AddrInUse {
                format!("Another OpenMyBot is open, or another program uses its port ({error}). Quit OpenMausBot (Cmd+Q), then open this app again.")
            } else {
                format!("could not listen: {error}")
            })
        });
    if let Err(error) = awake::hold(&args.user_data) {
        eprintln!("omb-shell: could not keep this computer awake: {error}");
    }
    let wake = event_loop.create_proxy();
    let server = Server::start(
        &args.node,
        &args.server,
        &args.ui,
        &args.user_data,
        &args.home,
        arrivals,
        move |code| {
            let _ = wake.send_event(Wake::ServerExited(code));
        },
    )
    .unwrap_or_else(|error| fail(format!("could not start {}: {error}", args.node.display())));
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
    let speech = resources.as_deref().and_then(Speech::of_app);
    let menu = menu::install().unwrap_or_else(|error| stop_and_fail(error.to_string()));
    let window = WindowBuilder::new()
        .with_title("OpenMyBot")
        .with_inner_size(LogicalSize::new(1440.0, 900.0))
        .build(&event_loop)
        .unwrap_or_else(|error| stop_and_fail(error.to_string()));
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
    let wake = event_loop.create_proxy();
    let app = origin.clone();
    let builder = builder
        .with_background_throttling(BackgroundThrottlingPolicy::Disabled)
        .with_initialization_script(bridge::script(
            &origin,
            notifications.is_some(),
            speech.is_some(),
            phone_link.is_some(),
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
    own_window
        .look(&webview)
        .and_then(|()| webview.load_url(&origin).map_err(|error| error.to_string()))
        .unwrap_or_else(|message| stop_and_fail(message));

    let mut exit_code = 0;
    let answers = event_loop.create_proxy();
    event_loop.run(move |event, _, control_flow| {
        let _ = (&window, &webview, &menu);
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if window.fullscreen().is_some() {
                    window.set_fullscreen(None);
                } else {
                    window.set_visible(false);
                    if let Some(speech) = &speech {
                        speech.stop();
                    }
                }
            }
            Event::Reopen { .. } => reveal(&window),
            Event::UserEvent(Wake::NotificationClicked(about)) => {
                reveal(&window);
                if let Some(about) = about
                    && let Err(error) =
                        webview.evaluate_script(&bridge::notification_opened(&about))
                {
                    eprintln!("omb-shell: could not open the notification's thread: {error}");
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
                if phone_link.as_ref().is_some_and(|phone_link| {
                    let answers = answers.clone();
                    call.asks_phone_link(phone_link, move |script| {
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
                if let Err(error) = webview.evaluate_script(&call.answer(&window, speech.as_ref()))
                {
                    eprintln!("omb-shell: could not answer the page: {error}");
                }
            }
            Event::UserEvent(Wake::Answered(script)) => {
                if let Err(error) = webview.evaluate_script(&script) {
                    eprintln!("omb-shell: could not answer the page: {error}");
                }
            }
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
                server.stop();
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
