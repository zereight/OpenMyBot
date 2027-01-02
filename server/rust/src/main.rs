#[macro_use]
mod log;

mod about;
mod access;
mod admission;
mod agents;
mod app_docs;
mod apps;
mod asides;
mod attachments;
mod automations;
mod backup;
mod board;
mod bot_edit;
mod browser;
mod changes;
mod check_work;
mod cjk;
mod commands;
mod context;
mod engine;
mod envelope;
mod events;
mod explain;
mod fields;
mod first_start;
mod followups;
mod goals;
mod held;
mod history;
mod inbox;
mod jobs;
mod korean_numbers;
mod lease;
mod leftovers;
mod limits;
mod lines;
mod live_step;
mod main_thread;
mod mcp;
mod media;
mod memory;
mod memory_notes;
mod messages;
mod missed_rules;
mod new_bot;
mod notes;
mod notifications;
mod own_automations;
mod page_folder;
mod pages;
mod passed_files;
mod peer;
mod pi_app;
mod pi_models;
mod preflight;
mod programs;
mod progress;
mod prompt;
mod pull_request;
mod put_back;
mod questions;
mod reactions;
mod recall;
mod replies;
mod reply;
mod roster;
mod routes;
mod routines;
mod runner;
mod schedule;
mod search;
mod sessions;
mod settings;
mod skill_tools;
mod skills;
mod skills_page;
mod startup;
mod stored;
mod suggestions;
mod team;
mod teammates;
mod tidy;
mod tool_text;
mod turns;
mod unfinished;
mod usage_limit;
mod voice;
mod waits;
mod way;
mod way_sources;
mod webhooks;
mod widget;
mod widgets;
mod work;

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::access::Gate;
use crate::asides::Sides;
use crate::board::Board;
use crate::browser::Browser;
use crate::events::Events;
use crate::goals::Goals;
use crate::lease::Lease;
use crate::memory::Memory;
use crate::messages::Messages;
use crate::pages::Pages;
use crate::roster::Roster;
use crate::routes::Server;
use crate::runner::Runner;
use crate::sessions::{Sessions, cookie_name};
use crate::turns::Turns;
use crate::way::Ways;
use crate::webhooks::Webhooks;

const HELP: &str = "Usage: omb-server --data <folder> --port <number> --pages <folder> [--own] [--pi-extension <file>] [--browser <file>] [--gate <file>] [--window-token-stdin]

Answers the routes ported so far on 127.0.0.1 from an OpenMyBot data folder.
Any other route answers 501.

  --data <folder>   The data folder (what OMB_DATA_DIR names for the Node server).
  --port <number>   The port to listen on.
  --pages <folder>  The built app (dist in a checkout).
  --own             Take the folder's lease, as the Node server does, and answer the ported writes; a folder that
                    is not there yet or is empty is made ready. Refused while another server has it. Without this
                    nothing in the folder changes.
  --pi-extension <file>
                    The extension every Pi turn loads (server/drivers/pi-mcp-extension.ts in a checkout). Without
                    it no turn runs.
  --browser <file>  The program that drives the bots' browsers (dist-server/browser-desk.js), started with the Node
                    on the PATH at the first use of one. Without it bots have no browser.
  --gate <file>     omb-gate (gate/rust), through which bots reach the MCP servers the owner added. The one beside
                    this program when it is not given; without either, bots have none of those servers.
  --window-token-stdin
                    Read a secret from the first line of standard input; the page that sends it back as the
                    omb_window cookie is the owner's. For the desktop shell's window.
  --help            Show this help.";

struct Arguments {
    data: PathBuf,
    port: u16,
    pages: PathBuf,
    own: bool,
    pi_extension: Option<PathBuf>,
    browser: Option<PathBuf>,
    gate: Option<PathBuf>,
    window_token: bool,
}

fn arguments(mut words: impl Iterator<Item = String>) -> Result<Option<Arguments>, String> {
    let (mut data, mut port, mut pages) = (None, None, None);
    let (mut pi_extension, mut browser) = (None, None);
    let beside = std::env::current_exe().ok();
    let beside = beside.map(|program| program.with_file_name("omb-gate"));
    let mut gate = beside.filter(|gate| gate.exists());
    let (mut own, mut window_token) = (false, false);
    while let Some(word) = words.next() {
        if word == "--help" {
            return Ok(None);
        }
        if word == "--own" {
            own = true;
            continue;
        }
        if word == "--window-token-stdin" {
            window_token = true;
            continue;
        }
        let value = words
            .next()
            .ok_or_else(|| format!("{word} needs a value"))?;
        match word.as_str() {
            "--data" => data = Some(PathBuf::from(value)),
            "--pages" => pages = Some(PathBuf::from(value)),
            "--pi-extension" => pi_extension = Some(PathBuf::from(value)),
            "--browser" => browser = Some(PathBuf::from(value)),
            "--gate" => gate = Some(PathBuf::from(value)),
            "--port" => {
                port = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--port takes a number up to 65535, not {value}"))?,
                );
            }
            _ => return Err(format!("unknown option {word}; see --help")),
        }
    }
    Ok(Some(Arguments {
        data: data.ok_or("--data is required; see --help")?,
        port: port.ok_or("--port is required; see --help")?,
        pages: pages.ok_or("--pages is required; see --help")?,
        own,
        pi_extension,
        browser,
        gate,
        window_token,
    }))
}

fn window_token() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| format!("--window-token-stdin: {error}"))?;
    let token = line.trim();
    if token.len() < 32 {
        return Err("--window-token-stdin needs a secret of 32 characters or more".into());
    }
    Ok(token.to_owned())
}

