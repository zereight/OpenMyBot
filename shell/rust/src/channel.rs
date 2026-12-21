use std::{
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Command,
    thread,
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

    pub fn start(self, boat_sign_in: Option<String>, computer: &Value) -> io::Result<String> {
        let Self {
            mut ours,
            theirs,
            owner_token,
        } = self;
        drop(theirs);
        let grant = json!({ "type": "openmausbot:desktop-mutation-token", "token": owner_token });
        ours.write_all(format!("{grant}\n{computer}\n").as_bytes())?;
        let mut answers = ours.try_clone()?;
        thread::spawn(move || {
            for line in BufReader::new(ours).lines().map_while(Result::ok) {
                match boat_store_answer(&line, boat_sign_in.as_deref()) {
                    Some(answer) => drop(answers.write_all(format!("{answer}\n").as_bytes())),
                    None => eprintln!(
                        "omb-shell: the server asked for {}, which this shell does not do",
                        asked(&line)
                    ),
                }
            }
        });
        Ok(owner_token)
    }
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
    use serde_json::json;

    use super::{asked, boat_store_answer};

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
