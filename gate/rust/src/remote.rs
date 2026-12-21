use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use ureq::config::RedirectAuthHeaders;
use ureq::http::{HeaderName, HeaderValue, Response};
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, parse_pem};
use ureq::{Agent, Body, Proxy};

use crate::json::{is_js_space, parse, stringify, utf16_len};
use crate::plain_proxy::PlainProxy;
use crate::sse::{Bound, SseEvent, SseReader};

pub const MAX_REMOTE_MCP_BYTES: usize = 32 * 1024 * 1024;
const PROTOCOL_VERSION: &str = "2025-11-25";
const ERROR_BODY_MAX_BYTES: usize = 4_096;
const ABORT_POLL: Duration = Duration::from_millis(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Network(&'static str),
    Status {
        status: u16,
        www_authenticate: Option<String>,
        detail: Option<String>,
    },
    Protocol(&'static str),
    Rpc {
        code: Option<i64>,
        detail: String,
    },
}

const THREAD_STACK: usize = 64 * 1024 * 1024;

/// A thread with room for the deepest JSON a frame may nest.
pub fn spawn(work: impl FnOnce() + Send + 'static) {
    let _ = thread::Builder::new().stack_size(THREAD_STACK).spawn(work);
}

const ABORTED: Failure = Failure::Network("aborted");

/// One request's cancellation: its caller aborts it, or its deadline passes.
pub struct Signal {
    aborted: AtomicBool,
    deadline: Option<Instant>,
}

impl Signal {
    pub fn new(within: Option<Duration>) -> Arc<Self> {
        Arc::new(Signal {
            aborted: AtomicBool::new(false),
            deadline: within.map(|within| Instant::now() + within),
        })
    }

    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    pub fn aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn remaining(&self) -> Option<Duration> {
        self.deadline.map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Http,
    Sse,
}

/// An `http:` or `https:` address without credentials in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    secure: bool,
    host: String,
    port: u16,
    rest: String,
}

impl Address {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_matches(|ch: char| ch <= ' ');
        if text
            .chars()
            .any(|ch| ch <= ' ' || ch == '\\' || ch == '\u{7f}')
        {
            return None;
        }
        let lower = text.get(..8).unwrap_or(text).to_ascii_lowercase();
        let (secure, after) = if lower.starts_with("https://") {
            (true, &text[8..])
        } else if lower.starts_with("http://") {
            (false, &text[7..])
        } else {
            return None;
        };
        let after = after.split('#').next().unwrap_or("");
        let end = after.find(['/', '?']).unwrap_or(after.len());
        let (authority, rest) = after.split_at(end);
        if authority.contains('@') {
            return None;
        }
        let (host, port) = if authority.starts_with('[') {
            let close = authority.find(']')?;
            (&authority[..=close], &authority[close + 1..])
        } else {
            let colon = authority.find(':').unwrap_or(authority.len());
            authority.split_at(colon)
        };
        let port = match port.strip_prefix(':') {
            None if port.is_empty() => None,
            Some("") => None,
            Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => {
                Some(digits.parse().ok()?)
            }
            _ => return None,
        };
        if host.is_empty() || host == "[]" {
            return None;
        }
        Some(Address {
            secure,
            host: host.to_ascii_lowercase(),
            port: port.unwrap_or(if secure { 443 } else { 80 }),
            rest: if rest.starts_with('/') {
                rest.to_owned()
            } else {
                format!("/{rest}")
            },
        })
    }

    pub fn authority(&self) -> String {
        if self.port == if self.secure { 443 } else { 80 } {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn origin(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        format!("{scheme}://{}", self.authority())
    }

    pub fn href(&self) -> String {
        format!("{}{}", self.origin(), self.rest)
    }

    /// Where a reference found at this address points. A relative one stays on this origin by construction.
    pub fn resolve(&self, reference: &str) -> Option<Address> {
        let reference = reference.trim_matches(|ch: char| ch <= ' ');
        if reference
            .chars()
            .any(|ch| ch <= ' ' || ch == '\\' || ch == '\u{7f}')
        {
            return None;
        }
        let scheme_end = reference.find(':').filter(|&colon| {
            colon > 0
                && reference.as_bytes()[0].is_ascii_alphabetic()
                && reference[..colon]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
        });
        if scheme_end.is_some() {
            return Address::parse(reference);
        }
        if reference.starts_with("//") {
            let scheme = if self.secure { "https:" } else { "http:" };
            return Address::parse(&format!("{scheme}{reference}"));
        }
        let reference = reference.split('#').next().unwrap_or("");
        let path = self.rest.split('?').next().unwrap_or("/");
        let rest = if reference.is_empty() {
            self.rest.clone()
        } else if reference.starts_with('/') {
            reference.to_owned()
        } else if reference.starts_with('?') {
            format!("{path}{reference}")
        } else {
            let folder = &path[..=path.rfind('/').unwrap_or(0)];
            format!("{folder}{reference}")
        };
        Some(Address {
            rest,
            ..self.clone()
        })
    }

    fn bare_host(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }
}

#[derive(Clone, Debug)]
pub struct RemoteSpec {
    pub transport: Transport,
    pub url: String,
    pub address: Address,
    pub headers: Vec<(String, String)>,
    wire_headers: Vec<(HeaderName, HeaderValue)>,
}

fn header_value(text: &str) -> Option<HeaderValue> {
    let trimmed = text.trim_matches(['\t', '\n', '\r', ' ']);
    let bytes: Option<Vec<u8>> = trimmed
        .chars()
        .map(|ch| u8::try_from(u32::from(ch)).ok())
        .collect();
    let bytes = bytes?;
    if bytes.iter().any(|&b| b == 0 || b == b'\n' || b == b'\r') {
        return None;
    }
    HeaderValue::from_bytes(&bytes).ok()
}

/// The private proxy configuration, when it names a server this client may call.
pub fn remote_spec(value: &Value) -> Option<RemoteSpec> {
    let record = value.as_object()?;
    let transport = match record.get("type")?.as_str()? {
        "http" => Transport::Http,
        "sse" => Transport::Sse,
        _ => return None,
    };
    let url = record.get("url")?.as_str()?;
    let address = Address::parse(url)?;
    let mut headers = Vec::new();
    let mut wire_headers = Vec::new();
    match record.get("headers") {
        None | Some(Value::Null) => {}
        Some(Value::Object(entries)) => {
            for (name, value) in entries {
                let value = value.as_str()?;
                let wire = HeaderName::from_bytes(name.as_bytes()).ok()?;
                set_header(&mut wire_headers, wire, header_value(value)?);
                headers.push((name.clone(), value.to_owned()));
            }
        }
        Some(_) => return None,
    }
    Some(RemoteSpec {
        transport,
        url: url.trim_matches(|ch: char| ch <= ' ').to_owned(),
        address,
        headers,
        wire_headers,
    })
}

fn set_header(headers: &mut Vec<(HeaderName, HeaderValue)>, name: HeaderName, value: HeaderValue) {
    match headers.iter_mut().find(|(existing, _)| *existing == name) {
        Some(entry) => entry.1 = value,
        None => headers.push((name, value)),
    }
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host.strip_prefix("127.").is_some_and(|rest| {
            rest.split('.').count() == 3
                && rest
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn in_subnet(host: IpAddr, subnet: IpAddr, prefix: u32) -> bool {
    match (host, subnet) {
        (IpAddr::V4(host), IpAddr::V4(subnet)) if prefix <= 32 => {
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            u32::from(host) & mask == u32::from(subnet) & mask
        }
        (IpAddr::V6(host), IpAddr::V6(subnet)) if prefix <= 128 => {
            let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
            u128::from(host) & mask == u128::from(subnet) & mask
        }
        _ => false,
    }
}

/// NO_PROXY by curl's rules: names match themselves and subdomains, IP literals match same-family CIDR entries, `*` matches all, and a port must match.
pub fn bypasses_proxy(target: &Address, no_proxy: &str) -> bool {
    let host = target.bare_host();
    if is_loopback(host) {
        return true;
    }
    let port = target.port.to_string();
    for raw in no_proxy.split(|ch: char| ch == ',' || is_js_space(ch)) {
        let entry = raw.to_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        if let Some((subnet, prefix)) = entry.split_once('/')
            && !subnet.is_empty()
            && !subnet.contains('%')
            && !prefix.is_empty()
            && prefix.bytes().all(|b| b.is_ascii_digit())
        {
            if let (Ok(subnet), Ok(host), Ok(prefix)) = (
                subnet.parse::<IpAddr>(),
                host.parse::<IpAddr>(),
                prefix.parse::<u32>(),
            ) && in_subnet(host, subnet, prefix)
            {
                return true;
            }
            continue;
        }
        let bracketed = entry.strip_prefix('[').and_then(|rest| {
            let (name, after) = rest.split_once(']')?;
            let port = match after.strip_prefix(':') {
                Some(digits)
                    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    Some(digits)
                }
                None if after.is_empty() => None,
                _ => return None,
            };
            (!name.is_empty()).then_some((name, port))
        });
        let (name, entry_port) = match bracketed {
            Some(found) => found,
            None => match entry.split(':').collect::<Vec<_>>()[..] {
                [name, port] => (name, Some(port)),
                _ => (entry.as_str(), None),
            },
        };
        let name = name
            .strip_prefix("*.")
            .or_else(|| name.strip_prefix('.'))
            .unwrap_or(name);
        if entry_port.is_some_and(|entry_port| !entry_port.is_empty() && entry_port != port) {
            continue;
        }
        if !name.is_empty() && (host == name || host.ends_with(&format!(".{name}"))) {
            return true;
        }
    }
    false
}

enum Route {
    Direct,
    Tunnel(Proxy),
    Plain(PlainProxy),
}

/// Through HTTPS_PROXY an `https:` server is tunnelled to; through HTTP_PROXY an `http:` one gets the whole request.
fn route_for(target: &Address, env: &dyn Fn(&str) -> Option<String>) -> Route {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let configured = if target.secure {
        set("HTTPS_PROXY").or_else(|| set("https_proxy"))
    } else {
        set("http_proxy").or_else(|| set("HTTP_PROXY"))
    };
    let Some(configured) = configured else {
        return Route::Direct;
    };
    let no_proxy = [set("no_proxy"), set("NO_PROXY")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(",");
    if bypasses_proxy(target, &no_proxy) {
        return Route::Direct;
    }
    let has_scheme = configured.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
    });
    let address = if has_scheme {
        configured
    } else {
        format!("http://{configured}")
    };
    if !target.secure
        && let Some(plain) = PlainProxy::parse(&address)
    {
        return Route::Plain(plain);
    }
    Proxy::new(&address).map_or(Route::Direct, Route::Tunnel)
}

/// The roots this computer trusts; with NODE_EXTRA_CA_CERTS, those and the certificates in that file.
fn root_certs(env: &dyn Fn(&str) -> Option<String>) -> RootCerts {
    let Some(extra) = env("NODE_EXTRA_CA_CERTS")
        .filter(|path| !path.is_empty())
        .and_then(|path| std::fs::read(path).ok())
    else {
        return RootCerts::PlatformVerifier;
    };
    let mut certs: Vec<Certificate<'static>> = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| Certificate::from_der(cert.as_ref()).to_owned())
        .collect();
    certs.extend(parse_pem(&extra).filter_map(|item| match item {
        Ok(PemItem::Certificate(cert)) => Some(cert),
        _ => None,
    }));
    RootCerts::Specific(Arc::new(certs))
}

fn records(text: &str) -> Vec<Map<String, Value>> {
    match parse(text) {
        Some(Value::Array(entries)) => entries
            .into_iter()
            .filter_map(|entry| match entry {
                Value::Object(record) => Some(record),
                _ => None,
            })
            .collect(),
        Some(Value::Object(record)) => vec![record],
        _ => Vec::new(),
    }
}

fn is_response(message: &Map<String, Value>) -> bool {
    !message.contains_key("method")
        && (message.contains_key("result") || message.contains_key("error"))
}

fn safe_integer(value: &Value) -> Option<i64> {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= SAFE).then_some(number as i64)
}

fn unwrap(mut message: Map<String, Value>) -> Result<Value, Failure> {
    if let Some(error) = message.get("error") {
        return Err(Failure::Rpc {
            code: error.get("code").and_then(safe_integer),
            detail: error
                .as_object()
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("request failed")
                .to_owned(),
        });
    }
    Ok(message.remove("result").unwrap_or(Value::Null))
}

fn answers(message: &Map<String, Value>, id: u64) -> bool {
    message.get("id").and_then(Value::as_f64) == Some(id as f64) && is_response(message)
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn json_error_detail(parsed: &Value) -> Option<String> {
    let record = parsed.as_object()?;
    fn text(value: Option<&Value>) -> Option<&str> {
        value
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|text| !text.is_empty())
    }
    let error = record.get("error");
    if let Some(base) = error
        .and_then(Value::as_object)
        .and_then(|error| text(error.get("message")))
    {
        let supported: Vec<&str> = error
            .and_then(|error| error.get("data"))
            .and_then(Value::as_object)
            .and_then(|data| data.get("supported"))
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|entry| !js_trim(entry).is_empty() && utf16_len(entry) <= 40)
                    .take(8)
                    .map(js_trim)
                    .collect()
            })
            .unwrap_or_default();
        return Some(if supported.is_empty() {
            base.to_owned()
        } else {
            format!("{base} (supported: {})", supported.join(", "))
        });
    }
    text(record.get("error_description"))
        .or_else(|| text(error))
        .or_else(|| text(record.get("detail")))
        .or_else(|| text(record.get("message")))
        .map(str::to_owned)
}