fn server(arguments: &Arguments) -> Result<Arc<Server>, String> {
    stored::check_format(&arguments.data)?;
    let environment = arguments.data.join("environment-id");
    let environment = std::fs::read_to_string(&environment)
        .map_err(|error| format!("{}: {error}", environment.display()))?;
    let window = arguments.window_token.then(window_token).transpose()?;
    Ok(Arc::new(Server {
        gate: Gate {
            sessions: Sessions::read(&arguments.data)?,
            cookie_name: cookie_name(arguments.port, environment.trim()),
            window,
        },
        events: Events::new(),
        environment: environment.trim().to_owned(),
        data: std::path::absolute(&arguments.data).map_err(|error| error.to_string())?,
        pi_extension: arguments.pi_extension.clone(),
        mcp_gate: arguments.gate.clone(),
        last_reaction: AtomicU64::new(0),
        pages: Pages(arguments.pages.clone()),
        roster: RwLock::new(Roster::read(&arguments.data)?),
        messages: Messages::open(&arguments.data, arguments.own)?,
        turns: Turns::default(),
        cards: Default::default(),
        passing: Default::default(),
        handing: Default::default(),
        noting: Default::default(),
        tidying: Default::default(),
        waits: Default::default(),
        apps: Default::default(),
        browser: Browser::new(arguments.browser.clone()),
        runner: Runner::default(),
        webhooks: Webhooks::default(),
        goals: Goals::default(),
        sides: Sides::default(),
        ways: Ways::default(),
        backups: Default::default(),
        preflight: Default::default(),
        checks: Default::default(),
        folders: Default::default(),
        voice: Default::default(),
        media: Default::default(),
        memory: Memory::default(),
        board: Board::open(&arguments.data, arguments.own)?,
        work: Default::default(),
        port: arguments.port,
    }))
}

async fn serve(arguments: &Arguments) -> Result<(), String> {
    programs::ask_login_shell();
    let server = server(arguments)?;
    if arguments.own
        && let Err(error) = server.end_cut_turns()
    {
        eprintln!("omb-server: the turns a restart cut were not told: {error}");
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, arguments.port));
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen on {address}: {error}"))?;
    eprintln!("omb-server on http://{address}");
    if arguments.own {
        tokio::spawn(take_events(server.clone(), arguments.port));
        let waiting = server.clone();
        tokio::task::spawn_blocking(move || waiting.run_waits());
        tokio::spawn(tidy_memories(server.clone()));
        let server = server.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = server.end_cut_goals() {
                eprintln!("omb-server: the goals a restart cut were not ended: {error}");
            }
            server.drain();
            server.run_automations();
        });
    }
    let mut ended = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    let mut interrupted = signal(SignalKind::interrupt()).map_err(|error| error.to_string())?;
    loop {
        let (stream, _) = tokio::select! {
            accepted = listener.accept() => accepted.map_err(|error| error.to_string())?,
            _ = ended.recv() => break,
            _ = interrupted.recv() => break,
        };
        let server = server.clone();
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let server = server.clone();
                async move { Ok::<_, Infallible>(server.answer(request).await) }
            });
            if let Err(error) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await
            {
                eprintln!("omb-server: connection ended: {error}");
            }
        });
    }
    server.turns.close();
    server.runner.close();
    server.waits.close();
    server.browser.close();
    Ok(())
}

async fn tidy_memories(server: Arc<Server>) {
    let mut rest = Duration::from_secs(60);
    loop {
        tokio::time::sleep(rest).await;
        rest = Duration::from_secs(10 * 60);
        let server = server.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            if !server.turns.any() {
                put_back::sweep(&server.data);
            }
            server.tidy_due()
        })
        .await
        {
            eprintln!("omb-server: a tidy-up of the memories broke off: {error}");
        }
    }
}

/// Outside events come in beside the app's own port, as on the Node server. The app works without them.
async fn take_events(server: Arc<Server>, app: u16) {
    let named = std::env::var("OMB_WEBHOOK_PORT").ok();
    let port = named.map_or(app.checked_add(1), |port| port.parse().ok());
    let listener = match port {
        Some(port) => TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await,
        None => Err(std::io::ErrorKind::InvalidInput.into()),
    };
    let listener = match listener {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("omb-server: no webhook can come in, its port cannot be opened: {error}");
            return;
        }
    };
    let port = listener.local_addr().map_or(0, |address| address.port());
    server.webhooks.port.store(port, Ordering::Relaxed);
    while let Ok((stream, _)) = listener.accept().await {
        let server = server.clone();
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let server = server.clone();
                async move { Ok::<_, Infallible>(server.receive(request).await) }
            });
            let served = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
            if let Err(error) = served.await {
                eprintln!("omb-server: a webhook's connection ended: {error}");
            }
        });
    }
}

/// The lease outlasts the runtime, which is dropped only when every write and turn that began is done.
fn run(arguments: &Arguments) -> Result<(), String> {
    if arguments.own {
        first_start::folder(&arguments.data)?;
    }
    let lease = arguments
        .own
        .then(|| Lease::take(&arguments.data))
        .transpose()?;
    if arguments.own {
        first_start::fill(&arguments.data)?;
    }
    let served = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| runtime.block_on(serve(arguments)));
    served.and(lease.map_or(Ok(()), Lease::release))
}

fn main() -> ExitCode {
    let ended = answer_command();
    log::finish(Duration::from_secs(1));
    ended
}

fn answer_command() -> ExitCode {
    let first = std::env::args().nth(1).unwrap_or_default();
    if let Some(tools) = agents::Tools::named(&first) {
        return match agents::serve(tools) {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("omb-server {first}: {why}");
                ExitCode::FAILURE
            }
        };
    }
    let done = match arguments(std::env::args().skip(1)) {
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Some(arguments)) => run(&arguments),
        Err(why) => Err(why),
    };
    if let Err(why) = done {
        eprintln!("omb-server: {why}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
