use std::{
    io::{self, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    account::Account,
    approvals::Approvals,
    bots_browser::BotsBrowser,
    channel::{Arrivals, BoatAsk, Channel, OWNER_HEADER, Speaker},
    computer, keychain, phone_link,
    phone_link::PhoneLink,
    relay_token, saved_keys,
};

const BOOT_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct Server {
    pid: i32,
    port: u16,
    owner_token: String,
    exit: Arc<OnceLock<Option<i32>>>,
    /// What the window shows `omb-server` to be let in; the Node server tells its window by the connection.
    pub window_token: Option<String>,
    user_data: PathBuf,
    keys: Arc<Mutex<saved_keys::Keys>>,
    phone_link: Arc<Mutex<Option<PhoneLinkEnd>>>,
    opened_link: Arc<OnceLock<PhoneLink>>,
    speaker: Speaker,
    pub approvals: Arc<Approvals>,
    pub bots_browser: Arc<BotsBrowser>,
}

struct PhoneLinkEnd {
    token: String,
    server: Speaker,
    shares: mpsc::Receiver<Value>,
}

/// Why a key was not saved: `name` is "KeyRejected" when the provider refused the key, "Error" otherwise.
pub struct NotSaved {
    pub name: &'static str,
    pub message: String,
}

impl NotSaved {
    fn error(message: impl Into<String>) -> Self {
        Self {
            name: "Error",
            message: message.into(),
        }
    }
}

impl Server {
    pub fn start(
        node: &Path,
        entry: &Path,
        ui: &Path,
        user_data: &Path,
        home: &Path,
        arrivals: Arrivals<impl Fn(&TcpStream) -> bool + Send + 'static>,
        exited: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> io::Result<Self> {
        let mut channel = Channel::open()?;
        let phone_link = PhoneLinkEnd {
            token: channel.phone_link_token().to_owned(),
            server: channel.speaker(),
            shares: channel.shares(),
        };
        let speaker = channel.speaker();
        let approvals = Arc::new(Approvals::new(channel.speaker(), channel.approvals()));
        let bots_browser = Arc::new(BotsBrowser::new(channel.speaker(), channel.bots_browser()));
        let port = arrivals.port()?;
        let mut keys =
            saved_keys::Keys::open(user_data, || keychain::safe_storage_password(user_data));
        keys.ensure_sign_in_key(new_sign_in_key);
        let saved = &keys.store;
        if let saved_keys::Store::Unreadable(why) = saved {
            eprintln!("omb-shell: saved keys are not loaded this run: {why}");
        }
        let mut command = Command::new(node);
        command
            .arg(entry)
            .env("OMB_PORT", port.to_string())
            .env("OMB_STATIC_DIR", ui)
            .env("OMB_USER_DATA", user_data)
            .stdin(Stdio::null());
        let own = |name: &str| std::env::var(name).ok();
        let managed_apps = saved.managed_apps_env(
            own("OMB_COMPOSIO_BROKER_URL").as_deref(),
            own("OMB_COMPOSIO_BROKER").as_deref(),
        );
        for name in saved_keys::NEVER_INHERITED {
            command.env_remove(name);
        }
        command
            .envs(saved.server_env(keys.sign_ins_locked))
            .envs(managed_apps);
        channel.hand_to(&mut command);
        let child = command.spawn()?;
        let first: Vec<Value> = saved
            .phone_secret_key()
            .into_iter()
            .chain([saved.phone_push_access(&relay_token::service())])
            .collect();
        let keys = Arc::new(Mutex::new(keys));
        let boat_store = {
            let (kept, user_data) = (keys.clone(), user_data.to_owned());
            move |asked: BoatAsk| {
                let mut keys = kept.lock().unwrap_or_else(|held| held.into_inner());
                match asked {
                    BoatAsk::Read => Ok(keys.store.boat_sign_in()),
                    BoatAsk::Keep(value) => keys
                        .keep_boat_sign_in(value.as_deref(), || {
                            keychain::safe_storage_password(&user_data)
                        })
                        .map(|()| None)
                        // The reason only: the sign-in itself never reaches standard error.
                        .map_err(|why| {
                            eprintln!("omb-shell: cloud computer sign-in not kept: {why}")
                        }),
                }
            }
        };
        let owner_token = {
            let home = home.to_owned();
            let (kept, user_data) = (keys.clone(), user_data.to_owned());
            let reach = (
                format!("http://127.0.0.1:{port}"),
                channel.owner_token().to_owned(),
            );
            let save_phone_secret = move |target: &str, value: &str| {
                let mut keys = kept.lock().unwrap_or_else(|held| held.into_inner());
                save_key(
                    &mut keys,
                    (&reach.0, &reach.1),
                    (target, value, &Value::Null),
                    || keychain::safe_storage_password(&user_data),
                )
                .map(drop)
                .map_err(|refused| refused.message)
            };
            channel.start(
                arrivals,
                boat_store,
                first,
                save_phone_secret,
                computer::LOOK_EVERY,
                move || computer::grant(&home),
            )?
        };
        let (pid, exit) = watch(child, exited);
        Ok(Self {
            pid,
            port,
            owner_token,
            exit,
            window_token: None,
            user_data: user_data.to_owned(),
            keys,
            phone_link: Arc::new(Mutex::new(Some(phone_link))),
            opened_link: Arc::default(),
            speaker,
            approvals,
            bots_browser,
        })
    }

    /// `omb-server` in the Node server's place. It takes the port itself and has no private channel, so it treats every
    /// program on this computer alike and nothing is asked of the shell.
    pub fn start_ported(
        program: &Path,
        extension: &Path,
        browser: Option<&Path>,
        data: &Path,
        ui: &Path,
        user_data: &Path,
        port: u16,
        exited: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> io::Result<Self> {
        let mut channel = Channel::open()?;
        let speaker = channel.speaker();
        let approvals = Arc::new(Approvals::new(channel.speaker(), channel.approvals()));
        let bots_browser = Arc::new(BotsBrowser::new(channel.speaker(), channel.bots_browser()));
        let keys = saved_keys::Keys::open(user_data, || keychain::safe_storage_password(user_data));
        let mut child = Command::new(program)
            .arg("--data")
            .arg(data)
            .arg("--port")
            .arg(port.to_string())
            .arg("--pages")
            .arg(ui)
            .arg("--own")
            .arg("--pi-extension")
            .arg(extension)
            .args(
                browser
                    .into_iter()
                    .flat_map(|program| [Path::new("--browser"), program]),
            )
            .arg("--window-token-stdin")
            .stdin(Stdio::piped())
            .spawn()?;
        let token = new_hex_token();
        let stdin = child.stdin.take().expect("stdin was piped");
        writeln!(&stdin, "{token}")?;
        drop(stdin);
        let (pid, exit) = watch(child, exited);
        Ok(Self {
            pid,
            port,
            owner_token: channel.owner_token().to_owned(),
            exit,
            window_token: Some(token),
            user_data: user_data.to_owned(),
            keys: Arc::new(Mutex::new(keys)),
            phone_link: Arc::default(),
            opened_link: Arc::default(),
            speaker,
            approvals,
            bots_browser,
        })
    }

    /// Opens the phone link on this server, whose sidecar is `sidecar`. There is one per server.
    pub fn open_phone_link(&self, node: &Path, sidecar: &Path, home: &Path) -> Option<PhoneLink> {
        let PhoneLinkEnd {
            token,
            server,
            shares,
        } = self.phone_link.lock().ok()?.take()?;
        let this = self.clone();
        let link = PhoneLink::open(phone_link::Host {
            node: node.to_owned(),
            sidecar: sidecar.to_owned(),
            user_data: self.user_data.clone(),
            home: home.to_owned(),
            server_port: self.port,
            token,
            server,
            shares,
            keys: self.keys.clone(),
            save_key: Arc::new(move |name, value, options| this.save_key(name, value, options)),
        });
        let _ = self.opened_link.set(link.clone());
        Some(link)
    }

    /// The MausBot sign-in the phone link uses, whose scripts are in `tools`.
    pub fn account(
        &self,
        node: &Path,
        tools: &Path,
        version: String,
        phone_link: PhoneLink,
    ) -> Account {
        let (user_data, keys) = (self.user_data.clone(), self.keys.clone());
        let server = self.speaker.clone();
        Account::new(
            node.to_owned(),
            tools.to_owned(),
            version,
            self.keys.clone(),
            Arc::new(move || keychain::safe_storage_password(&user_data)),
            move || {
                let access = {
                    let keys = keys.lock().unwrap_or_else(|held| held.into_inner());
                    keys.store.phone_push_access(&relay_token::service())
                };
                let _ = server.say(&access);
                phone_link.signed_in_or_out();
            },
        )
    }

    /// Saves a key as the desktop app does: into the encrypted store first, then live in the server, which is told the
    /// key is kept outside its settings file; a server that refuses it gets the store put back as it was.
    pub fn save_key(&self, name: &str, value: &str, options: &Value) -> Result<Value, NotSaved> {
        let mut keys = self.keys.lock().unwrap_or_else(|held| held.into_inner());
        save_key(
            &mut keys,
            (&self.origin(), &self.owner_token),
            (name, value, options),
            || keychain::safe_storage_password(&self.user_data),
        )
    }

    pub fn saved_keys_unreadable(&self) -> bool {
        let keys = self.keys.lock().unwrap_or_else(|held| held.into_inner());
        matches!(keys.store, saved_keys::Store::Unreadable(_))
    }

    /// Moves a store that could not be read aside, so the next start makes a new one.
    pub fn set_saved_keys_aside(&self) -> io::Result<()> {
        saved_keys::set_aside(&self.user_data)
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn wait_until_listening(&self) -> Result<(), String> {
        let health = format!("{}/api/health", self.origin());
        let started = Instant::now();
        while started.elapsed() < BOOT_TIMEOUT {
            if let Some(code) = self.exit.get() {
                return Err(format!("the server exited before it listened ({code:?})"));
            }
            let answer = ureq::get(&health)
                .timeout(Duration::from_secs(2))
                .call()
                .ok()
                .and_then(|response| response.into_string().ok())
                .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok());
            if answer.is_some_and(|body| body["app"] == "openmausbot") {
                return Ok(());
            }
            thread::sleep(POLL * 4);
        }
        Err(format!(
            "the server did not listen on port {} within {} s",
            self.port,
            BOOT_TIMEOUT.as_secs()
        ))
    }

    pub fn stop(&self) {
        if let Some(phone_link) = self.opened_link.get() {
            phone_link.close();
        }
        if self.exit.get().is_some() {
            return;
        }
        unsafe { libc::kill(self.pid, libc::SIGTERM) };
        let asked = Instant::now();
        while self.exit.get().is_none() {
            if asked.elapsed() > STOP_TIMEOUT {
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
                return;
            }
            thread::sleep(POLL);
        }
    }
}

fn watch(
    mut child: Child,
    exited: impl FnOnce(Option<i32>) + Send + 'static,
) -> (i32, Arc<OnceLock<Option<i32>>>) {
    let pid = child.id() as i32;
    let exit = Arc::new(OnceLock::new());
    let seen = exit.clone();
    thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = seen.set(code);
        exited(code);
    });
    (pid, exit)
}

fn new_hex_token() -> String {
    let mut bytes = [0u8; 32];
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 32 random bytes in base64, the form the server takes its MCP sign-in key in.
fn new_sign_in_key() -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut key = [0u8; 32];
    unsafe { libc::arc4random_buf(key.as_mut_ptr().cast(), key.len()) };
    STANDARD.encode(key)
}

fn save_key(
    keys: &mut saved_keys::Keys,
    (origin, owner_token): (&str, &str),
    (name, value, options): (&str, &str, &Value),
    password: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Value, NotSaved> {
    let secret = value.trim();
    let patch = saved_keys::settings_patch(name, secret, options)
        .ok_or_else(|| NotSaved::error("Unsupported credential"))?;
    let before = keys
        .change(name, secret, password)
        .map_err(NotSaved::error)?;
    let applied = ureq::put(&format!("{origin}/api/config?secretStorage=external"))
        .set("content-type", "application/json")
        .set(OWNER_HEADER, owner_token)
        .send_string(&patch.to_string());
    let refused = match applied {
        Ok(answer) => {
            return Ok(answer
                .into_string()
                .ok()
                .and_then(|body| serde_json::from_str(&body).ok())
                .unwrap_or(Value::Null));
        }
        Err(ureq::Error::Status(status, answer)) => {
            let body: Value = answer
                .into_string()
                .ok()
                .and_then(|body| serde_json::from_str(&body).ok())
                .unwrap_or(Value::Null);
            NotSaved {
                name: if body["code"] == "key_rejected" {
                    "KeyRejected"
                } else {
                    "Error"
                },
                message: body["error"]
                    .as_str()
                    .filter(|said| !said.is_empty())
                    .map_or_else(
                        || format!("Could not save credential (HTTP {status})"),
                        str::to_owned,
                    ),
            }
        }
        Err(error) => NotSaved::error(format!("The embedded bot server is unavailable: {error}")),
    };
    if let Err(error) = keys.put_back(before) {
        eprintln!("omb-shell: the saved keys could not be put back: {error}");
    }
    Err(refused)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        path::{Path, PathBuf},
        sync::mpsc,
        thread,
    };

    use serde_json::{Value, json};

    use super::save_key;
    use crate::saved_keys::{Keys, Store};

    const PASSWORD: &[u8] = b"a test password";

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("omb-shell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A server that answers one request with `status` and `body`, and says what it was asked.
    fn server(
        status: u16,
        body: &'static str,
    ) -> (String, mpsc::Receiver<(String, String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (asked, heard) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut first, mut owner, mut length, mut line) =
                (String::new(), String::new(), 0, String::new());
            while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                let lower = line.to_ascii_lowercase();
                if first.is_empty() {
                    first = line.trim().to_owned();
                }
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if lower.starts_with("x-openmausbot-desktop-owner:") {
                    owner = line.split_once(':').unwrap().1.trim().to_owned();
                }
                line.clear();
            }
            let mut sent = vec![0u8; length];
            reader.read_exact(&mut sent).unwrap();
            asked
                .send((first, owner, String::from_utf8(sent).unwrap()))
                .unwrap();
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        });
        (origin, heard)
    }

    fn reopened(folder: &Path) -> Option<Value> {
        match Keys::open(folder, || Ok(PASSWORD.to_vec())).store {
            Store::Read(saved) => Some(Value::Object(saved)),
            _ => None,
        }
    }

    #[test]
    fn saves_a_key_in_the_store_and_tells_the_server_it_is_kept_outside_its_settings() {
        let folder = folder("save");
        let mut keys = Keys::open(&folder, || panic!("no store to open yet"));
        let (origin, heard) = server(200, "{\"openai\":{\"hasKey\":true}}");
        let saved = save_key(
            &mut keys,
            (&origin, "owner"),
            ("openaiApiKey", "  sk-new  ", &Value::Null),
            || Ok(PASSWORD.to_vec()),
        );
        assert_eq!(saved.ok(), Some(json!({ "openai": { "hasKey": true } })));
        assert_eq!(
            heard.recv().unwrap(),
            (
                "PUT /api/config?secretStorage=external HTTP/1.1".to_owned(),
                "owner".to_owned(),
                "{\"openai\":{\"key\":\"sk-new\"}}".to_owned()
            )
        );
        assert_eq!(reopened(&folder), Some(json!({ "openaiApiKey": "sk-new" })));

        let (origin, _heard) = server(200, "{}");
        let options = json!({ "everyClaudeBot": false });
        assert!(
            save_key(
                &mut keys,
                (&origin, "owner"),
                ("anthropicApiKey", "sk-ant", &options),
                || panic!("the key is held")
            )
            .is_ok()
        );
        assert_eq!(
            reopened(&folder),
            Some(json!({ "anthropicApiKey": "sk-ant", "openaiApiKey": "sk-new" }))
        );

        let (origin, heard) = server(200, "{}");
        assert!(
            save_key(
                &mut keys,
                (&origin, "owner"),
                ("openaiApiKey", " ", &Value::Null),
                || panic!("the key is held")
            )
            .is_ok()
        );
        assert_eq!(heard.recv().unwrap().2, "{\"openai\":{\"key\":\"\"}}");
        assert_eq!(
            reopened(&folder),
            Some(json!({ "anthropicApiKey": "sk-ant" }))
        );
    }

    #[test]
    fn puts_the_store_back_when_the_server_refuses_the_key() {
        let folder = folder("refused");
        let mut keys = Keys::open(&folder, || panic!("no store to open yet"));
        let (origin, _heard) = server(200, "{}");
        assert!(
            save_key(
                &mut keys,
                (&origin, "owner"),
                ("openaiApiKey", "sk-kept", &Value::Null),
                || Ok(PASSWORD.to_vec())
            )
            .is_ok()
        );
        let stored = std::fs::read(folder.join("credentials.bin")).unwrap();

        let (origin, _heard) = server(
            400,
            "{\"code\":\"key_rejected\",\"error\":\"That key was refused\"}",
        );
        let refused = save_key(
            &mut keys,
            (&origin, "owner"),
            ("openaiApiKey", "sk-bad", &Value::Null),
            || panic!("the key is held"),
        )
        .err()
        .unwrap();
        assert_eq!(
            (refused.name, refused.message.as_str()),
            ("KeyRejected", "That key was refused")
        );
        assert_eq!(
            std::fs::read(folder.join("credentials.bin")).unwrap(),
            stored
        );

        let (origin, _heard) = server(500, "not json");
        let failed = save_key(
            &mut keys,
            (&origin, "owner"),
            ("mistralApiKey", "m", &Value::Null),
            || panic!("the key is held"),
        )
        .err()
        .unwrap();
        assert_eq!(
            (failed.name, failed.message.as_str()),
            ("Error", "Could not save credential (HTTP 500)")
        );
        assert_eq!(
            std::fs::read(folder.join("credentials.bin")).unwrap(),
            stored
        );

        let down = save_key(
            &mut keys,
            ("http://127.0.0.1:1", "owner"),
            ("mistralApiKey", "m", &Value::Null),
            || panic!("the key is held"),
        )
        .err()
        .unwrap();
        assert!(
            down.message
                .starts_with("The embedded bot server is unavailable")
        );
        assert_eq!(
            std::fs::read(folder.join("credentials.bin")).unwrap(),
            stored
        );
        // and the next change starts from the keys that were put back
        let (origin, _heard) = server(200, "{}");
        assert!(
            save_key(
                &mut keys,
                (&origin, "owner"),
                ("mistralApiKey", "m", &Value::Null),
                || panic!("the key is held")
            )
            .is_ok()
        );
        assert_eq!(
            reopened(&folder),
            Some(json!({ "mistralApiKey": "m", "openaiApiKey": "sk-kept" }))
        );
    }

    #[test]
    fn a_first_key_the_server_refuses_leaves_no_store() {
        let folder = folder("first");
        let mut keys = Keys::open(&folder, || panic!("no store to open yet"));
        let (origin, _heard) = server(400, "{}");
        assert!(
            save_key(
                &mut keys,
                (&origin, "owner"),
                ("openaiApiKey", "sk", &Value::Null),
                || Ok(PASSWORD.to_vec())
            )
            .is_err()
        );
        assert!(!folder.join("credentials.bin").exists());
    }

    #[test]
    fn writes_nothing_and_asks_the_server_nothing_when_the_key_cannot_be_kept() {
        let folder = folder("unkept");
        let mut keys = Keys::open(&folder, || panic!("no store to open yet"));
        let nowhere = ("http://127.0.0.1:1", "owner");
        let unknown = save_key(&mut keys, nowhere, ("notAKey", "x", &Value::Null), || {
            panic!("not asked")
        })
        .err()
        .unwrap();
        assert_eq!(unknown.message, "Unsupported credential");
        let locked = save_key(
            &mut keys,
            nowhere,
            ("openaiApiKey", "sk", &Value::Null),
            || Err("the keychain refused".to_owned()),
        )
        .err()
        .unwrap();
        assert_eq!(locked.message, "the keychain refused");
        assert!(!folder.join("credentials.bin").exists());

        std::fs::write(folder.join("credentials.bin"), b"v10 not a store").unwrap();
        let mut unreadable = Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        let refused = save_key(
            &mut unreadable,
            nowhere,
            ("openaiApiKey", "sk", &Value::Null),
            || panic!("not asked"),
        )
        .err()
        .unwrap();
        assert_eq!(
            refused.message,
            "The credential store could not be read on this launch, so credentials cannot be saved"
        );
        assert_eq!(
            std::fs::read(folder.join("credentials.bin")).unwrap(),
            b"v10 not a store"
        );
    }
}
