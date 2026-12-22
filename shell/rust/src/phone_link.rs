use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{
    channel::{Channel, Speaker},
    phone_settings::{ROUTES, Settings, paired, paired_file, unpair_at_rest},
    relay_token::{self, Grant, Refused, Relay},
    saved_keys,
    serve::{self, Serve},
    server::NotSaved,
    tailnet,
};

const TICK: Duration = Duration::from_secs(1);
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// A sidecar started for a pairing code gets this long before an empty one goes back to sleep.
const SLEEP_GRACE: Duration = Duration::from_secs(180);
const START_AGAIN_AFTER: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];
const STOP_WAIT: Duration = Duration::from_secs(5);
const CONTROL_WAIT: Duration = Duration::from_secs(4);
const SHARE_WAIT: Duration = Duration::from_secs(5);
const SLEPT: Duration = Duration::from_secs(10);
const FIXED_BY_THE_SHELL: [&str; 4] = [
    "OMB_COMPANION_HOSTED_URL",
    "OMB_COMPANION_INTERNAL_ORIGIN",
    "OMB_PHONE_SECRET_PUBLIC_KEY",
    "OMB_COMPANION_TAILNET_NAME",
];

type Answer = Box<dyn FnOnce(Result<Value, String>) + Send>;

enum Ask {
    Page(Value, Answer),
    Granted(Result<Grant, Refused>),
    TokenRefused,
    Close(Sender<()>),
}

pub type SaveKey = Arc<dyn Fn(&str, &str, &Value) -> Result<Value, NotSaved> + Send + Sync>;

/// What the phone link needs of the server and the app.
pub struct Host {
    pub node: PathBuf,
    /// The sidecar phones connect to: `companion/index.js` in the app.
    pub sidecar: PathBuf,
    pub user_data: PathBuf,
    pub home: PathBuf,
    pub server_port: u16,
    /// What the server knows the sidecar by.
    pub token: String,
    pub server: Speaker,
    /// The server's word on its share over Tailscale.
    pub shares: Receiver<Value>,
    pub keys: Arc<Mutex<saved_keys::Keys>>,
    pub save_key: SaveKey,
}

/// The phone link: the ways into this computer the person turned on, and the sidecar that listens for them. One thread
/// does it all in order, so a start never meets a stop halfway.
#[derive(Clone)]
pub struct PhoneLink(Sender<Ask>);

impl PhoneLink {
    pub fn open(host: Host) -> Self {
        let (asks, asked) = mpsc::channel();
        let own = asks.clone();
        thread::spawn(move || Link::new(host, own).run(&asked));
        Self(asks)
    }

    /// `call` is the bridge's `[operation, ...arguments]`.
    pub fn ask(&self, call: Value, answer: Answer) {
        let _ = self.0.send(Ask::Page(call, answer));
    }

    /// The sign-in changed: the relay's token is asked for with what is saved now.
    pub fn signed_in_or_out(&self) {
        let _ = self.0.send(Ask::TokenRefused);
    }

    /// Ends what would outlive this app.
    pub fn close(&self) {
        let (closed, waited) = mpsc::channel();
        if self.0.send(Ask::Close(closed)).is_ok() {
            let _ = waited.recv_timeout(STOP_WAIT);
        }
    }
}

struct Sidecar {
    process: Child,
    speaker: Speaker,
    control_token: String,
}

struct Link {
    host: Host,
    asks: Sender<Ask>,
    port: u16,
    control_port: u16,
    sidecar: Option<Sidecar>,
    error: Option<String>,
    touched: Instant,
    start_at: Option<(Instant, usize)>,
    look_at: Instant,
    clocks: (Instant, SystemTime),
    relay: Relay,
    share: Value,
    serve: Option<Serve>,
    awake: Option<Child>,
    older_phones: usize,
}

