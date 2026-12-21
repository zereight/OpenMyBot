use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::apps::ui_extensions;
use crate::json::{cut_at, is_js_space, parse, request_key, stringify, utf16_len};
use crate::redact::redact_secrets_in_text;
use crate::remote::{Extensions, Failure, RemoteClient, RemoteSpec, Signal, spawn};

const PROTOCOL_VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
const REMOTE_ERROR_CHARS: usize = 1_000;
const CREDENTIALS_REFUSED: &str = "This MCP server refused its credentials (HTTP 401). If it uses a sign-in, send the message again: OpenMyBot refreshes sign-ins when a message starts. If it still fails, open Plugins → MCP servers and sign in to it again, or check its header values.";

fn form_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .filter(|_| bytes[at] == b'%')
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(if bytes[at] == b'+' { b' ' } else { bytes[at] });
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn auth_payload(header: &str) -> Option<&str> {
    let scheme_end = header.find(is_js_space)?;
    let scheme = header[..scheme_end].to_ascii_lowercase();
    ["bearer", "basic", "token", "digest", "apikey", "api-key"]
        .contains(&scheme.as_str())
        .then(|| header[scheme_end..].trim_matches(is_js_space))
        .filter(|payload| !payload.is_empty())
}

/// Configured values (address parts, header values) a remote error must never echo, longest first.
pub fn configured_values(spec: &RemoteSpec) -> Vec<String> {
    let mut values = vec![spec.url.clone(), spec.address.href()];
    let rest = spec.address.href()[spec.address.origin().len()..].to_owned();
    let (path, query) = rest.split_once('?').unwrap_or((&rest, ""));
    values.push(format!("{}{path}", spec.address.origin()));
    if path.len() > 1 {
        values.push(path.to_owned());
    }
    values.extend(
        path.split('/')
            .filter(|segment| utf16_len(segment) >= 16)
            .map(str::to_owned),
    );
    values.extend(
        query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| form_decoded(pair.split_once('=').map_or("", |(_, value)| value)))
            .filter(|value| utf16_len(value) >= 4),
    );
    for (_, value) in &spec.headers {
        let trimmed = value.trim_matches(is_js_space);
        values.push(trimmed.to_owned());
        values.extend(auth_payload(trimmed).map(str::to_owned));
        values.extend(
            value
                .split(is_js_space)
                .filter(|word| utf16_len(word) >= 8)
                .map(str::to_owned),
        );
    }
    let mut unique: Vec<String> = Vec::new();
    for value in values {
        if utf16_len(&value) >= 4 && !unique.contains(&value) {
            unique.push(value);
        }
    }
    unique.sort_by_key(|value| std::cmp::Reverse(utf16_len(value)));
    unique
}

pub fn remote_error_text(detail: &str, configured: &[String]) -> String {
    let mut text = cut_at(detail, REMOTE_ERROR_CHARS * 8).to_owned();
    for value in configured {
        text = text.replace(value.as_str(), "«redacted»");
    }
    let text = redact_secrets_in_text(&text);
    let text = text
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return "Remote MCP request failed".to_owned();
    }
    if utf16_len(&text) > REMOTE_ERROR_CHARS {
        return format!("{}…", cut_at(&text, REMOTE_ERROR_CHARS - 1));
    }
    text
}

/// What a refused HTTP request means, in words a person can act on. The status code itself carries no secret.
pub fn remote_status_text(status: u16, detail: Option<&str>, configured: &[String]) -> String {
    match status {
        403 => "This MCP server refused the request (HTTP 403). Its sign-in may be missing a permission (scope) it needs, or the service may not be turned on for that account or project.".to_owned(),
        404 => "This MCP server's address was not found (HTTP 404). Check its URL in Plugins → MCP servers.".to_owned(),
        429 => "This MCP server is limiting requests right now (HTTP 429). Try again in a moment.".to_owned(),
        status if status >= 500 => format!("This MCP server had a problem on its side (HTTP {status}). Try again later."),
        status => match detail.filter(|detail| !detail.is_empty()) {
            Some(detail) => format!("Remote MCP request failed (HTTP {status}): {}", remote_error_text(detail, configured)),
            None => format!("Remote MCP request failed (HTTP {status})"),
        },
    }
}

