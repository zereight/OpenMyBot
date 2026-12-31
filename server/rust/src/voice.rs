use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;
use omb_gate::json::is_js_space;
use serde_json::{Value, json};

use crate::korean_numbers;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server};
use crate::routines::text;

const HELPER: &str = include_str!("voice.py");
const PYTHON: &str = ".cache/supertonic-tts/venv/bin/python";
const TEXT_CHARS: usize = 2_000;

#[derive(Default)]
pub struct Voice(Mutex<Option<Helper>>);

struct Helper(Child);

impl Helper {
    fn start(python: &Path, script: &str) -> io::Result<Self> {
        let mut command = Command::new(python);
        command.args(["-I", "-c", script]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command.spawn().map(Self)
    }

    fn ask(&mut self, line: &str) -> io::Result<Option<Vec<u8>>> {
        let to = self.0.stdin.as_mut().expect("stdin was piped");
        to.write_all(line.as_bytes())?;
        let from = self.0.stdout.as_mut().expect("stdout was piped");
        let mut size = [0; 4];
        from.read_exact(&mut size)?;
        let mut clip = vec![0; u32::from_be_bytes(size) as usize];
        from.read_exact(&mut clip)?;
        Ok(Some(clip).filter(|clip| !clip.is_empty()))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Voice {
    fn say(&self, python: &Path, script: &str, asked: &Value) -> io::Result<Option<Vec<u8>>> {
        let line = format!("{asked}\n");
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut helper) = kept.take()
            && let Ok(clip) = helper.ask(&line)
        {
            *kept = Some(helper);
            return Ok(clip);
        }
        let mut helper = Helper::start(python, script)?;
        let clip = helper.ask(&line)?;
        *kept = Some(helper);
        Ok(clip)
    }
}

impl Server {
    pub(crate) fn read_out(&self, body: &Value) -> Result<Reply, Refused> {
        let said = text(body, "text").trim_matches(is_js_space);
        if said.is_empty() || said.chars().count() > TEXT_CHARS {
            let why = format!("Send 1 to {TEXT_CHARS} characters to read out.");
            return Err(Refused::Asked(StatusCode::BAD_REQUEST, why));
        }
        let python = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(PYTHON);
        let missing = || {
            let why = "The natural voice is not ready on this computer.";
            Refused::Asked(StatusCode::SERVICE_UNAVAILABLE, why.into())
        };
        if self.turns.closing() || !python.exists() {
            return Err(missing());
        }
        let language = text(body, "language");
        let said = match language.split('-').next() {
            Some("ko") => korean_numbers::said(said),
            _ => said.to_owned(),
        };
        let asked = json!({ "text": said, "language": language });
        match self.voice.say(&python, HELPER, &asked) {
            Ok(Some(clip)) => Ok(reply::private("audio/wav", clip)),
            Ok(None) => Err(missing()),
            Err(why) => {
                eprintln!("omb-server: the natural voice did not answer: {why}");
                Err(missing())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_that_ended_is_started_again_and_one_that_cannot_say_it_is_kept() {
        let script = r#"
import json, os, struct, sys
for line in sys.stdin:
    said = json.loads(line)["text"]
    clip = b"" if said == "?" else f"{os.getpid()} {said}".encode()
    sys.stdout.buffer.write(struct.pack(">I", len(clip)) + clip)
    sys.stdout.flush()
    if said == "last": break
"#;
        let voice = Voice::default();
        let python = Path::new("/usr/bin/python3");
        let say = |said: &str| {
            let clip = voice
                .say(python, script, &json!({ "text": said }))
                .unwrap()?;
            let clip = String::from_utf8(clip).unwrap();
            let (helper, heard) = clip.split_once(' ').unwrap();
            assert_eq!(heard, said);
            Some(helper.to_owned())
        };
        let first = say("하나\n둘").unwrap();
        assert_eq!(say("?"), None);
        assert_eq!(say("last").unwrap(), first);
        assert_ne!(say("again").unwrap(), first);
        assert!(
            Voice::default()
                .say(Path::new("/no/python"), script, &json!({}))
                .is_err()
        );
    }
}
