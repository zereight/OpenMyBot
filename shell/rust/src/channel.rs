use std::{
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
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

use crate::{approvals, bots_browser};

pub const OWNER_HEADER: &str = "X-OpenMausBot-Desktop-Owner";

/// The server's port, held by the shell, and which connections to it the shell's own window made.
pub struct Arrivals<F> {
    connections: TcpListener,
    made_by_window: F,
}

impl<F: Fn(&TcpStream) -> bool> Arrivals<F> {
    pub fn bind(port: u16, made_by_window: F) -> io::Result<Self> {
        let host = if std::env::var("OMB_LAN").is_ok_and(|lan| lan == "1") {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        let connections = TcpListener::bind((host, port)).map_err(|error| {
            io::Error::new(error.kind(), format!("port {port} on {host}: {error}"))
        })?;
        Ok(Self {
            connections,
            made_by_window,
        })
    }

    pub fn port(&self) -> io::Result<u16> {
        self.connections.local_addr().map(|bound| bound.port())
    }
}

pub struct Channel {
    ours: UnixStream,
    speaker: Speaker,
    theirs: OwnedFd,
    owner_token: String,
    phone_link_token: String,
    shares: Option<mpsc::Sender<Value>>,
    approvals: Option<mpsc::Sender<Value>>,
    bots_browser: Option<mpsc::Sender<Value>>,
}

/// Writes to the other end, one whole message at a time.
#[derive(Clone)]
pub struct Speaker(Arc<Mutex<UnixStream>>);

impl Speaker {
    pub fn say(&self, message: &Value) -> io::Result<()> {
        say(&self.0, &message.to_string())
    }
}

/// 32 random bytes as 43 characters.
fn new_token() -> String {
    let mut secret = [0u8; 32];
    unsafe { libc::arc4random_buf(secret.as_mut_ptr().cast(), secret.len()) };
    URL_SAFE_NO_PAD.encode(secret)
}

impl Channel {
    pub fn open() -> io::Result<Self> {
        let (ours, theirs) = UnixStream::pair()?;
        Ok(Self {
            speaker: Speaker(Arc::new(Mutex::new(ours.try_clone()?))),
            ours,
            theirs: theirs.into(),
            owner_token: new_token(),
            phone_link_token: new_token(),
            shares: None,
            approvals: None,
            bots_browser: None,
        })
    }

    pub fn speaker(&self) -> Speaker {
        self.speaker.clone()
    }

    /// What the server knows the phone link's sidecar by.
    pub fn phone_link_token(&self) -> &str {
        &self.phone_link_token
    }

    /// The server's word on its share over Tailscale, from `start` on.
    pub fn shares(&mut self) -> mpsc::Receiver<Value> {
        let (sender, receiver) = mpsc::channel();
        self.shares = Some(sender);
        receiver
    }

    /// The server's answers about approval levels, from `start` on.
    pub fn approvals(&mut self) -> mpsc::Receiver<Value> {
        let (sender, receiver) = mpsc::channel();
        self.approvals = Some(sender);
        receiver
    }

    /// The server's messages about the bots' browsers, from `start` on.
    pub fn bots_browser(&mut self) -> mpsc::Receiver<Value> {
        let (sender, receiver) = mpsc::channel();
        self.bots_browser = Some(sender);
        receiver
    }

    #[cfg(test)]
    pub fn other_end(&self) -> UnixStream {
        self.theirs.try_clone().unwrap().into()
    }

    /// The other end's messages, once the child that has it was started.
    pub fn into_reader(self) -> UnixStream {
        self.ours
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

    pub fn owner_token(&self) -> &str {
        &self.owner_token
    }

    /// `arrivals` is the server's own port: once the server says it serves, each connection accepted there is handed
    /// to it unread, marked when the shell's window made it. `boat_store` reads or keeps the cloud computer sign-in; `first` is what the server is told right after the owner capability; `save_phone_secret` keeps a secret a paired
    /// phone sealed for this computer, named by its target, and says why when it could not.
    pub fn start(
        self,
        arrivals: Arrivals<impl Fn(&TcpStream) -> bool + Send + 'static>,
        boat_store: impl Fn(BoatAsk) -> Result<Option<String>, ()> + Send + 'static,
        first: Vec<Value>,
        save_phone_secret: impl Fn(&str, &str) -> Result<(), String> + Send + 'static,
        look_every: Duration,
        mut computer: impl FnMut() -> Value + Send + 'static,
    ) -> io::Result<String> {
        let Self {
            ours,
            speaker,
            theirs,
            owner_token,
            phone_link_token,
            shares,
            approvals: levels,
            bots_browser: browsers,
        } = self;
        drop(theirs);
        let grant = json!({ "type": "openmausbot:desktop-mutation-token", "token": owner_token, "companionToken": phone_link_token });
        let mut told = computer();
        let server = speaker.0;
        say(&server, &format!("{grant}\n{told}"))?;
        for message in first {
            say(&server, &message.to_string())?;
        }
        let answers = server.clone();
        let saved = server.clone();
        let (to_save, saves) = mpsc::channel::<PhoneSave>();
        let saving = Arc::new(Mutex::new(HashMap::<String, (String, String)>::new()));
        let active = saving.clone();
        thread::spawn(move || {
            let mut kept = Kept::default();
            for save in saves {
                let result = kept.result(&save, &save_phone_secret);
                active.lock().unwrap().remove(&save.request_id);
                let _ = say(&saved, &result.to_string());
            }
        });
        let (closed, open) = mpsc::channel::<()>();
        let handing = server.clone();
        let handed = Arc::new(Mutex::new(VecDeque::<TcpStream>::new()));
        let received = handed.clone();
        let mut arrivals = Some(arrivals);
        thread::spawn(move || {
            let _closed = closed;
            for line in BufReader::new(ours).lines().map_while(Result::ok) {
                match from_node(&line) {
                    Some(FromNode::Received) => {
                        received.lock().unwrap().pop_front();
                        continue;
                    }
                    Some(FromNode::Serving) => {
                        if let Some(Arrivals {
                            connections,
                            made_by_window,
                        }) = arrivals.take()
                        {
                            let (server, handed) = (handing.clone(), handed.clone());
                            thread::spawn(move || {
                                for connection in connections.incoming().map_while(Result::ok) {
                                    let line = if made_by_window(&connection) {
                                        WINDOWS_CONNECTION
                                    } else {
                                        HANDED_CONNECTION
                                    };
                                    let server = server.lock().unwrap();
                                    let descriptor = connection.as_raw_fd();
                                    handed.lock().unwrap().push_back(connection);
                                    if hand_over(&server, descriptor, line).is_err() {
                                        return;
                                    }
                                }
                            });
                        }
                        continue;
                    }
                    None => {}
                }
                if let Some(save) = phone_save_request(&line) {
                    let same = (save.target.clone(), save.value.clone());
                    let mut saving = saving.lock().unwrap();
                    match saving.get(&save.request_id) {
                        // The save under way answers for a retry of it.
                        Some(under_way) if *under_way == same => {}
                        Some(_) => drop(say(
                            &answers,
                            &phone_save_result(&save.request_id, Err(RETRY_DID_NOT_MATCH))
                                .to_string(),
                        )),
                        None => {
                            saving.insert(save.request_id.clone(), same);
                            let _ = to_save.send(save);
                        }
                    }
                    continue;
                }
                let kind = asked(&line);
                let waiting = if kind == "openmausbot:tailnet-share-state" {
                    &shares
                } else if kind.starts_with(approvals::REPLIES) {
                    &levels
                } else if kind == bots_browser::MESSAGE {
                    &browsers
                } else {
                    &None
                };
                if let (Some(waiting), Ok(answer)) = (waiting, serde_json::from_str(&line)) {
                    let _ = waiting.send(answer);
                    continue;
                }
                match boat_store_answer(&line, &boat_store) {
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

enum FromNode {
    Serving,
    Received,
}

fn from_node(line: &str) -> Option<FromNode> {
    let message = serde_json::from_str::<Value>(line).ok()?;
    if message["type"] == "openmausbot:serving" {
        Some(FromNode::Serving)
    } else if message["cmd"] == "NODE_HANDLE_ACK" {
        Some(FromNode::Received)
    } else {
        None
    }
}

/// Node's own way of passing a socket between processes (`subprocess.send(message, socket)`), which is not a documented
/// format: one line on the channel with the descriptor attached to it. Node answers each with NODE_HANDLE_ACK, and the
/// sender keeps its copy open until then, since macOS can lose a descriptor closed before the other side took it.
const HANDED_CONNECTION: &[u8] =
    b"{\"cmd\":\"NODE_HANDLE\",\"type\":\"net.Socket\",\"msg\":{\"type\":\"openmausbot:connection\"}}\n";

const WINDOWS_CONNECTION: &[u8] =
    b"{\"cmd\":\"NODE_HANDLE\",\"type\":\"net.Socket\",\"msg\":{\"type\":\"openmausbot:connection\",\"window\":true}}\n";

fn hand_over(mut server: &UnixStream, descriptor: RawFd, text: &[u8]) -> io::Result<()> {
    let mut line = libc::iovec {
        iov_base: text.as_ptr() as *mut libc::c_void,
        iov_len: text.len(),
    };
    let space = unsafe { libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) } as usize;
    let mut attached = vec![0u8; space];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut line;
    message.msg_iovlen = 1;
    message.msg_control = attached.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    let sent = unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<libc::c_int>(), descriptor);
        libc::sendmsg(server.as_raw_fd(), &message, 0)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    server.write_all(&text[sent as usize..])
}

const RETRY_DID_NOT_MATCH: &str = "The credential save retry did not match";
const KEPT_RESULTS: usize = 512;

struct PhoneSave {
    request_id: String,
    target: String,
    value: String,
}

/// A paired phone's secret, opened by the server and handed over to be kept, as electron/phone-secret-identity.mjs
/// reads it: anything out of shape is not a save.
fn phone_save_request(line: &str) -> Option<PhoneSave> {
    let message = serde_json::from_str::<Value>(line).ok()?;
    if message["type"] != "openmausbot:phone-secret-save" {
        return None;
    }
    let word = |name: &str| message[name].as_str();
    let request_id = word("requestId").filter(|id| {
        (1..=80).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })?;
    let target = word("target").filter(|target| {
        (1..=64).contains(&target.len())
            && target.as_bytes()[0].is_ascii_alphabetic()
            && target.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })?;
    let value = word("value")?.trim();
    (!value.is_empty() && value.len() <= 4096).then(|| PhoneSave {
        request_id: request_id.to_owned(),
        target: target.to_owned(),
        value: value.to_owned(),
    })
}

fn phone_save_result(request_id: &str, saved: Result<(), &str>) -> Value {
    let mut result = json!({ "type": "openmausbot:phone-secret-save-result", "requestId": request_id, "ok": saved.is_ok() });
    if let Err(why) = saved.map_err(str::trim)
        && !why.is_empty()
    {
        result["error"] = json!(why.chars().take(180).collect::<String>());
    }
    result
}

/// The saves that went through, so a retry of one gets the same answer and the key is never written twice. Only the
/// target is kept with each, never the secret. A failed save is not kept: it can be tried again.
#[derive(Default)]
struct Kept(Vec<(String, String, Value)>);

impl Kept {
    fn result(
        &mut self,
        save: &PhoneSave,
        keep: &impl Fn(&str, &str) -> Result<(), String>,
    ) -> Value {
        if let Some(at) = self.0.iter().position(|(id, _, _)| *id == save.request_id) {
            if self.0[at].1 != save.target {
                return phone_save_result(&save.request_id, Err(RETRY_DID_NOT_MATCH));
            }
            let prior = self.0.remove(at);
            let result = prior.2.clone();
            self.0.push(prior);
            return result;
        }
        let kept = keep(&save.target, &save.value);
        let result = phone_save_result(
            &save.request_id,
            match &kept {
                Ok(()) => Ok(()),
                Err(why) => Err(why.as_str()),
            },
        );
        if kept.is_ok() {
            self.0
                .push((save.request_id.clone(), save.target.clone(), result.clone()));
            if self.0.len() > KEPT_RESULTS {
                self.0.remove(0);
            }
        }
        result
    }
}

/// What the server asks of the cloud computer sign-in the shell keeps: its value, or a new one (None forgets it).
#[derive(Debug, PartialEq)]
pub enum BoatAsk {
    Read,
    Keep(Option<String>),
}

const BOAT_SIGN_IN_MOST_BYTES: usize = 16_384;

/// The answer to a request on the cloud computer sign-in store, as electron/boat-sign-in-store.mjs reads one; None
/// for anything out of shape, which is then no such request.
fn boat_store_answer(
    line: &str,
    store: &impl Fn(BoatAsk) -> Result<Option<String>, ()>,
) -> Option<Value> {
    let request = serde_json::from_str::<Value>(line).ok()?;
    if request["type"] != "openmausbot:boat-sign-in-store" {
        return None;
    }
    let id = request["requestId"].as_str().filter(|id| {
        (1..=80).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })?;
    let result = "openmausbot:boat-sign-in-store-result";
    let ask = match (request["op"].as_str()?, &request["value"]) {
        ("read", _) => BoatAsk::Read,
        ("write", Value::Null) => BoatAsk::Keep(None),
        ("write", Value::String(value))
            if !value.is_empty() && value.len() <= BOAT_SIGN_IN_MOST_BYTES =>
        {
            BoatAsk::Keep(Some(value.clone()))
        }
        _ => return None,
    };
    let reads = ask == BoatAsk::Read;
    Some(match store(ask) {
        Ok(value) if reads => {
            json!({ "type": result, "requestId": id, "ok": true, "value": value })
        }
        Ok(_) => json!({ "type": result, "requestId": id, "ok": true }),
        Err(()) => json!({ "type": result, "requestId": id, "ok": false }),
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
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        os::unix::net::UnixStream,
        process::{Command, Stdio},
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::Duration,
    };

    use serde_json::{Value, json};

    use super::{Arrivals, BoatAsk, Channel, Kept, asked, boat_store_answer, phone_save_request};

    #[test]
    fn tells_the_server_about_this_computer_at_start_and_again_only_when_it_changes() {
        let channel = Channel::open().unwrap();
        let server = UnixStream::from(channel.theirs.try_clone().unwrap());
        let phone_link = channel.phone_link_token().to_owned();
        let (running, stopped) = (
            json!({ "driver": "running" }),
            json!({ "driver": "stopped" }),
        );
        let mut looks = [&running, &running, &stopped, &stopped, &running]
            .map(Value::clone)
            .into_iter();
        let last = running.clone();
        let token = channel
            .start(
                Arrivals::bind(0, |_: &_| false).unwrap(),
                |_: BoatAsk| Ok(None),
                vec![json!({ "type": "first" })],
                |_, _| Ok(()),
                Duration::from_millis(5),
                move || looks.next().unwrap_or_else(|| last.clone()),
            )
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
                json!({ "type": "openmausbot:desktop-mutation-token", "token": token, "companionToken": phone_link }),
                running.clone(),
                json!({ "type": "first" }),
                stopped,
                running,
            ]
        );
    }

    const SERVES_WHAT_IT_IS_HANDED: &str = r#"
        import { createServer } from "node:http";
        const { handedConnections } = await import(process.env.PARENT_PORT);
        const server = createServer((request, answer) => {
          request.resume().on("end", () => answer.end(`${request.url} from ${request.socket.remotePort} window ${windows.has(request.socket)} listening ${server.listening}`));
        });
        const windows = new WeakSet();
        handedConnections.serve((connection, fromWindow) => {
          if (fromWindow) windows.add(connection);
          server.emit("connection", connection);
        });
    "#;

    fn answer(connection: &mut TcpStream) -> String {
        let mut reader = BufReader::new(connection);
        let (mut length, mut line) = (0, String::new());
        while reader.read_line(&mut line).unwrap() > 2 {
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            line.clear();
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }

    #[test]
    fn hands_node_each_connection_unread_so_the_server_sees_the_caller_itself() {
        let channel = Channel::open().unwrap();
        let first = AtomicBool::new(true);
        let arrivals =
            Arrivals::bind(0, move |_: &_| first.swap(false, Ordering::Relaxed)).unwrap();
        let port = ("127.0.0.1", arrivals.port().unwrap());
        let mut node = Command::new("node");
        node.args(["--input-type=module", "-e", SERVES_WHAT_IT_IS_HANDED])
            .env(
                "PARENT_PORT",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../server/parent-port.ts"),
            )
            .stdin(Stdio::null());
        channel.hand_to(&mut node);
        let mut node = node.spawn().unwrap();
        channel
            .start(
                arrivals,
                |_: BoatAsk| Ok(None),
                vec![],
                |_, _| Ok(()),
                Duration::from_secs(60),
                || json!({}),
            )
            .unwrap();

        let mut caller = TcpStream::connect(port).unwrap();
        caller
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let from = caller.local_addr().unwrap().port();
        caller
            .write_all(b"POST /first HTTP/1.1\r\nhost: h\r\ncontent-length: 5\r\n\r\nhello")
            .unwrap();
        assert_eq!(
            answer(&mut caller),
            format!("/first from {from} window true listening false")
        );
        caller
            .write_all(b"GET /second HTTP/1.1\r\nhost: h\r\nconnection: close\r\n\r\n")
            .unwrap();
        assert_eq!(
            answer(&mut caller),
            format!("/second from {from} window true listening false")
        );
        let mut rest = Vec::new();
        assert_eq!(caller.read_to_end(&mut rest).unwrap(), 0);

        let together: Vec<_> = (0..64)
            .map(|_| {
                thread::spawn(move || {
                    let mut another = TcpStream::connect(port).unwrap();
                    another
                        .set_read_timeout(Some(Duration::from_secs(20)))
                        .unwrap();
                    another
                        .write_all(b"GET /again HTTP/1.1\r\nhost: h\r\nconnection: close\r\n\r\n")
                        .unwrap();
                    let from = another.local_addr().unwrap().port();
                    assert_eq!(
                        answer(&mut another),
                        format!("/again from {from} window false listening false")
                    );
                })
            })
            .collect();
        for one in together {
            one.join().unwrap();
        }
        node.kill().unwrap();
        node.wait().unwrap();
    }

    #[test]
    fn reads_and_keeps_the_cloud_computer_sign_in() {
        let ask = |op: &str, value: Value| {
            json!({ "type": "openmausbot:boat-sign-in-store", "requestId": "r1", "op": op, "value": value }).to_string()
        };
        let result = "openmausbot:boat-sign-in-store-result";
        let held = std::cell::RefCell::new(Some("held".to_owned()));
        let store = |asked: BoatAsk| match asked {
            BoatAsk::Read => Ok(held.borrow().clone()),
            BoatAsk::Keep(Some(value)) if value == "unwritable" => Err(()),
            BoatAsk::Keep(value) => {
                *held.borrow_mut() = value;
                Ok(None)
            }
        };
        assert_eq!(
            boat_store_answer(&ask("read", json!(null)), &store),
            Some(json!({ "type": result, "requestId": "r1", "ok": true, "value": "held" }))
        );
        assert_eq!(
            boat_store_answer(&ask("write", json!("new")), &store),
            Some(json!({ "type": result, "requestId": "r1", "ok": true }))
        );
        assert_eq!(*held.borrow(), Some("new".to_owned()));
        assert_eq!(
            boat_store_answer(&ask("write", json!("unwritable")), &store),
            Some(json!({ "type": result, "requestId": "r1", "ok": false }))
        );
        assert_eq!(
            boat_store_answer(&ask("write", json!(null)), &store),
            Some(json!({ "type": result, "requestId": "r1", "ok": true }))
        );
        assert_eq!(
            boat_store_answer(&ask("read", json!("ignored")), &store),
            Some(json!({ "type": result, "requestId": "r1", "ok": true, "value": null }))
        );
        // out of shape is no request on the store, and the store is not asked
        let untouched =
            |_: BoatAsk| -> Result<Option<String>, ()> { panic!("the store was asked") };
        for odd in [
            ask("write", json!("")),
            ask("write", json!(5)),
            ask("write", json!("v".repeat(16_385))),
            ask("erase", json!(null)),
            json!({ "type": "openmausbot:boat-sign-in-store", "requestId": "has space", "op": "read" }).to_string(),
            json!({ "type": "openmausbot:boat-sign-in-store", "op": "read" }).to_string(),
            r#"{"type":"openmausbot:phone-secret-save"}"#.to_owned(),
        ] {
            assert_eq!(boat_store_answer(&odd, &untouched), None, "{odd}");
        }
    }

    fn save(id: &str, target: &str, value: &str) -> String {
        json!({ "type": "openmausbot:phone-secret-save", "requestId": id, "target": target, "value": value }).to_string()
    }

    #[test]
    fn reads_a_phones_secret_only_in_the_shape_the_server_sends() {
        let read = phone_save_request(&save("op_1-a", "composioApiKey", "  ak_live  ")).unwrap();
        assert_eq!(
            (
                read.request_id.as_str(),
                read.target.as_str(),
                read.value.as_str()
            ),
            ("op_1-a", "composioApiKey", "ak_live")
        );
        let long = "v".repeat(4097);
        for (id, target, value) in [
            ("", "t", "v"),
            ("has space", "t", "v"),
            (&"i".repeat(81), "t", "v"),
            ("id", "", "v"),
            ("id", "1starts", "v"),
            ("id", "has-dash", "v"),
            ("id", &"t".repeat(65), "v"),
            ("id", "t", "   "),
            ("id", "t", long.as_str()),
        ] {
            assert!(
                phone_save_request(&save(id, target, value)).is_none(),
                "{id} {target}"
            );
        }
        assert!(phone_save_request(r#"{"type":"openmausbot:phone-secret-save","requestId":"id","target":"t","value":5}"#).is_none());
        assert!(phone_save_request(r#"{"type":"openmausbot:phone-secret-key"}"#).is_none());
    }

    #[test]
    fn keeps_a_phones_secret_once_and_answers_a_retry_the_same() {
        let result = "openmausbot:phone-secret-save-result";
        let kept = std::cell::RefCell::new(Vec::new());
        let keep = |target: &str, value: &str| {
            kept.borrow_mut()
                .push((target.to_owned(), value.to_owned()));
            if value == "refused" {
                Err(format!("  {}  ", "why ".repeat(60)))
            } else {
                Ok(())
            }
        };
        let mut done = Kept::default();
        let ask = |id: &str, target: &str, value: &str| {
            phone_save_request(&save(id, target, value)).unwrap()
        };

        let first = done.result(&ask("a", "openaiApiKey", "sk-1"), &keep);
        assert_eq!(
            first,
            json!({ "type": result, "requestId": "a", "ok": true })
        );
        // a retry of a save that went through is answered from what was kept, and nothing is written again
        assert_eq!(done.result(&ask("a", "openaiApiKey", "sk-1"), &keep), first);
        assert_eq!(kept.borrow().len(), 1);
        // the same operation naming another target is not that operation
        assert_eq!(
            done.result(&ask("a", "mistralApiKey", "sk-1"), &keep),
            json!({ "type": result, "requestId": "a", "ok": false, "error": "The credential save retry did not match" })
        );
        assert_eq!(kept.borrow().len(), 1);

        let refused = done.result(&ask("b", "openaiApiKey", "refused"), &keep);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"].as_str().unwrap().chars().count(), 180);
        assert!(refused["error"].as_str().unwrap().starts_with("why why"));
        // a save that failed is tried again
        assert_eq!(
            done.result(&ask("b", "openaiApiKey", "sk-2"), &keep)["ok"],
            true
        );
        assert_eq!(kept.borrow().len(), 3);
    }

    #[test]
    fn answers_a_phones_secret_over_the_channel_and_hands_the_key_first() {
        let channel = Channel::open().unwrap();
        let mut server = UnixStream::from(channel.theirs.try_clone().unwrap());
        let key = json!({ "type": "openmausbot:phone-secret-key", "keyId": "k" });
        let (asked, heard) = std::sync::mpsc::channel();
        let slow = move |target: &str, value: &str| {
            asked.send((target.to_owned(), value.to_owned())).unwrap();
            std::thread::sleep(Duration::from_millis(80));
            Ok(())
        };
        channel
            .start(
                Arrivals::bind(0, |_: &_| false).unwrap(),
                |_: BoatAsk| Ok(None),
                vec![key.clone()],
                slow,
                Duration::from_secs(60),
                || json!({ "driver": "stopped" }),
            )
            .unwrap();
        use std::io::Write;
        // the same save twice while it is under way, then the same operation with another secret
        for line in [
            save("op", "openaiApiKey", "sk-1"),
            save("op", "openaiApiKey", "sk-1"),
            save("op", "openaiApiKey", "sk-other"),
        ] {
            server.write_all(format!("{line}\n").as_bytes()).unwrap();
        }
        server
            .set_read_timeout(Some(Duration::from_millis(600)))
            .unwrap();
        let heard_by_server: Vec<Value> = BufReader::new(server)
            .lines()
            .map_while(Result::ok)
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect();
        let result = "openmausbot:phone-secret-save-result";
        assert_eq!(heard_by_server[2], key);
        assert_eq!(
            heard_by_server[3..],
            [
                json!({ "type": result, "requestId": "op", "ok": false, "error": "The credential save retry did not match" }),
                json!({ "type": result, "requestId": "op", "ok": true }),
            ]
        );
        assert_eq!(
            heard.try_iter().collect::<Vec<_>>(),
            [("openaiApiKey".to_owned(), "sk-1".to_owned())]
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