/// Clients on a newer protocol revision name it in _meta on every request; the upstream session
/// negotiated its own and a strict server refuses a foreign one. server/discover reads that _meta
/// as its input, so it is the one method forwarded whole.
fn upstream_params(method: &str, params: Option<Value>) -> Option<Value> {
    let mut params = params?;
    if method == "server/discover" {
        return Some(params);
    }
    let named = params
        .get("_meta")
        .and_then(Value::as_object)
        .is_some_and(|meta| meta.contains_key(PROTOCOL_VERSION_META));
    if named && let Some(record) = params.as_object_mut() {
        let emptied = record
            .get_mut("_meta")
            .and_then(Value::as_object_mut)
            .is_some_and(|meta| {
                meta.shift_remove(PROTOCOL_VERSION_META);
                meta.is_empty()
            });
        if emptied {
            record.shift_remove("_meta");
        }
    }
    Some(params)
}

fn failure_reply(failure: &Failure, aborted: bool, configured: &[String]) -> (i64, String) {
    match failure {
        Failure::Rpc { code, detail } => (
            code.unwrap_or(-32603),
            remote_error_text(detail, configured),
        ),
        Failure::Status { status: 401, .. } => (-32603, CREDENTIALS_REFUSED.to_owned()),
        Failure::Status { status, detail, .. } if !aborted => (
            -32603,
            remote_status_text(*status, detail.as_deref(), configured),
        ),
        Failure::Network("request failed") if !aborted => (
            -32603,
            "Could not reach this MCP server. Check its URL and that it is online.".to_owned(),
        ),
        Failure::Protocol(message) if !aborted => (-32603, remote_error_text(message, configured)),
        _ if aborted => (-32800, "MCP request cancelled".to_owned()),
        _ => (-32603, "Remote MCP request failed".to_owned()),
    }
}

type Emit = Arc<dyn Fn(String) + Send + Sync>;

/// What the gate in front decides: whether the handshake offers MCP Apps, and how long a tool call may take
/// (an engine that searches through the gate cannot cancel the tool it runs).
#[derive(Clone, Copy, Default)]
pub struct Options {
    pub offers_apps: bool,
    pub call_deadline: Option<Duration>,
}

struct Bridge {
    client: Arc<RemoteClient>,
    configured: Vec<String>,
    pending: Mutex<HashMap<String, Arc<Signal>>>,
    initialized: AtomicBool,
    options: Options,
    out: Emit,
    log: Emit,
}

impl Bridge {
    fn error(&self, id: Option<&Value>, code: i64, message: &str) {
        let id = id
            .filter(|id| request_key(Some(id)).is_some())
            .cloned()
            .unwrap_or(Value::Null);
        (self.out)(stringify(
            &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        ));
    }

    /// The upstream handshake is this bridge's own, never the engine's: an engine's client adds capability fields a strict server refuses.
    fn upstream(
        &self,
        method: &str,
        params: Option<Value>,
        signal: &Arc<Signal>,
    ) -> Result<Value, Failure> {
        if method != "initialize" {
            return self
                .client
                .request(method, upstream_params(method, params), signal);
        }
        let offered = self.options.offers_apps.then(ui_extensions);
        let result = self
            .client
            .initialize("OpenMyBot tool proxy", signal, offered.as_ref())?;
        if self.client.extensions() == Some(Extensions::Refused) {
            (self.log)(
                "the server refused the MCP Apps extension; connected without it".to_owned(),
            );
        }
        Ok(result)
    }

