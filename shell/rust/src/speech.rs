use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const HELPER: &str = "OpenMausBot Speech.app";
const LOOK_EVERY: Duration = Duration::from_millis(50);
const RELEASES: [&str; 4] = ["control", "option", "shift", "command"];
const ENDPOINT_MS: std::ops::RangeInclusive<f64> = 250.0..=5_000.0;

#[derive(Debug, PartialEq)]
pub enum Heard {
    Line(Value),
    End { code: i32, reason: String },
}

/// Dictation through the app's speech helper. macOS gives the microphone and speech recognition to an app by its own
/// identity, so the helper is opened as one and talked to through files. Starting again replaces the session under way.
#[derive(Clone)]
pub struct Speech {
    helper: PathBuf,
    sessions: Arc<AtomicU64>,
    current: Arc<Mutex<Option<Session>>>,
}

struct Session {
    id: u64,
    folder: PathBuf,
}

impl Speech {
    pub fn of_app(resources: &Path) -> Option<Self> {
        let helper = resources.join(HELPER);
        helper.is_dir().then(|| Self {
            helper,
            sessions: Arc::default(),
            current: Arc::default(),
        })
    }

    /// The recognizer the helper was built with, as the page knows it: tinyasr brings its voice detector along.
    pub fn engine(&self) -> &'static str {
        let detector = self.helper.join("Contents/Resources/silero_vad.onnx");
        if detector.is_file() {
            "tinyasr"
        } else {
            "apple-speech"
        }
    }

    pub fn start(&self, options: &Value, heard: impl Fn(Heard) + Send + 'static) {
        self.stop();
        let id = self.sessions.fetch_add(1, Ordering::Relaxed) + 1;
        let folder =
            std::env::temp_dir().join(format!("openmausbot-speech-{}-{id}", std::process::id()));
        match open_helper(
            &self.helper,
            &folder,
            endpoint_ms(options),
            &finish_on_release(options),
        ) {
            Ok((helper, lifeline)) => {
                *self.held() = Some(Session {
                    id,
                    folder: folder.clone(),
                });
                let speech = self.clone();
                thread::spawn(move || {
                    speech.listen(id, &folder, helper, &heard);
                    drop(lifeline);
                    let _ = fs::remove_dir_all(&folder);
                });
            }
            Err(error) => {
                eprintln!("omb-shell: the speech helper did not start: {error}");
                let _ = fs::remove_dir_all(&folder);
                heard(end(1, "helper-start-failed"));
            }
        }
    }

    /// Nothing more is heard from the session, not even its end.
    pub fn stop(&self) {
        if let Some(session) = self.held().take() {
            let _ = fs::write(session.folder.join("stop"), "stop");
        }
    }

    /// Ends the recording; the last words and the end are still heard.
    pub fn finish(&self) {
        if let Some(session) = &*self.held() {
            let _ = fs::write(session.folder.join("finish"), "finish");
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<Session>> {
        self.current.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn is_current(&self, id: u64) -> bool {
        self.held().as_ref().is_some_and(|session| session.id == id)
    }

    fn listen(&self, id: u64, folder: &Path, mut helper: Child, heard: &impl Fn(Heard)) {
        let mut said = Said::default();
        let mut output = File::open(folder.join("stdout")).ok();
        loop {
            let exited = helper.try_wait();
            if let Some(output) = &mut output {
                for line in said.read(output) {
                    if self.is_current(id) {
                        heard(Heard::Line(line));
                    }
                }
            }
            match exited {
                Ok(None) => thread::sleep(LOOK_EVERY),
                Ok(Some(status)) => {
                    let mut current = self.held();
                    if current.as_ref().is_some_and(|session| session.id == id) {
                        *current = None;
                        drop(current);
                        heard(said.end(status.success()));
                    }
                    return;
                }
                Err(_) => return,
            }
        }
    }
}

fn end(code: i32, reason: &str) -> Heard {
    Heard::End {
        code,
        reason: reason.to_owned(),
    }
}

fn endpoint_ms(options: &Value) -> Option<u64> {
    options["endpointMs"]
        .as_f64()
        .filter(|asked| *asked > 0.0)
        .map(|asked| {
            asked
                .clamp(*ENDPOINT_MS.start(), *ENDPOINT_MS.end())
                .round() as u64
        })
}

/// The held keys whose letting go ends the recording.
fn finish_on_release(options: &Value) -> String {
    let asked = options["finishOnRelease"].as_array();
    let named: Vec<&str> = RELEASES
        .into_iter()
        .filter(|name| asked.is_some_and(|asked| asked.iter().any(|asked| asked == name)))
        .collect();
    named.join(",")
}

/// The helper and the pipe it lives by: it ends itself when the last writer, this process, is gone.
fn open_helper(
    helper: &Path,
    folder: &Path,
    endpoint: Option<u64>,
    release: &str,
) -> io::Result<(Child, File)> {
    fs::DirBuilder::new().mode(0o700).create(folder)?;
    for name in ["stdout", "stderr"] {
        File::create(folder.join(name))?;
    }
    let pipe = folder.join("owner.pipe");
    let path = CString::new(pipe.as_os_str().as_bytes())?;
    if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let nonblocking =
        |options: &mut OpenOptions| options.custom_flags(libc::O_NONBLOCK).open(&pipe);
    let reader = nonblocking(File::options().read(true))?;
    let lifeline = nonblocking(File::options().write(true))?;
    drop(reader);
    let mut command = Command::new("/usr/bin/open");
    command
        .args(["-n", "-g", "-W", "-o"])
        .arg(folder.join("stdout"))
        .arg("--stderr")
        .arg(folder.join("stderr"))
        .arg(helper)
        .arg("--args");
    if let Some(endpoint) = endpoint {
        command.args(["--endpoint-ms", &endpoint.to_string()]);
    }
    if !release.is_empty() {
        command.args(["--finish-on-release", release]);
    }
    for (flag, name) in [
        ("--stop-file", "stop"),
        ("--finish-file", "finish"),
        ("--lifeline-file", "owner.pipe"),
    ] {
        command.arg(flag).arg(folder.join(name));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|helper| (helper, lifeline))
}

#[derive(Default)]
struct Said {
    unread: Vec<u8>,
    error: Option<String>,
    completed: bool,
}

impl Said {
    fn read(&mut self, output: &mut impl Read) -> Vec<Value> {
        let _ = output.read_to_end(&mut self.unread);
        let Some(last) = self.unread.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let whole: Vec<u8> = self.unread.drain(..=last).collect();
        let lines: Vec<Value> = whole
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .filter(Value::is_object)
            .collect();
        for line in &lines {
            if let Some(error) = line["error"].as_str() {
                self.error = Some(error.to_owned());
            }
            self.completed |= line["partial"] == false && line["text"].is_string();
        }
        lines
    }

    fn end(self, succeeded: bool) -> Heard {
        match self.error {
            Some(error) => end(1, &error),
            None if self.completed && succeeded => end(0, "completed"),
            None => end(1, "helper-exited"),
        }
    }
}

impl Heard {
    pub fn script(&self) -> String {
        match self {
            Heard::Line(line) => format!("window.__ombShellSpeech?.(\"line\", {line})"),
            Heard::End { code, reason } => format!(
                "window.__ombShellSpeech?.(\"end\", {})",
                json!({ "code": code, "reason": reason })
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Heard, Said, end, endpoint_ms, finish_on_release};

    #[test]
    fn letting_go_of_known_keys_only_ends_a_recording() {
        assert_eq!(finish_on_release(&json!(null)), "");
        let asked = json!({ "finishOnRelease": ["option", "control", "control", "x,--stop-file"] });
        assert_eq!(finish_on_release(&asked), "control,option");
    }

    #[test]
    fn reads_whole_lines_as_they_arrive_and_says_why_it_ended() {
        let mut said = Said::default();
        let line = "{\"partial\":true,\"text\":\"\u{d68c}\u{c758}\"}\n".as_bytes();
        assert!(said.read(&mut &line[..25]).is_empty());
        assert_eq!(
            said.read(&mut &line[25..]),
            [json!({ "partial": true, "text": "\u{d68c}\u{c758}" })]
        );
        assert!(said.read(&mut &b"not json\n7\n\n"[..]).is_empty());
        assert_eq!(
            said.read(&mut &b"{\"partial\":false,\"text\":\"a\"}\n"[..])
                .len(),
            1
        );
        assert_eq!(said.end(true), end(0, "completed"));
    }

    #[test]
    fn an_end_without_a_final_transcript_is_a_failure() {
        assert_eq!(Said::default().end(true), end(1, "helper-exited"));
        let mut cut_off = Said::default();
        cut_off.read(&mut &b"{\"partial\":false,\"text\":\"a\"}\n"[..]);
        assert_eq!(cut_off.end(false), end(1, "helper-exited"));
        let mut refused = Said::default();
        refused.read(&mut &b"{\"partial\":false,\"text\":\"a\"}\n{\"error\":\"mic-failed\"}\n"[..]);
        assert_eq!(refused.end(true), end(1, "mic-failed"));
    }

    #[test]
    fn silence_ends_a_turn_only_when_asked_within_bounds() {
        for (asked, given) in [
            (json!({ "endpointMs": 800 }), Some(800)),
            (json!({ "endpointMs": 1 }), Some(250)),
            (json!({ "endpointMs": 90_000 }), Some(5_000)),
            (json!({ "endpointMs": 0 }), None),
            (json!({ "endpointMs": "800" }), None),
            (json!(null), None),
        ] {
            assert_eq!(endpoint_ms(&asked), given, "{asked}");
        }
    }

    #[test]
    fn what_was_heard_reaches_the_page_as_data() {
        let line = Heard::Line(json!({ "text": "\");alert(1)//" }));
        assert_eq!(
            line.script(),
            r#"window.__ombShellSpeech?.("line", {"text":"\");alert(1)//"})"#
        );
    }
}