fn header_text(response: &Response<Body>, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

fn http_error_detail(response: Response<Body>) -> Option<String> {
    let content_type = header_text(&response, "content-type").unwrap_or_default();
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime != "application/json" && mime != "application/problem+json" && !mime.ends_with("+json")
    {
        return None;
    }
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(ERROR_BODY_MAX_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > ERROR_BODY_MAX_BYTES {
        return None;
    }
    json_error_detail(&parse(&String::from_utf8_lossy(&body))?)
}

type Reply = Result<Value, Failure>;

enum Endpoint {
    Unopened,
    Opening,
    Ready(String),
    Failed(Failure),
}

struct Stream {
    endpoint: Endpoint,
    pending: HashMap<u64, Sender<Reply>>,
}

pub type OnNotification = Box<dyn Fn(&Map<String, Value>) + Send + Sync>;

/// Whether the server took the extensions the handshake offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extensions {
    Accepted,
    Refused,
}

/// This client never logs a header value.
pub struct RemoteClient {
    target: RemoteSpec,
    agent: Agent,
    plain_proxy: Option<PlainProxy>,
    max_bytes: usize,
    on_notification: OnNotification,
    session_id: Mutex<Option<HeaderValue>>,
    protocol_version: Mutex<Option<String>>,
    extensions: Mutex<Option<Extensions>>,
    next_id: AtomicU64,
    closed: AtomicBool,
    stream: Mutex<Stream>,
}

impl RemoteClient {
    pub fn new(
        target: RemoteSpec,
        env: &dyn Fn(&str) -> Option<String>,
        on_notification: OnNotification,
    ) -> Arc<Self> {
        let tls = TlsConfig::builder().root_certs(root_certs(env)).build();
        let (tunnel, plain_proxy) = match route_for(&target.address, env) {
            Route::Direct => (None, None),
            Route::Tunnel(proxy) => (Some(proxy), None),
            Route::Plain(proxy) => (None, Some(proxy)),
        };
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(20)
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .tls_config(tls)
            .proxy(tunnel)
            .build()
            .into();
        Arc::new(RemoteClient {
            target,
            agent,
            plain_proxy,
            max_bytes: MAX_REMOTE_MCP_BYTES,
            on_notification,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            extensions: Mutex::new(None),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            stream: Mutex::new(Stream {
                endpoint: Endpoint::Unopened,
                pending: HashMap::new(),
            }),
        })
    }

    pub fn extensions(&self) -> Option<Extensions> {
        *self.extensions.lock().unwrap()
    }

    /// A strict server refuses an initialize field it does not know (HTTP 400 or a JSON-RPC error), so a
    /// refused handshake with `extensions` is sent once more without them.
    pub fn initialize(
        self: &Arc<Self>,
        client_name: &str,
        signal: &Arc<Signal>,
        extensions: Option<&Map<String, Value>>,
    ) -> Reply {
        let params = |capabilities: Value| json!({ "protocolVersion": PROTOCOL_VERSION, "capabilities": capabilities, "clientInfo": { "name": client_name, "version": "1" } });
        let result = match extensions.filter(|extensions| !extensions.is_empty()) {
            Some(extensions) => match self.request(
                "initialize",
                Some(params(json!({ "extensions": extensions }))),
                signal,
            ) {
                Ok(result) => {
                    *self.extensions.lock().unwrap() = Some(Extensions::Accepted);
                    result
                }
                Err(failure) => {
                    let refused = matches!(
                        failure,
                        Failure::Rpc { .. } | Failure::Status { status: 400, .. }
                    );
                    if signal.aborted() || !refused {
                        return Err(failure);
                    }
                    *self.session_id.lock().unwrap() = None;
                    *self.extensions.lock().unwrap() = Some(Extensions::Refused);
                    self.request("initialize", Some(params(json!({}))), signal)?
                }
            },
            None => self.request("initialize", Some(params(json!({}))), signal)?,
        };
        if let Some(version) = result.get("protocolVersion").and_then(Value::as_str) {
            let bytes = version.as_bytes();
            let dated = bytes.len() == 10
                && bytes.iter().enumerate().all(|(at, b)| {
                    if at == 4 || at == 7 {
                        *b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                });
            if dated {
                *self.protocol_version.lock().unwrap() =
                    Some(version.min(PROTOCOL_VERSION).to_owned());
            }
        }
        self.notify("notifications/initialized", None, signal)?;
        Ok(result)
    }

    /// The answer, or `aborted` as soon as the signal fires: the exchange itself is left to end on its own thread.
    pub fn request(
        self: &Arc<Self>,
        method: &str,
        params: Option<Value>,
        signal: &Arc<Signal>,
    ) -> Reply {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Failure::Protocol("client closed"));
        }
        if signal.aborted() {
            return Err(ABORTED);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut frame = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(params) = params {
            frame["params"] = params;
        }
        let (reply, answer) = channel::<Reply>();
        let legacy = self.target.transport == Transport::Sse;
        if legacy {
            self.stream
                .lock()
                .unwrap()
                .pending
                .insert(id, reply.clone());
        }
        let (client, exchange) = (Arc::clone(self), Arc::clone(signal));
        spawn(move || {
            if legacy {
                if let Err(failure) = client.sse_post(&frame, &exchange) {
                    client.stream.lock().unwrap().pending.remove(&id);
                    let _ = reply.send(Err(failure));
                }
            } else {
                let _ = reply.send(client.streamable_request(id, &frame, &exchange));
            }
        });
        loop {
            match answer.recv_timeout(ABORT_POLL) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Failure::Network("client closed"));
                }
                Err(RecvTimeoutError::Timeout) if signal.aborted() => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        self.stream.lock().unwrap().pending.remove(&id);
        if method != "initialize" {
            let client = Arc::clone(self);
            spawn(move || {
                let _ = client.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "Request cancelled" })),
                    &Signal::new(Some(Duration::from_secs(2))),
                );
            });
        }
        Err(ABORTED)
    }

    pub fn notify(
        self: &Arc<Self>,
        method: &str,
        params: Option<Value>,
        signal: &Arc<Signal>,
    ) -> Result<(), Failure> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Failure::Protocol("client closed"));
        }
        let mut frame = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(params) = params {
            frame["params"] = params;
        }
        self.send_frame(&frame, signal)
    }

    fn send_frame(self: &Arc<Self>, frame: &Value, signal: &Arc<Signal>) -> Result<(), Failure> {
        if self.target.transport == Transport::Sse {
            return self.sse_post(frame, signal);
        }
        self.post(&self.target.url, frame, signal).map(drop)
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let pending = std::mem::take(&mut self.stream.lock().unwrap().pending);
        for reply in pending.into_values() {
            let _ = reply.send(Err(Failure::Network("client closed")));
        }
        let session = self.session_id.lock().unwrap().clone();
        if session.is_some() && self.target.transport != Transport::Sse {
            let headers = self.headers("application/json, text/event-stream");
            let _ = self.exchange(
                "DELETE",
                &self.target.url,
                headers,
                None,
                Some(Duration::from_secs(2)),
            );
        }
    }

    fn headers(&self, accept: &'static str) -> Vec<(HeaderName, HeaderValue)> {
        let mut headers = self.target.wire_headers.clone();
        set_header(
            &mut headers,
            HeaderName::from_static("accept"),
            HeaderValue::from_static(accept),
        );
        if let Some(session) = self.session_id.lock().unwrap().clone() {
            set_header(
                &mut headers,
                HeaderName::from_static("mcp-session-id"),
                session,
            );
        }
        if let Some(version) = self
            .protocol_version
            .lock()
            .unwrap()
            .as_deref()
            .and_then(|version| HeaderValue::from_str(version).ok())
        {
            set_header(
                &mut headers,
                HeaderName::from_static("mcp-protocol-version"),
                version,
            );
        }
        headers
    }

    fn exchange(
        &self,
        verb: &str,
        url: &str,
        headers: Vec<(HeaderName, HeaderValue)>,
        body: Option<&str>,
        within: Option<Duration>,
    ) -> Option<Response<Body>> {
        if let Some(proxy) = &self.plain_proxy {
            let address = Address::parse(url)?;
            return proxy
                .send(
                    verb,
                    &address.href(),
                    &address.authority(),
                    &headers,
                    body,
                    within,
                )
                .ok();
        }
        match body {
            Some(body) => {
                let mut request = self.agent.post(url).config().timeout_global(within).build();
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.send(body).ok()
            }
            None => {
                let request = if verb == "DELETE" {
                    self.agent.delete(url)
                } else {
                    self.agent.get(url)
                };
                let mut request = request.config().timeout_global(within).build();
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.call().ok()
            }
        }
    }

    fn refused(response: Response<Body>) -> Failure {
        Failure::Status {
            status: response.status().as_u16(),
            www_authenticate: header_text(&response, "www-authenticate"),
            detail: http_error_detail(response),
        }
    }

    fn post(&self, url: &str, frame: &Value, signal: &Signal) -> Result<Response<Body>, Failure> {
        let mut headers = self.headers("application/json, text/event-stream");
        set_header(
            &mut headers,
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );
        let body = stringify(frame);
        let response = self
            .exchange("POST", url, headers, Some(&body), signal.remaining())
            .ok_or_else(|| {
                if signal.aborted() {
                    ABORTED
                } else {
                    Failure::Network("request failed")
                }
            })?;
        if !response.status().is_success() {
            return Err(Self::refused(response));
        }
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .filter(|session| !session.is_empty())
        {
            *self.session_id.lock().unwrap() = Some(session.clone());
        }
        Ok(response)
    }

    fn streamable_request(self: &Arc<Self>, id: u64, frame: &Value, signal: &Signal) -> Reply {
        let response = self.post(&self.target.url, frame, signal)?;
        let content_type = header_text(&response, "content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut body = response.into_body().into_reader();
        let mut chunk = vec![0u8; 64 * 1024];
        let broken = |signal: &Signal| {
            if signal.aborted() {
                ABORTED
            } else {
                Failure::Network("response failed")
            }
        };
        if content_type.starts_with("application/json") {
            let mut text = Vec::new();
            loop {
                let read = body.read(&mut chunk).map_err(|_| broken(signal))?;
                if read == 0 {
                    break;
                }
                if text.len() + read > self.max_bytes {
                    return Err(Failure::Protocol("response too large"));
                }
                text.extend_from_slice(&chunk[..read]);
            }
            let messages = records(&String::from_utf8_lossy(&text));
            self.deliver(&messages);
            return match messages.into_iter().find(|message| answers(message, id)) {
                Some(message) => unwrap(message),
                None => Err(Failure::Protocol("response did not answer the request")),
            };
        }
        if content_type.starts_with("text/event-stream") {
            let mut events = SseReader::new(Bound::WholeStream, self.max_bytes);
            let mut answer = |event: SseEvent| {
                if event.event != "message" {
                    return None;
                }
                let messages = records(&event.data);
                self.deliver(&messages);
                messages.into_iter().find(|message| answers(message, id))
            };
            loop {
                if signal.aborted() {
                    return Err(ABORTED);
                }
                let read = body.read(&mut chunk).map_err(|_| broken(signal))?;
                if read == 0 {
                    break;
                }
                let complete = events
                    .feed(&chunk[..read])
                    .map_err(|_| Failure::Protocol("event stream too large"))?;
                for event in complete {
                    if let Some(message) = answer(event) {
                        return unwrap(message);
                    }
                }
            }
            if let Some(message) = events.finish().and_then(&mut answer) {
                return unwrap(message);
            }
            return Err(Failure::Protocol("event stream ended without the response"));
        }
        Err(Failure::Protocol("unexpected content type"))
    }

    fn fail_stream(&self, failure: Failure) {
        let mut stream = self.stream.lock().unwrap();
        stream.endpoint = Endpoint::Failed(failure.clone());
        for (_, reply) in stream.pending.drain() {
            let _ = reply.send(Err(failure.clone()));
        }
    }

    fn read_stream(self: &Arc<Self>) -> Failure {
        let headers = self.headers("text/event-stream");
        let Some(response) = self.exchange("GET", &self.target.url, headers, None, None) else {
            return Failure::Network("event stream failed");
        };
        if !response.status().is_success() {
            return Self::refused(response);
        }
        let mut body = response.into_body().into_reader();
        let mut events = SseReader::new(Bound::EachEvent, self.max_bytes);
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let read = match body.read(&mut chunk) {
                Ok(0) => return Failure::Network("event stream ended"),
                Ok(read) => read,
                Err(_) => return Failure::Network("event stream failed"),
            };
            if self.closed.load(Ordering::SeqCst) {
                return Failure::Network("event stream ended");
            }
            let Ok(complete) = events.feed(&chunk[..read]) else {
                return Failure::Protocol("event stream too large");
            };
            for event in complete {
                if event.event == "endpoint" {
                    let mut stream = self.stream.lock().unwrap();
                    if matches!(stream.endpoint, Endpoint::Opening) {
                        // Security: every POST to it carries this server's configured headers, so an endpoint on another origin
                        // would hand them to whoever the server names - a loopback port, a private address, another host.
                        stream.endpoint = match self.target.address.resolve(&event.data) {
                            Some(endpoint) if endpoint.origin() == self.target.address.origin() => {
                                Endpoint::Ready(endpoint.href())
                            }
                            _ => Endpoint::Failed(Failure::Protocol("invalid endpoint event")),
                        };
                    }
                    continue;
                }
                if event.event != "message" {
                    continue;
                }
                let messages = records(&event.data);
                self.deliver(&messages);
                for message in messages {
                    if !is_response(&message) {
                        continue;
                    }
                    let waiting = message
                        .get("id")
                        .and_then(Value::as_f64)
                        .filter(|id| id.fract() == 0.0 && *id >= 0.0)
                        .and_then(|id| self.stream.lock().unwrap().pending.remove(&(id as u64)));
                    if let Some(reply) = waiting {
                        let _ = reply.send(unwrap(message));
                    }
                }
            }
        }
    }

    /// The caller's signal covers only the opening: later requests are answered on this stream.
    fn stream_endpoint(self: &Arc<Self>, signal: &Signal) -> Result<String, Failure> {
        {
            let mut stream = self.stream.lock().unwrap();
            if matches!(stream.endpoint, Endpoint::Unopened) {
                stream.endpoint = Endpoint::Opening;
                let client = Arc::clone(self);
                spawn(move || {
                    let failure = client.read_stream();
                    client.fail_stream(failure);
                });
            }
        }
        loop {
            {
                let mut stream = self.stream.lock().unwrap();
                match &stream.endpoint {
                    Endpoint::Ready(endpoint) => return Ok(endpoint.clone()),
                    Endpoint::Failed(failure) => return Err(failure.clone()),
                    _ if signal.aborted() => {
                        stream.endpoint = Endpoint::Failed(Failure::Network("event stream failed"));
                        return Err(Failure::Network("event stream failed"));
                    }
                    _ => {}
                }
            }
            thread::sleep(ABORT_POLL);
        }
    }

    fn sse_post(self: &Arc<Self>, frame: &Value, signal: &Signal) -> Result<(), Failure> {
        let endpoint = self.stream_endpoint(signal)?;
        self.post(&endpoint, frame, signal).map(drop)
    }

    /// Every MCP party must answer ping; other server requests are refused at once, or the server holds its reply until timeout.
    fn deliver(self: &Arc<Self>, messages: &[Map<String, Value>]) {
        for message in messages {
            let Some(method) = message.get("method").and_then(Value::as_str) else {
                continue;
            };
            match message.get("id") {
                None => (self.on_notification)(message),
                Some(id @ (Value::String(_) | Value::Number(_))) => {
                    if self.closed.load(Ordering::SeqCst) {
                        continue;
                    }
                    let frame = if method == "ping" {
                        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                    } else {
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not supported by this client" } })
                    };
                    let client = Arc::clone(self);
                    spawn(move || {
                        let _ =
                            client.send_frame(&frame, &Signal::new(Some(Duration::from_secs(10))));
                    });
                }
                Some(_) => {}
            }
        }
    }
}
