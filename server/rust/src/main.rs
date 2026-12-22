mod access;
mod admission;
mod automations;
mod bot_edit;
mod cjk;
mod commands;
mod engine;
mod events;
mod fields;
mod followups;
mod held;
mod history;
mod inbox;
mod lease;
mod leftovers;
mod limits;
mod lines;
mod main_thread;
mod messages;
mod new_bot;
mod notes;
mod notifications;
mod pages;
mod peer;
mod pi_app;
mod programs;
mod prompt;
mod questions;
mod reactions;
mod replies;
mod reply;
mod roster;
mod routes;
mod routines;
mod runner;
mod schedule;
mod sessions;
mod settings;
mod skills;
mod startup;
mod stored;
mod team;
mod tool_text;
mod turns;

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::access::Gate;
use crate::events::Events;
use crate::lease::Lease;
use crate::messages::Messages;
use crate::pages::Pages;
use crate::roster::Roster;
use crate::routes::Server;
use crate::runner::Runner;
use crate::sessions::{Sessions, cookie_name};
use crate::turns::Turns;

const HELP: &str = "Usage: omb-server --data <folder> --port <number> --pages <folder> [--own] [--pi-extension <file>] [--window-token-stdin]

Answers the routes ported so far on 127.0.0.1 from an OpenMyBot data folder that the Node server has opened.
Any other route answers 501.

  --data <folder>   The data folder (what OMB_DATA_DIR names for the Node server).
  --port <number>   The port to listen on.
  --pages <folder>  The built app (dist in a checkout).
  --own             Take the folder's lease, as the Node server does, and answer the ported writes. Refused while
                    another server has it. Without this nothing in the folder changes.
  --pi-extension <file>
                    The extension every Pi turn loads (server/drivers/pi-mcp-extension.ts in a checkout). Without
                    it no turn runs.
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
    window_token: bool,
}

fn arguments(mut words: impl Iterator<Item = String>) -> Result<Option<Arguments>, String> {
    let (mut data, mut port, mut pages, mut pi_extension) = (None, None, None, None);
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

async fn serve(arguments: &Arguments) -> Result<(), String> {
    programs::ask_login_shell();
    stored::check_format(&arguments.data)?;
    let environment = arguments.data.join("environment-id");
    let environment = std::fs::read_to_string(&environment)
        .map_err(|error| format!("{}: {error}", environment.display()))?;
    let window = arguments.window_token.then(window_token).transpose()?;
    let server = Arc::new(Server {
        gate: Gate {
            sessions: Sessions::read(&arguments.data)?,
            cookie_name: cookie_name(arguments.port, environment.trim()),
            window,
        },
        events: Events::new(),
        environment: environment.trim().to_owned(),
        data: std::path::absolute(&arguments.data).map_err(|error| error.to_string())?,
        pi_extension: arguments.pi_extension.clone(),
        last_reaction: AtomicU64::new(0),
        pages: Pages(arguments.pages.clone()),
        roster: RwLock::new(Roster::read(&arguments.data)?),
        messages: Messages::open(&arguments.data, arguments.own)?,
        turns: Turns::default(),
        runner: Runner::default(),
    });
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, arguments.port));
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen on {address}: {error}"))?;
    eprintln!("omb-server on http://{address}");
    if arguments.own {
        let server = server.clone();
        tokio::task::spawn_blocking(move || {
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
                .await
            {
                eprintln!("omb-server: connection ended: {error}");
            }
        });
    }
    server.turns.close();
    server.runner.close();
    Ok(())
}

/// The lease outlasts the runtime, which is dropped only when every write and turn that began is done.
fn run(arguments: &Arguments) -> Result<(), String> {
    let lease = arguments
        .own
        .then(|| Lease::take(&arguments.data))
        .transpose()?;
    let served = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| runtime.block_on(serve(arguments)));
    served.and(lease.map_or(Ok(()), Lease::release))
}

fn main() -> ExitCode {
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