    fn handle(self: &Arc<Self>, line: &str) {
        let Some(value) = parse(line) else {
            return self.error(None, -32700, "Invalid JSON-RPC frame");
        };
        let Value::Object(mut message) = value else {
            return self.error(None, -32600, "Invalid JSON-RPC frame");
        };
        let id = message.get("id").cloned();
        let method = match message.get("method").and_then(Value::as_str) {
            Some(method) if message.get("jsonrpc").and_then(Value::as_str) == Some("2.0") => {
                method.to_owned()
            }
            _ => return self.error(id.as_ref(), -32600, "Invalid JSON-RPC request"),
        };
        let params = message.remove("params");
        if method == "notifications/cancelled" {
            let key = params
                .as_ref()
                .and_then(|params| request_key(params.get("requestId")));
            if let Some(signal) =
                key.and_then(|key| self.pending.lock().unwrap().get(&key).cloned())
            {
                signal.abort();
            }
            return;
        }
        let bridge = Arc::clone(self);
        let Some(key) = request_key(id.as_ref()) else {
            if method == "notifications/initialized" && self.initialized.load(Ordering::SeqCst) {
                return;
            }
            spawn(move || {
                let signal = Signal::new(Some(Duration::from_secs(30)));
                let _ = bridge
                    .client
                    .notify(&method, upstream_params(&method, params), &signal);
            });
            return;
        };
        // Engines keep their own tool-call deadline (Gemini CLI and Qwen Code wait ten minutes) and cancel through this bridge.
        let signal = Signal::new(if method == "tools/call" {
            self.options.call_deadline
        } else {
            Some(Duration::from_secs(30))
        });
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.contains_key(&key) {
                drop(pending);
                return self.error(id.as_ref(), -32600, "Duplicate request ID");
            }
            pending.insert(key.clone(), Arc::clone(&signal));
        }
        spawn(move || {
            match bridge.upstream(&method, params, &signal) {
                Ok(result) => {
                    if method == "initialize" {
                        bridge.initialized.store(true, Ordering::SeqCst);
                    }
                    (bridge.out)(stringify(
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    ));
                }
                Err(failure) => {
                    let aborted = signal.aborted();
                    let (code, reason) = failure_reply(&failure, aborted, &bridge.configured);
                    if !aborted {
                        (bridge.log)(format!("{method} failed: {reason}"));
                    }
                    bridge.error(id.as_ref(), code, &reason);
                }
            }
            bridge.pending.lock().unwrap().remove(&key);
        });
    }
}