fn port(name: &str, usual: u16) -> u16 {
    std::env::var(name)
        .ok()
        .and_then(|port| port.parse().ok())
        .filter(|port| *port > 0)
        .unwrap_or(usual)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

impl Link {
    fn new(host: Host, asks: Sender<Ask>) -> Self {
        let now = Instant::now();
        Self {
            port: port("OMB_COMPANION_PORT", 8810),
            control_port: port("OMB_CONTROL_PORT", 8811),
            host,
            asks,
            sidecar: None,
            error: None,
            touched: now,
            start_at: None,
            look_at: now,
            clocks: (now, SystemTime::now()),
            relay: Relay::default(),
            share: no_share(),
            serve: None,
            awake: None,
            older_phones: 0,
        }
    }

    fn run(mut self, asked: &Receiver<Ask>) {
        if self.wanted_at_launch() {
            self.start_at = Some((Instant::now(), 0));
        }
        serve::end_leftover(&self.serve_marker());
        self.share_over_tailscale();
        loop {
            match asked.recv_timeout(TICK) {
                Ok(Ask::Page(call, answer)) => answer(self.answer(&call)),
                Ok(Ask::Granted(granted)) => {
                    let before = self.relay.grant.clone();
                    self.relay.answered(granted);
                    if self.relay.grant != before {
                        self.tell_connection();
                    }
                }
                Ok(Ask::TokenRefused) => self.relay.ask_again_now(),
                Ok(Ask::Close(closed)) => {
                    self.serve = None;
                    let _ = closed.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    fn tick(&mut self) {
        if let Some(sidecar) = &mut self.sidecar
            && let Ok(Some(status)) = sidecar.process.try_wait()
        {
            eprintln!("omb-shell: the phone link ended by itself ({status})");
            self.sidecar = None;
        }
        if self.serve.as_mut().is_some_and(Serve::has_ended) {
            eprintln!("omb-shell: tailscale serve ended; listening on the tailnet instead");
            self.serve = None;
            self.share_as(None);
        }
        if let Some((_, tries)) = self.start_at.take_if(|(at, _)| *at <= Instant::now()) {
            self.start();
            if let Some(why) = &self.error {
                eprintln!("omb-shell: the phone link did not start: {why}");
                self.start_at = START_AGAIN_AFTER
                    .get(tries)
                    .map(|wait| (Instant::now() + *wait, tries + 1));
            }
        }
        let (monotonic, wall) =
            std::mem::replace(&mut self.clocks, (Instant::now(), SystemTime::now()));
        // The monotonic clock stands still while the computer sleeps.
        let away = wall.elapsed().unwrap_or_default();
        if away > monotonic.elapsed() + SLEPT {
            self.say(&json!({ "type": "openmausbot:companion-e2e-redial" }));
            self.relay.ask_again_now();
        }
        if self.look_at <= Instant::now() {
            self.look();
        }
        if self.relay.is_due() {
            self.ask_for_relay_token();
        }
    }

    /// What changes without the page asking: whether the relay is needed, an empty sidecar's sleep, the awake hold.
    fn look(&mut self) {
        self.look_at = Instant::now() + LOOK_EVERY;
        let state = self.running_state();
        if let Some(needed) = relay_needed(&state) {
            let held = self.relay.grant.is_some();
            self.relay.need(needed);
            if held && !needed {
                self.tell_connection();
            }
        }
        self.tell_of_older_phones(&state);
        if self.sidecar.is_some() && self.touched.elapsed() > SLEEP_GRACE && is_idle(&state) {
            eprintln!("omb-shell: phone link: nothing paired and no code open; sleeping");
            self.stop();
        }
        self.keep_awake();
    }

    /// How many paired phones have an app too old for the encrypted connection and lost their way in: the server says so
    /// where it matters.
    fn tell_of_older_phones(&mut self, state: &Value) {
        let Some(devices) = state["devices"]
            .as_array()
            .filter(|_| state["error"].is_null() && state["devicesUnreadable"] != true)
        else {
            return;
        };
        let older = if self.keys().store.older_phones_lost_their_way() {
            devices
                .iter()
                .filter(|device| !device["e2eAt"].is_i64())
                .count()
        } else {
            0
        };
        if older != self.older_phones {
            self.older_phones = older;
            let _ = self
                .host
                .server
                .say(&json!({ "type": "openmausbot:phone-link", "olderPhoneApps": older }));
        }
    }

    fn settings(&self) -> Settings {
        Settings::read(&self.host.user_data)
    }

    fn change(&self, change: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
        let mut settings = self.settings();
        change(&mut settings);
        settings
            .write(&self.host.user_data)
            .map_err(|error| format!("The phone settings could not be saved: {error}"))?;
        Ok(settings)
    }

    fn turn(&mut self, route: &str, on: bool) -> Result<(), String> {
        let settings = self.change(|settings| settings.turn(route, on, now_ms()))?;
        self.listen_as(&settings);
        Ok(())
    }

    fn listen_as(&self, settings: &Settings) {
        if self.sidecar.is_some()
            && let Err(why) = self.control("PUT", "/routes", Some(settings.direct()))
        {
            eprintln!("omb-shell: phone link: its ways in were not changed: {why}");
        }
    }

    fn wanted_at_launch(&self) -> bool {
        self.settings().any_on()
            && paired(&paired_file(&self.host.home)).is_some_and(|devices| !devices.is_empty())
    }

    fn answer(&mut self, call: &Value) -> Result<Value, String> {
        let flag = |at: usize| call[at] == true;
        let text = |at: usize| call[at].as_str().unwrap_or_default();
        let id = is_device_id(text(1));
        match text(0) {
            "state" => {}
            "start" => {
                self.start_at = None;
                self.start();
                if self.error.is_none() {
                    let asked = call[1].as_array();
                    for route in ["wifi", "relay"] {
                        if asked.is_none_or(|routes| routes.iter().any(|asked| asked == route)) {
                            self.turn(route, true)?;
                        }
                    }
                    self.touched = Instant::now();
                }
                self.look();
            }
            "stop" => {
                self.start_at = None;
                self.change(|settings| {
                    for route in ROUTES {
                        settings.turn(route, false, 0);
                    }
                })?;
                self.share_over_tailscale();
                self.stop();
                self.look();
            }
            "keepAwake" => {
                self.change(|settings| settings.keep_awake = flag(1))?;
                self.keep_awake();
            }
            "probeTailscale" => {
                return Ok(match tailnet::check() {
                    Ok(tailnet) => {
                        json!({ "state": "ready", "name": tailnet.name, "https": tailnet.https })
                    }
                    Err(state) => json!({ "state": state }),
                });
            }
            "refreshTailscale" if self.settings().routes.tailscale.on => {
                return self.with_tailscale(|tailscale, name| tailscale.name = Some(name));
            }
            "refreshTailscale" => {}
            "setTailscale" => return self.turn_tailscale(flag(1)),
            "setTailscaleComputers" => return self.lend_over_tailscale(flag(1)),
            "setRoute" if text(1) == "tailscale" => return self.turn_tailscale(flag(2)),
            "setRoute" if text(1) == "https" && flag(2) => {
                return Err("The HTTPS address is not available in this app.".to_owned());
            }
            "setRoute" if ROUTES.contains(&text(1)) => {
                self.turn(text(1), flag(2))?;
                self.look();
                if flag(2) {
                    self.wake();
                }
            }
            "setRoute" => {}
            "dismissNotice" => {
                self.change(|settings| settings.notices.retain(|notice| notice != text(1)))?;
            }
            "pairing" => {
                self.touched = Instant::now();
                return Ok(self.pairing(flag(1), call[2].as_str()));
            }
            "renewPairing" if self.sidecar.is_some() => {
                return Ok(match self.control("POST", "/pairing/renew", None) {
                    Ok(state) => self.told(&self.running(state)),
                    Err(_) => self.pairing(true, None),
                });
            }
            "renewPairing" => {}
            "cloudDesktop" if id && self.sidecar.is_some() => {
                self.allow("cloud-desktop", text(1), flag(2))?;
            }
            "browserControl" if id && self.sidecar.is_some() => {
                self.allow("browser-control", text(1), flag(2))?;
            }
            "cloudDesktop" | "browserControl" => {}
            "revoke" if id => {
                self.unpair(text(1))?;
                self.look();
            }
            "revoke" => {}
            "routes" if id && matches!(text(2), "any" | "local") && self.sidecar.is_some() => {
                let path = format!("/devices/{}/routes", text(1));
                self.control("PUT", &path, Some(json!({ "routes": call[2] })))?;
                self.look();
            }
            "routes" => {}
            other => return Err(format!("{other} is not available in this shell")),
        }
        Ok(self.told(&self.running_state()))
    }

    fn allow(&self, what: &str, device: &str, allowed: bool) -> Result<(), String> {
        let method = if allowed { "POST" } else { "DELETE" };
        self.control(method, &format!("/devices/{device}/{what}"), None)
            .map(drop)
    }

    fn unpair(&mut self, device: &str) -> Result<(), String> {
        if self.sidecar.is_some() {
            return self
                .control("DELETE", &format!("/devices/{device}"), None)
                .map(drop);
        }
        // Another sidecar keeps its phones in memory and would save the removed one back.
        if std::net::TcpStream::connect(("127.0.0.1", self.control_port)).is_ok() {
            return Err(self.port_is_taken());
        }
        unpair_at_rest(&paired_file(&self.host.home), device)
    }

    fn port_is_taken(&self) -> String {
        format!(
            "port {} is already serving another companion — stop it and try again",
            self.control_port
        )
    }

    fn pairing(&mut self, open: bool, expected: Option<&str>) -> Value {
        if self.sidecar.is_none() {
            return self.told(&self.running_state());
        }
        let asked = match (open, expected) {
            (true, _) => self.control("POST", "/pairing", None),
            (false, None) => self.control("DELETE", "/pairing", None),
            (false, Some(token)) => {
                let token = if is_pairing_token(token) {
                    token
                } else {
                    "invalid-pairing-token"
                };
                self.control("DELETE", &format!("/pairing?expectedToken={token}"), None)
            }
        };
        self.look();
        match asked {
            Ok(state) => self.told(&self.running(state)),
            Err(_) => {
                let mut state = self.running_state();
                if state["error"].is_null() {
                    state["error"] = json!("Phone pairing could not be updated.");
                }
                self.told(&state)
            }
        }
    }

    fn wake(&mut self) {
        if self.sidecar.is_none() && self.wanted_at_launch() {
            self.start();
        }
    }

    fn start(&mut self) {
        if self.sidecar.is_some() {
            return;
        }
        self.error = self.start_sidecar().err();
        if self.error.is_none() {
            self.look();
        }
    }

    fn start_sidecar(&mut self) -> Result<(), String> {
        let not_started = |error: std::io::Error| {
            eprintln!("omb-shell: phone link: {error}");
            "the companion process could not be started".to_owned()
        };
        let channel = Channel::open().map_err(not_started)?;
        let settings = self.settings();
        let direct = &settings.routes;
        let ways: Vec<&str> = [("wifi", direct.wifi.on), ("tailscale", direct.tailscale.on)]
            .into_iter()
            .filter_map(|(name, on)| on.then_some(name))
            .collect();
        let mut command = Command::new(&self.host.node);
        command.arg(&self.host.sidecar);
        for name in FIXED_BY_THE_SHELL {
            command.env_remove(name);
        }
        for name in saved_keys::NEVER_INHERITED {
            command.env_remove(name);
        }
        command
            .env("OMB_PORT", self.host.server_port.to_string())
            .env("OMB_COMPANION_PORT", self.port.to_string())
            .env("OMB_CONTROL_PORT", self.control_port.to_string())
            .env("OMB_COMPANION_ROUTES", ways.join(","))
            .stdin(Stdio::null());
        if let Some(name) = direct
            .tailscale
            .name
            .as_ref()
            .filter(|_| direct.tailscale.on)
        {
            command.env("OMB_COMPANION_TAILNET_NAME", name);
        }
        if let Some(key) = self.keys().store.phone_secret_public_key() {
            command.env("OMB_PHONE_SECRET_PUBLIC_KEY", key);
        }
        channel.hand_to(&mut command);
        let process = command.spawn().map_err(not_started)?;
        let control_token = channel.owner_token().to_owned();
        let speaker = channel.speaker();
        let _ = speaker.say(&json!({
            "type": "openmausbot:companion-mutation-token",
            "token": self.host.token,
            "controlToken": control_token,
        }));
        let hears = channel.into_reader();
        let (asks, save_key, answers) = (
            self.asks.clone(),
            self.host.save_key.clone(),
            speaker.clone(),
        );
        thread::spawn(move || {
            for line in BufReader::new(hears).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match message["type"].as_str() {
                    Some("openmausbot:companion-e2e-token-rejected") => {
                        let _ = asks.send(Ask::TokenRefused);
                    }
                    Some("openmausbot:companion-provider-key") => {
                        let (status, body) = save_phones_key(&message["patch"], &*save_key);
                        let _ = answers.say(&json!({
                            "type": "openmausbot:companion-provider-key-result",
                            "id": message["id"], "status": status, "body": body,
                        }));
                    }
                    _ => {}
                }
            }
        });
        self.sidecar = Some(Sidecar {
            process,
            speaker,
            control_token,
        });
        self.tell_connection();
        let started = self.wait_until_it_answers();
        if started.is_err() {
            self.stop();
        }
        started
    }

    fn wait_until_it_answers(&mut self) -> Result<(), String> {
        for _ in 0..40 {
            let Some(sidecar) = &mut self.sidecar else {
                break;
            };
            if !matches!(sidecar.process.try_wait(), Ok(None)) {
                return Err("the companion could not start — check the log".to_owned());
            }
            let pid = sidecar.process.id();
            if let Ok(state) = self.control("GET", "/state", None) {
                // A sidecar started by hand answers on the port the same way.
                return if state["pid"] == pid || state["pid"].is_null() {
                    Ok(())
                } else {
                    Err(self.port_is_taken())
                };
            }
            thread::sleep(Duration::from_millis(150));
        }
        Err("the companion did not come up in time".to_owned())
    }

    fn stop(&mut self) {
        self.error = None;
        if let Some(mut sidecar) = self.sidecar.take() {
            unsafe { libc::kill(sidecar.process.id() as i32, libc::SIGTERM) };
            let asked = Instant::now();
            while matches!(sidecar.process.try_wait(), Ok(None)) {
                if asked.elapsed() > STOP_WAIT {
                    let _ = sidecar.process.kill();
                    let _ = sidecar.process.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    fn say(&self, message: &Value) {
        if let Some(sidecar) = &self.sidecar {
            let _ = sidecar.speaker.say(message);
        }
    }

    /// The encrypted connection's key and, once there is one, the relay's token.
    fn tell_connection(&self) {
        if let Some(key) = self.keys().store.connection_key() {
            let relay = self.relay.grant.as_ref().map(
                |grant| json!({ "hostId": grant.host_id, "nodes": grant.nodes, "relayToken": grant.token }),
            );
            self.say(&json!({ "type": "openmausbot:companion-e2e", "transportKey": key, "relay": relay }));
        }
    }

    fn ask_for_relay_token(&self) {
        let credential = {
            let keys = self.keys();
            keys.store
                .connection_key()
                .and(keys.store.saved("companionInstallationCredential"))
                .filter(|credential| relay_token::is_installation_credential(credential))
                .map(str::to_owned)
        };
        let devices = paired(&paired_file(&self.host.home)).unwrap_or_default();
        let encrypted = devices
            .iter()
            .filter(|device| device["e2eAt"].is_i64())
            .count();
        let counts = (encrypted, devices.len() - encrypted);
        let version = std::env::var("OMB_APP_VERSION").unwrap_or_default();
        let asks = self.asks.clone();
        thread::spawn(move || {
            let granted = credential.map_or(Err(Refused::SignIn), |credential| {
                relay_token::fetch(&credential, &version, counts)
            });
            if let Err(why) = &granted {
                eprintln!("omb-shell: phone link: no relay token: {why:?}");
            }
            let _ = asks.send(Ask::Granted(granted));
        });
    }

    fn keys(&self) -> std::sync::MutexGuard<'_, saved_keys::Keys> {
        self.host
            .keys
            .lock()
            .unwrap_or_else(|held| held.into_inner())
    }

    fn control(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        let sidecar = self
            .sidecar
            .as_ref()
            .ok_or("the companion is not running")?;
        let request = ureq::request(
            method,
            &format!("http://127.0.0.1:{}{path}", self.control_port),
        )
        .timeout(CONTROL_WAIT)
        .set("x-openmausbot-control-token", &sidecar.control_token);
        let answered = match body {
            Some(body) => request
                .set("content-type", "application/json")
                .send_string(&body.to_string()),
            None => request.call(),
        };
        match answered {
            Ok(answer) | Err(ureq::Error::Status(404, answer)) => answer
                .into_string()
                .ok()
                .and_then(|body| serde_json::from_str(&body).ok())
                .ok_or_else(|| "the companion is not responding".to_owned()),
            Err(ureq::Error::Status(status, _)) => Err(format!("companion control {status}")),
            Err(ureq::Error::Transport(_)) => Err("the companion is not responding".to_owned()),
        }
    }

    fn running(&self, state: Value) -> Value {
        let mut told = self.settings().told();
        told["enabled"] = json!(true);
        merged(told, state)
    }

    fn running_state(&self) -> Value {
        let error = if self.sidecar.is_some() {
            match self.control("GET", "/state", None) {
                Ok(state) => return self.running(state),
                Err(_) => Some("the companion is not responding".to_owned()),
            }
        } else {
            self.error.clone()
        };
        let devices: Vec<Value> = if self.sidecar.is_some() {
            Vec::new()
        } else {
            paired(&paired_file(&self.host.home))
                .unwrap_or_default()
                .into_iter()
                .map(|mut device| {
                    if let Some(device) = device.as_object_mut() {
                        device.remove("tokenHash");
                    }
                    device
                })
                .collect()
        };
        let mut told = merged(
            self.settings().told(),
            json!({
                "enabled": self.sidecar.is_some(), "port": self.port, "devices": devices,
                "connectedDeviceIds": [], "pairing": null,
            }),
        );
        if let Some(error) = error {
            told["error"] = json!(error);
        }
        told
    }

    fn told(&self, state: &Value) -> Value {
        merged(
            state.clone(),
            json!({
                "managedConnection": { "status": "unconfigured", "configured": false, "ready": false },
                "tailnetShare": self.share,
                "relayToken": self.relay.told(),
            }),
        )
    }

    fn with_tailscale(
        &mut self,
        change: impl FnOnce(&mut crate::phone_settings::Tailscale, String),
    ) -> Result<Value, String> {
        match tailnet::check() {
            Ok(tailnet) => {
                let settings = self.change(|settings| {
                    settings.turn("tailscale", true, now_ms());
                    change(&mut settings.routes.tailscale, tailnet.name);
                })?;
                self.listen_as(&settings);
                self.share_over_tailscale();
                Ok(self.told(&self.running_state()))
            }
            Err(problem) => Ok(merged(
                self.told(&self.running_state()),
                json!({ "tailscaleProblem": problem }),
            )),
        }
    }

    fn turn_tailscale(&mut self, on: bool) -> Result<Value, String> {
        if on {
            let told = self.with_tailscale(|tailscale, name| {
                tailscale.name = Some(name);
                tailscale.for_share = false;
            })?;
            if !told["tailscaleProblem"].is_null() {
                return Ok(told);
            }
            self.wake();
        } else {
            self.turn("tailscale", false)?;
            self.share_over_tailscale();
        }
        Ok(self.told(&self.running_state()))
    }

    /// Whether the person's other computers may open this one's server over Tailscale. Turning it on turns an off route
    /// on, marked as the share's; turning it off turns a route so marked off again unless a device is paired.
    fn lend_over_tailscale(&mut self, on: bool) -> Result<Value, String> {
        let route = self.settings().routes.tailscale;
        match (on, route.on) {
            (true, false) => {
                return self.with_tailscale(|tailscale, name| {
                    tailscale.name = Some(name);
                    tailscale.computers = true;
                    tailscale.for_share = true;
                });
            }
            (false, false) => {}
            (false, true)
                if route.for_share
                    && paired(&paired_file(&self.host.home))
                        .is_some_and(|devices| devices.is_empty()) =>
            {
                self.turn("tailscale", false)?;
                self.share_over_tailscale();
            }
            (_, true) => {
                self.change(|settings| settings.routes.tailscale.computers = on)?;
                self.share_over_tailscale();
            }
        }
        Ok(self.told(&self.running_state()))
    }

    fn serve_marker(&self) -> PathBuf {
        self.host.user_data.join("tailnet-serve.marker")
    }

    /// Opens this computer's server to the person's other computers over Tailscale, or closes it: behind
    /// `tailscale serve` where the tailnet hands out certificates, else on the tailnet addresses themselves.
    fn share_over_tailscale(&mut self) {
        let route = self.settings().routes.tailscale;
        if !(route.on && route.computers) {
            self.serve = None;
            if self.share["on"] == true {
                self.tell_share(None);
                self.share = no_share();
            }
            return;
        }
        let ready = tailnet::check();
        self.serve.take_if(|serve| {
            ready
                .as_ref()
                .is_ok_and(|tailnet| tailnet.name != serve.name)
        });
        if self.serve.is_none()
            && let Ok(tailnet) = ready.as_ref()
            && tailnet.https
        {
            self.serve = Serve::start(tailnet, self.host.server_port, &self.serve_marker())
                .inspect_err(|why| {
                    eprintln!(
                        "omb-shell: no tailscale serve ({why}); listening on the tailnet instead"
                    );
                })
                .ok();
        }
        self.share_as(ready.as_ref().err().copied());
    }

    fn share_as(&mut self, problem: Option<&'static str>) {
        let share = self.serve.as_ref().map(Serve::share).or_else(|| {
            let name = match tailnet::check() {
                Ok(tailnet) => Some(tailnet.name),
                Err(_) => self.settings().routes.tailscale.name,
            };
            name.filter(|name| tailnet::is_tailnet_name(name))
                .map(|name| json!({ "name": name }))
        });
        let origin = self.tell_share(share);
        let problem = match problem {
            _ if origin.is_string() => Value::Null,
            Some(state) => json!(state),
            None => json!("not-listening"),
        };
        self.share = json!({
            "on": true, "origin": origin, "https": self.serve.is_some(), "problem": problem,
        });
    }

    /// The address the server says it answers at.
    fn tell_share(&self, share: Option<Value>) -> Value {
        while self.host.shares.try_recv().is_ok() {}
        self.host
            .server
            .say(&json!({ "type": "openmausbot:tailnet-share", "share": share }))
            .ok()
            .and_then(|()| self.host.shares.recv_timeout(SHARE_WAIT).ok())
            .map_or(Value::Null, |answer| answer["origin"].clone())
    }

    /// Holds the computer awake while something can reach it and the person asked for that.
    fn keep_awake(&mut self) {
        let hold =
            self.settings().keep_awake && (self.sidecar.is_some() || self.share["on"] == true);
        match (&mut self.awake, hold) {
            (None, true) => {
                self.awake = Command::new("/usr/bin/caffeinate")
                    .args(["-i", "-w", &std::process::id().to_string()])
                    .stdin(Stdio::null())
                    .spawn()
                    .ok();
            }
            (Some(held), false) => {
                let _ = held.kill();
                let _ = held.wait();
                self.awake = None;
            }
            _ => {}
        }
    }
}

fn no_share() -> Value {
    json!({ "on": false, "origin": null, "https": false, "problem": null })
}

fn merged(mut state: Value, over: Value) -> Value {
    if let (Some(state), Value::Object(over)) = (state.as_object_mut(), over) {
        state.extend(over);
    }
    state
}

/// None when that can't be told, which changes nothing.
fn relay_needed(state: &Value) -> Option<bool> {
    if state["enabled"] != true || state["routes"]["relay"]["on"] != true {
        return Some(false);
    }
    if !state["error"].is_null() || state["devicesUnreadable"] == true {
        return None;
    }
    let devices = state["devices"].as_array()?;
    Some(!state["pairing"].is_null() || devices.iter().any(|device| device["routes"] != "local"))
}

fn is_idle(state: &Value) -> bool {
    state["enabled"] == true
        && state["error"].is_null()
        && state["devicesUnreadable"] != true
        && state["devices"].as_array().is_some_and(Vec::is_empty)
        && state["pairing"].is_null()
}

fn is_word(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_device_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && is_word(id)
}

fn is_pairing_token(token: &str) -> bool {
    token
        .strip_prefix("omb_pair_")
        .is_some_and(|secret| secret.len() == 43 && is_word(secret))
}

fn save_phones_key(
    patch: &Value,
    save: &(dyn Fn(&str, &str, &Value) -> Result<Value, NotSaved> + Send + Sync),
) -> (u16, Value) {
    let Some((name, value, options)) = saved_keys::phones_key(patch) else {
        return (
            403,
            json!({ "error": "From a phone, only API keys can be changed. Change other settings on your computer." }),
        );
    };
    match save(name, &value, &options) {
        Ok(status) => (200, status),
        Err(refused) => {
            let status = if refused.name == "KeyRejected" {
                400
            } else {
                503
            };
            (status, json!({ "error": refused.message }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, Mutex, mpsc},
        time::{Duration, Instant},
    };

    use serde_json::{Value, json};

    use super::{Host, PhoneLink, is_idle, is_pairing_token, relay_needed};
    use crate::{channel::Channel, saved_keys::Keys};

    #[test]
    fn the_relay_is_needed_only_for_a_phone_that_may_use_it() {
        let state = |change: &dyn Fn(&mut Value)| {
            let mut state = json!({ "enabled": true, "routes": { "relay": { "on": true } }, "devices": [{ "id": "a" }], "pairing": null });
            change(&mut state);
            relay_needed(&state)
        };
        assert_eq!(state(&|_| {}), Some(true));
        assert_eq!(
            state(&|state| state["devices"][0]["routes"] = json!("local")),
            Some(false)
        );
        assert_eq!(
            state(&|state| {
                state["devices"] = json!([]);
                state["pairing"] = json!({ "code": "1" });
            }),
            Some(true)
        );
        assert_eq!(state(&|state| state["enabled"] = json!(false)), Some(false));
        assert_eq!(
            state(&|state| state["routes"]["relay"]["on"] = json!(false)),
            Some(false)
        );
        assert_eq!(state(&|state| state["error"] = json!("x")), None);
        assert_eq!(state(&|state| state["devices"] = json!(null)), None);
    }

    #[test]
    fn sleeps_only_when_surely_empty() {
        let empty = json!({ "enabled": true, "devices": [], "pairing": null });
        assert!(is_idle(&empty));
        for (field, busy) in [
            ("devices", json!([{}])),
            ("devices", json!(null)),
            ("pairing", json!({})),
            ("error", json!("x")),
            ("devicesUnreadable", json!(true)),
            ("enabled", json!(false)),
        ] {
            let mut state = empty.clone();
            state[field] = busy;
            assert!(!is_idle(&state), "{field}");
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn starts_pairs_and_stops_the_real_sidecar() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let folder = std::env::temp_dir().join(format!("omb-shell-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (port, control) = (free_port(), free_port());
        // Read once by this test's own link and handed to the sidecar it starts.
        unsafe {
            std::env::set_var("OMB_COMPANION_PORT", port.to_string());
            std::env::set_var("OMB_CONTROL_PORT", control.to_string());
            std::env::set_var("OMB_COMPANION_DIR", folder.join("phones"));
            std::env::set_var("OMB_COMPANION_BONJOUR", "0");
        }
        let server = Channel::open().unwrap();
        let (_shares, shares) = mpsc::channel();
        let link = PhoneLink::open(Host {
            node: PathBuf::from("node"),
            sidecar: repo.join("companion/src/index.ts"),
            user_data: folder.clone(),
            home: folder.clone(),
            server_port: free_port(),
            token: "t".repeat(43),
            server: server.speaker(),
            shares,
            keys: Arc::new(Mutex::new(Keys::open(&folder, || Err(String::new())))),
            save_key: Arc::new(|_, _, _| panic!("no phone saves a key here")),
        });
        let ask = |call: Value| {
            let (answer, answered) = mpsc::channel();
            link.ask(
                call,
                Box::new(move |state| {
                    let _ = answer.send(state);
                }),
            );
            answered.recv_timeout(Duration::from_secs(30)).unwrap()
        };
        let listens = |port: u16| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();

        assert_eq!(ask(json!(["state"])).unwrap()["enabled"], false);
        let started = ask(json!(["start", ["wifi"]])).unwrap();
        assert_eq!(
            (&started["enabled"], &started["error"]),
            (&json!(true), &Value::Null),
            "{started}"
        );
        assert_eq!(started["routes"]["wifi"]["on"], true);
        assert_eq!(started["routes"]["relay"]["on"], false);
        let waited = Instant::now();
        while !listens(port) && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(listens(port));

        let opened = ask(json!(["pairing", true])).unwrap();
        let token = opened["pairing"]["token"].as_str().unwrap().to_owned();
        assert!(is_pairing_token(&token), "{token}");
        let kept = ask(json!(["pairing", false, "omb_pair_of_another"])).unwrap();
        assert_eq!(kept["pairing"]["token"], json!(token));
        let closed = ask(json!(["pairing", false, token])).unwrap();
        assert_eq!(closed["pairing"], Value::Null);
        assert!(ask(json!(["setRoute", "https", true])).is_err());
        assert!(ask(json!(["somethingElse"])).is_err());

        let stopped = ask(json!(["stop"])).unwrap();
        assert_eq!(stopped["enabled"], false);
        assert_eq!(stopped["routes"]["wifi"]["on"], false);
        assert!(!listens(port) && !listens(control));
    }

    #[test]
    fn saves_a_phones_key_and_nothing_else_of_a_phones() {
        let save = |name: &str, value: &str, _: &Value| {
            assert_eq!((name, value), ("openaiApiKey", "sk"));
            Ok(json!({ "ok": true }))
        };
        assert_eq!(
            super::save_phones_key(&json!({ "openai": { "key": "sk" } }), &save),
            (200, json!({ "ok": true }))
        );
        assert_eq!(
            super::save_phones_key(&json!({ "features": {} }), &save).0,
            403
        );
    }
}
