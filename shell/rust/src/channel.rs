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

    pub fn start(self) -> io::Result<String> {
        let Self {
            mut ours,
            theirs,
            owner_token,
        } = self;
        drop(theirs);
        let grant = json!({ "type": "openmausbot:desktop-mutation-token", "token": owner_token });
        ours.write_all(format!("{grant}\n").as_bytes())?;
        thread::spawn(move || {
            for line in BufReader::new(ours).lines().map_while(Result::ok) {
                eprintln!(
                    "omb-shell: the server asked for {}, which this shell does not do",
                    asked(&line)
                );
            }
        });
        Ok(owner_token)
    }
}

fn asked(line: &str) -> String {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|message| message["type"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "something unreadable".to_owned())
}

#[cfg(test)]
mod tests {
    use super::asked;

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
