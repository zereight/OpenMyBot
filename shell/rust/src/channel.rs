use std::{
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Command,
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

pub const OWNER_HEADER: &str = "X-OpenMausBot-Desktop-Owner";

pub struct Channel {
    ours: UnixStream,
    theirs: OwnedFd,
    owner_token: String,
}

impl Channel {
    pub fn open() -> io::Result<Self> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut secret = [0u8; 32];
        unsafe { libc::arc4random_buf(secret.as_mut_ptr().cast(), secret.len()) };
        Ok(Self {
            ours,
            theirs: theirs.into(),
            owner_token: URL_SAFE_NO_PAD.encode(secret),
        })
    }

    pub fn hand_to(&self, child: &mut Command) {
        let fd = self.theirs.as_raw_fd();
        child
            .env("NODE_CHANNEL_FD", fd.to_string())
            .env("NODE_CHANNEL_SERIALIZATION_MODE", "json")
            .env("OMB_DESKTOP_CHANNEL", "child")
            .env("OMB_DESKTOP_PARENT", "1");
        unsafe {
            child.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }

    pub fn start(
        self,
        boat_sign_in: Option<String>,
        look_every: Duration,
        mut computer: impl FnMut() -> Value + Send + 'static,
    ) -> io::Result<String> {
        let Self {
            ours,
            theirs,
            owner_token,
        } = self;
        drop(theirs);
        let grant = json!({ "type": "openmausbot:desktop-mutation-token", "token": owner_token });
        let mut told = computer();
        let server = Arc::new(Mutex::new(ours.try_clone()?));
        say(&server, &format!("{grant}\n{told}"))?;
        let answers = server.clone();
        let (closed, open) = mpsc::channel::<()>();
        thread::spawn(move || {
            let _closed = closed;
            for line in BufReader::new(ours).lines().map_while(Result::ok) {
                match boat_store_answer(&line, boat_sign_in.as_deref()) {
                    Some(answer) => drop(say(&answers, &answer.to_string())),
                    None => eprintln!(
                        "omb-shell: the server asked for {}, which this shell does not do",
                        asked(&line)
                    ),
                }
            }
        });
        thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = open.recv_timeout(look_every) {
                let now = computer();
                if now != told && say(&server, &now.to_string()).is_ok() {
                    told = now;
                }
            }
        });
        Ok(owner_token)
    }
}

fn say(server: &Mutex<UnixStream>, lines: &str) -> io::Result<()> {
    server
        .lock()
        .unwrap()
        .write_all(format!("{lines}\n").as_bytes())
}

fn boat_store_answer(line: &str, held: Option<&str>) -> Option<Value> {
    let request = serde_json::from_str::<Value>(line).ok()?;
    if request["type"] != "openmausbot:boat-sign-in-store" {
        return None;
    }
    let id = request["requestId"].as_str()?;
    let result = "openmausbot:boat-sign-in-store-result";
    Some(match request["op"].as_str() {
        Some("read") => json!({ "type": result, "requestId": id, "ok": true, "value": held }),
        _ => json!({ "type": result, "requestId": id, "ok": false }),
    })
}

fn asked(line: &str) -> String {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|message| message["type"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "something unreadable".to_owned())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixStream,
        time::Duration,
    };

    use serde_json::{Value, json};

    use super::{Channel, asked, boat_store_answer};

    #[test]
    fn tells_the_server_about_this_computer_at_start_and_again_only_when_it_changes() {
        let channel = Channel::open().unwrap();
        let server = UnixStream::from(channel.theirs.try_clone().unwrap());
        let (running, stopped) = (
            json!({ "driver": "running" }),
            json!({ "driver": "stopped" }),
        );
        let mut looks = [&running, &running, &stopped, &stopped, &running]
            .map(Value::clone)
            .into_iter();
        let last = running.clone();
        let token = channel
            .start(None, Duration::from_millis(5), move || {
                looks.next().unwrap_or_else(|| last.clone())
            })
            .unwrap();

        server
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let heard: Vec<Value> = BufReader::new(server)
            .lines()
            .map_while(Result::ok)
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect();
        assert_eq!(
            heard,
            [
                json!({ "type": "openmausbot:desktop-mutation-token", "token": token }),
                running.clone(),
                stopped,
                running,
            ]
        );
    }

    #[test]
    fn answers_the_cloud_computer_sign_in_store_read_only() {
        let ask = |op: &str| {
            format!(
                r#"{{"type":"openmausbot:boat-sign-in-store","requestId":"r1","op":"{op}","value":"new"}}"#
            )
        };
        let result = "openmausbot:boat-sign-in-store-result";
        assert_eq!(
            boat_store_answer(&ask("read"), Some("held")),
            Some(json!({ "type": result, "requestId": "r1", "ok": true, "value": "held" }))
        );
        assert_eq!(
            boat_store_answer(&ask("read"), None),
            Some(json!({ "type": result, "requestId": "r1", "ok": true, "value": null }))
        );
        assert_eq!(
            boat_store_answer(&ask("write"), Some("held")),
            Some(json!({ "type": result, "requestId": "r1", "ok": false }))
        );
        assert_eq!(
            boat_store_answer(r#"{"type":"openmausbot:phone-secret-save"}"#, None),
            None
        );
    }

    #[test]
    fn names_what_the_server_asked_for() {
        assert_eq!(
            asked(r#"{"type":"openmausbot:phone-secret-save","id":1}"#),
            "openmausbot:phone-secret-save"
        );
        assert_eq!(asked(r#"{"cmd":"NODE_HANDLE"}"#), "something unreadable");
        assert_eq!(asked("not json"), "something unreadable");
    }
}