/// Serves one remote MCP server as a line-framed one until `frames` closes. Transport failures may carry URLs or header values: never relayed.
pub fn serve(
    spec: RemoteSpec,
    env: &dyn Fn(&str) -> Option<String>,
    frames: Receiver<String>,
    options: Options,
    out: impl Fn(String) + Send + Sync + 'static,
    log: impl Fn(String) + Send + Sync + 'static,
) {
    let out: Emit = Arc::new(out);
    let notified = Arc::clone(&out);
    let configured = configured_values(&spec);
    let client = RemoteClient::new(
        spec,
        env,
        Box::new(move |message| notified(stringify(message))),
    );
    let bridge = Arc::new(Bridge {
        client,
        configured,
        pending: Mutex::new(HashMap::new()),
        initialized: AtomicBool::new(false),
        options,
        out,
        log: Arc::new(log),
    });
    for line in frames {
        if !line.chars().all(is_js_space) {
            bridge.handle(&line);
        }
    }
    for signal in bridge.pending.lock().unwrap().values() {
        signal.abort();
    }
    bridge.client.close();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::remote_spec;

    #[test]
    fn a_remote_error_never_echoes_the_address_or_a_header_value() {
        let spec = remote_spec(&json!({
            "type": "http",
            "url": "https://mcp.example.test/v1/tenant-0123456789abcdef/mcp?key=s3cr&x=1",
            "headers": { "Authorization": "Bearer tok-abcdef", "X-Team": "blue green-team" }
        }))
        .unwrap();
        let configured = configured_values(&spec);
        assert_eq!(
            configured,
            [
                "https://mcp.example.test/v1/tenant-0123456789abcdef/mcp?key=s3cr&x=1",
                "https://mcp.example.test/v1/tenant-0123456789abcdef/mcp",
                "/v1/tenant-0123456789abcdef/mcp",
                "tenant-0123456789abcdef",
                "Bearer tok-abcdef",
                "blue green-team",
                "tok-abcdef",
                "green-team",
                "s3cr",
            ]
        );
        assert_eq!(
            remote_error_text(
                "no  route\n for tenant-0123456789abcdef with tok-abcdef (s3cr)",
                &configured
            ),
            "no route for «redacted» with «redacted» («redacted»)"
        );
        assert_eq!(
            remote_error_text(" \n", &configured),
            "Remote MCP request failed"
        );
        let long = remote_error_text(&"가".repeat(1_200), &configured);
        assert_eq!((utf16_len(&long), long.ends_with('…')), (1_000, true));
        assert_eq!(
            remote_status_text(
                418,
                Some("teapot at /v1/tenant-0123456789abcdef/mcp"),
                &configured
            ),
            "Remote MCP request failed (HTTP 418): teapot at «redacted»"
        );
        assert_eq!(
            remote_status_text(418, None, &configured),
            "Remote MCP request failed (HTTP 418)"
        );
        assert_eq!(
            remote_status_text(503, Some("x"), &configured),
            "This MCP server had a problem on its side (HTTP 503). Try again later."
        );
    }

    #[test]
    fn the_clients_protocol_revision_stays_out_of_upstream_requests() {
        let named = json!({ "name": "x", "_meta": { PROTOCOL_VERSION_META: "2026-01-01", "progressToken": 1 } });
        assert_eq!(
            upstream_params("tools/call", Some(named.clone())),
            Some(json!({ "name": "x", "_meta": { "progressToken": 1 } }))
        );
        assert_eq!(
            upstream_params(
                "tools/call",
                Some(json!({ "_meta": { PROTOCOL_VERSION_META: "v" }, "name": "x" }))
            ),
            Some(json!({ "name": "x" }))
        );
        assert_eq!(
            upstream_params("server/discover", Some(named.clone())),
            Some(named)
        );
        assert_eq!(upstream_params("tools/list", None), None);
    }

    #[test]
    fn a_failure_is_told_in_words_that_carry_nothing_remote() {
        let none: [String; 0] = [];
        let status = |status| Failure::Status {
            status,
            www_authenticate: None,
            detail: Some("why".into()),
        };
        assert_eq!(
            failure_reply(
                &Failure::Rpc {
                    code: Some(-32001),
                    detail: "no tool".into()
                },
                true,
                &none
            ),
            (-32001, "no tool".into())
        );
        assert_eq!(
            failure_reply(
                &Failure::Rpc {
                    code: None,
                    detail: "x".into()
                },
                false,
                &none
            )
            .0,
            -32603
        );
        assert_eq!(
            failure_reply(&status(401), true, &none).1,
            CREDENTIALS_REFUSED
        );
        assert_eq!(
            failure_reply(&status(400), false, &none).1,
            "Remote MCP request failed (HTTP 400): why"
        );
        assert_eq!(
            failure_reply(&status(400), true, &none),
            (-32800, "MCP request cancelled".into())
        );
        assert_eq!(
            failure_reply(&Failure::Network("request failed"), false, &none).1,
            "Could not reach this MCP server. Check its URL and that it is online."
        );
        assert_eq!(
            failure_reply(&Failure::Network("event stream ended"), false, &none).1,
            "Remote MCP request failed"
        );
        assert_eq!(
            failure_reply(&Failure::Protocol("unexpected content type"), false, &none).1,
            "unexpected content type"
        );
        assert_eq!(
            failure_reply(&Failure::Network("aborted"), true, &none),
            (-32800, "MCP request cancelled".into())
        );
    }
}
