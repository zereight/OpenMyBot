mod access;
mod automations;
mod events;
mod fields;
mod main_thread;
mod messages;
mod notifications;
mod pages;
mod peer;
mod reply;
mod roster;
mod routes;
mod sessions;
mod stored;

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::access::Gate;
use crate::events::Events;
use crate::messages::Messages;
use crate::pages::Pages;
use crate::roster::Roster;
use crate::routes::Server;
use crate::sessions::{Sessions, cookie_name};

const HELP: &str = "Usage: omb-server --data <folder> --port <number> --pages <folder>

Reads a copy of an OpenMyBot data folder and answers the routes ported so far on 127.0.0.1.
Any other route answers 501. It writes nothing to the folder's conversations.

  --data <folder>   The data folder (what OMB_DATA_DIR names for the Node server).
  --port <number>   The port to listen on.
  --pages <folder>  The built app (dist in a checkout).
  --help            Show this help.";

struct Arguments {
    data: PathBuf,
    port: u16,
    pages: PathBuf,
}

fn arguments(mut words: impl Iterator<Item = String>) -> Result<Option<Arguments>, String> {
    let (mut data, mut port, mut pages) = (None, None, None);
    while let Some(word) = words.next() {
        if word == "--help" {
            return Ok(None);
        }
        let value = words
            .next()
            .ok_or_else(|| format!("{word} needs a value"))?;
        match word.as_str() {
            "--data" => data = Some(PathBuf::from(value)),
            "--pages" => pages = Some(PathBuf::from(value)),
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
    }))
}

async fn serve(arguments: Arguments) -> Result<(), String> {
    let environment = arguments.data.join("environment-id");
    let environment = std::fs::read_to_string(&environment)
        .map_err(|error| format!("{}: {error}", environment.display()))?;
    let server = Arc::new(Server {
        gate: Gate {
            sessions: Sessions::read(&arguments.data)?,
            cookie_name: cookie_name(arguments.port, environment.trim()),
        },
        events: Events::new(),
        data: arguments.data.clone(),
        pages: Pages(arguments.pages),
        roster: Roster::read(&arguments.data)?,
        messages: Messages::open(&arguments.data)?,
    });
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, arguments.port));
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen on {address}: {error}"))?;
    eprintln!("omb-server on http://{address}");
    loop {
        let (stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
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
}

fn main() -> ExitCode {
    let done = match arguments(std::env::args().skip(1)) {
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Some(arguments)) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())
            .and_then(|runtime| runtime.block_on(serve(arguments))),
        Err(why) => Err(why),
    };
    if let Err(why) = done {
        eprintln!("omb-server: {why}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
