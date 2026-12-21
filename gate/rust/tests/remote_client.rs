use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use omb_gate::remote::{
    Address, Extensions, Failure, RemoteClient, Signal, bypasses_proxy, remote_spec,
};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
    fn method(&self) -> &str {
        self.body["method"].as_str().unwrap_or("")
    }
}

enum Answer {
    Fixed(u16, Vec<(&'static str, String)>, String),
    Stream(String, Receiver<String>),
    Raw(String),
    Hang,
}

fn json_answer(body: Value) -> Answer {
    Answer::Fixed(
        200,
        vec![("content-type", "application/json".into())],
        body.to_string(),
    )
}

struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(answer: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, answer) = (Arc::clone(&seen), Arc::new(answer));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, answer) = (Arc::clone(&log), Arc::clone(&answer));
                thread::spawn(move || serve(stream, &log, &*answer));
            }
        });
        Server { port, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn wait_for(&self, found: impl Fn(&Seen) -> bool) -> Seen {
        let started = Instant::now();
        loop {
            if let Some(seen) = self.seen().into_iter().find(&found) {
                return seen;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the server never saw the request"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn serve(
    stream: TcpStream,
    log: &Mutex<Vec<Seen>>,
    answer: &(dyn Fn(&Seen) -> Answer + Send + Sync),
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut headers = Vec::new();
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let Some((name, value)) = header.trim_end().split_once(':') else {
                break;
            };
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        let seen = Seen {
            line: line.trim_end().to_owned(),
            headers,
            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        };
        log.lock().unwrap().push(seen.clone());
        match answer(&seen) {
            Answer::Fixed(status, headers, body) => {
                let mut head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\n", body.len());
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                if stream
                    .write_all(format!("{head}\r\n{body}").as_bytes())
                    .is_err()
                {
                    return;
                }
            }
            Answer::Stream(first, more) => {
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{first}").as_bytes());
                for chunk in more {
                    if stream.write_all(chunk.as_bytes()).is_err() {
                        break;
                    }
                }
                return;
            }
            Answer::Raw(text) => {
                let _ = stream.write_all(text.as_bytes());
                return;
            }
            Answer::Hang => {
                thread::sleep(Duration::from_secs(30));
                return;
            }
        }
    }
}

fn client(server: Value, env: &[(&str, String)], notes: Sender<Value>) -> Arc<RemoteClient> {
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    RemoteClient::new(
        remote_spec(&server).expect("a valid server"),
        &move |name| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        },
        Box::new(move |message| {
            let _ = notes.send(Value::Object(message.clone()));
        }),
    )
}

fn quiet(server: Value) -> Arc<RemoteClient> {
    client(server, &[], channel().0)
}

fn soon() -> Arc<Signal> {
    Signal::new(Some(Duration::from_secs(5)))
}

fn initialized(id: &Value) -> Answer {
    Answer::Fixed(
        200,
        vec![("content-type", "application/json; charset=utf-8".into()), ("mcp-session-id", "s1".into())],
        json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2099-01-01", "serverInfo": { "name": "fake" } } }).to_string(),
    )
}

#[test]
fn the_handshake_sets_the_session_and_the_offered_revision_on_later_requests() {
    let server = Server::start(|seen| match seen.method() {
        "initialize" => initialized(&seen.body["id"]),
        "tools/list" => json_answer(
            json!([{ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "n": 1 } }, { "jsonrpc": "2.0", "id": seen.body["id"], "result": { "tools": [] } }]),
        ),
        _ => Answer::Fixed(202, vec![], String::new()),
    });
    let (notes, noted) = channel();
    let remote = client(
        json!({ "type": "http", "url": server.url("/mcp"), "headers": { "Authorization": "Bearer secret-token", "Accept": "text/plain" } }),
        &[],
        notes,
    );
    let result = remote
        .initialize("OpenMyBot tool proxy", &soon(), None)
        .unwrap();
    assert_eq!(result["serverInfo"]["name"], "fake");
    assert_eq!(
        remote
            .request("tools/list", Some(json!({})), &soon())
            .unwrap(),
        json!({ "tools": [] })
    );
    assert_eq!(
        noted.recv_timeout(Duration::from_secs(1)).unwrap()["method"],
        "notifications/progress"
    );
    remote.close();
    let seen = server.seen();
    assert_eq!(seen[0].line, "POST /mcp HTTP/1.1");
    assert_eq!(
        seen[0].body,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "OpenMyBot tool proxy", "version": "1" } } })
    );
    assert_eq!(seen[0].header("authorization"), Some("Bearer secret-token"));
    assert_eq!(
        seen[0].header("accept"),
        Some("application/json, text/event-stream")
    );
    assert_eq!(seen[0].header("content-type"), Some("application/json"));
    assert_eq!(seen[0].header("mcp-session-id"), None);
    assert_eq!(
        seen[1].body,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    );
    assert_eq!(seen[1].header("mcp-session-id"), Some("s1"));
    assert_eq!(seen[1].header("mcp-protocol-version"), Some("2025-11-25"));
    assert_eq!(
        seen[2].body,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
    );
    assert_eq!(seen[3].line, "DELETE /mcp HTTP/1.1");
    assert_eq!(seen[3].header("mcp-session-id"), Some("s1"));
    assert_eq!(
        remote.request("tools/list", None, &soon()),
        Err(Failure::Protocol("client closed"))
    );
}

#[test]
fn an_event_stream_reply_answers_the_servers_requests_and_ends_without_a_blank_line() {
    let server = Server::start(|seen| match seen.method() {
        "tools/call" => {
            let reply = json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "content": [{ "type": "text", "text": "한글" }] } });
            let body = format!(
                ": hello\r\n\r\nevent: message\r\ndata: {}\r\n\r\ndata: {}\n\ndata: {}\n\ndata: {reply}",
                json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": {} }),
                json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" }),
                json!({ "jsonrpc": "2.0", "id": 9, "method": "sampling/createMessage" }),
            );
            Answer::Fixed(
                200,
                vec![("content-type", "text/event-stream".into())],
                body,
            )
        }
        _ => Answer::Fixed(202, vec![], String::new()),
    });
    let (notes, noted) = channel();
    let remote = client(
        json!({ "type": "http", "url": server.url("/mcp") }),
        &[],
        notes,
    );
    let result = remote
        .request("tools/call", Some(json!({ "name": "x" })), &soon())
        .unwrap();
    assert_eq!(result["content"][0]["text"], "한글");
    assert_eq!(
        noted.recv_timeout(Duration::from_secs(1)).unwrap()["method"],
        "notifications/message"
    );
    assert_eq!(
        server.wait_for(|seen| seen.body["id"] == "p1").body,
        json!({ "jsonrpc": "2.0", "id": "p1", "result": {} })
    );
    assert_eq!(
        server.wait_for(|seen| seen.body["id"] == 9).body,
        json!({ "jsonrpc": "2.0", "id": 9, "error": { "code": -32601, "message": "Method not supported by this client" } })
    );
}

#[test]
fn a_refusal_carries_its_status_and_a_json_reason_and_an_rpc_error_its_code() {
    let server = Server::start(|seen| {
        match seen.method() {
        "a" => Answer::Fixed(
            401,
            vec![("content-type", "application/problem+json".into()), ("www-authenticate", "Bearer realm=\"x\"".into())],
            json!({ "error": { "message": " nope ", "data": { "supported": ["2025-06-18", "", 4, "2024-11-05"] } } }).to_string(),
        ),
        "b" => Answer::Fixed(500, vec![("content-type", "text/html".into())], "<h1>secret</h1>".into()),
        "c" => Answer::Fixed(400, vec![("content-type", "application/json".into())], json!({ "error": "x".repeat(5000) }).to_string()),
        "d" => json_answer(json!({ "jsonrpc": "2.0", "id": seen.body["id"], "error": { "code": -32001.0, "message": "no such tool" } })),
        "e" => json_answer(json!({ "jsonrpc": "2.0", "id": 999, "result": {} })),
        _ => Answer::Fixed(200, vec![("content-type", "text/plain".into())], "hi".into()),
    }
    });
    let remote = quiet(json!({ "type": "http", "url": server.url("/mcp") }));
    let ask = |method: &str| remote.request(method, None, &soon()).unwrap_err();
    assert_eq!(
        ask("a"),
        Failure::Status {
            status: 401,
            www_authenticate: Some("Bearer realm=\"x\"".into()),
            detail: Some("nope (supported: 2025-06-18, 2024-11-05)".into())
        }
    );
    assert_eq!(
        ask("b"),
        Failure::Status {
            status: 500,
            www_authenticate: None,
            detail: None
        }
    );
    assert_eq!(
        ask("c"),
        Failure::Status {
            status: 400,
            www_authenticate: None,
            detail: None
        }
    );
    assert_eq!(
        ask("d"),
        Failure::Rpc {
            code: Some(-32001),
            detail: "no such tool".into()
        }
    );
    assert_eq!(
        ask("e"),
        Failure::Protocol("response did not answer the request")
    );
    assert_eq!(ask("f"), Failure::Protocol("unexpected content type"));
    let nowhere = quiet(json!({ "type": "http", "url": "http://127.0.0.1:1/mcp" }));
    assert_eq!(
        nowhere.request("a", None, &soon()),
        Err(Failure::Network("request failed"))
    );
}

#[test]
fn an_aborted_request_returns_at_once_and_tells_the_server() {
    let server = Server::start(|seen| {
        if seen.method() == "tools/call" {
            Answer::Hang
        } else {
            Answer::Fixed(202, vec![], String::new())
        }
    });
    let remote = quiet(json!({ "type": "http", "url": server.url("/mcp") }));
    let signal = Signal::new(None);
    let abort = Arc::clone(&signal);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        abort.abort();
    });
    let started = Instant::now();
    assert_eq!(
        remote.request("tools/call", None, &signal),
        Err(Failure::Network("aborted"))
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "took {:?}",
        started.elapsed()
    );
    let cancelled = server.wait_for(|seen| seen.method() == "notifications/cancelled");
    assert_eq!(
        cancelled.body["params"],
        json!({ "requestId": 1, "reason": "Request cancelled" })
    );
    let late = Instant::now();
    assert_eq!(
        remote.request(
            "tools/call",
            None,
            &Signal::new(Some(Duration::from_millis(150)))
        ),
        Err(Failure::Network("aborted"))
    );
    assert!(late.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_handshake_the_server_refuses_with_extensions_is_sent_again_without_them() {
    let server = Server::start(|seen| match seen.method() {
        "initialize"
            if seen.body["params"]["capabilities"]
                .get("extensions")
                .is_some() =>
        {
            Answer::Fixed(400, vec![], String::new())
        }
        "initialize" => initialized(&seen.body["id"]),
        _ => Answer::Fixed(202, vec![], String::new()),
    });
    let remote = quiet(json!({ "type": "http", "url": server.url("/mcp") }));
    let extensions = json!({ "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html"] } });
    remote
        .initialize("x", &soon(), extensions.as_object())
        .unwrap();
    assert_eq!(remote.extensions(), Some(Extensions::Refused));
    assert_eq!(
        server.seen()[0].body["params"]["capabilities"],
        json!({ "extensions": extensions })
    );
    assert_eq!(server.seen()[1].body["params"]["capabilities"], json!({}));
}

fn legacy(endpoint: &'static str) -> (Server, Arc<Mutex<Option<Sender<String>>>>) {
    let push: Arc<Mutex<Option<Sender<String>>>> = Arc::new(Mutex::new(None));
    let stream = Arc::clone(&push);
    let server = Server::start(move |seen| {
        if seen.line.starts_with("GET ") {
            let (events, more) = channel();
            *stream.lock().unwrap() = Some(events);
            return Answer::Stream(format!("event: endpoint\ndata: {endpoint}\n\n"), more);
        }
        if seen.body.get("id").is_some() && seen.body.get("method").is_some() {
            let reply = json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "echo": seen.method() } });
            let _ = stream
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .send(format!("event: message\ndata: {reply}\n\n"));
        }
        Answer::Fixed(202, vec![], String::new())
    });
    (server, push)
}

#[test]
fn a_legacy_stream_names_its_endpoint_and_carries_the_replies() {
    let (server, push) = legacy("messages?s=1");
    let remote = quiet(
        json!({ "type": "sse", "url": server.url("/v1/sse?k=1"), "headers": { "x-key": "abc" } }),
    );
    assert_eq!(
        remote.initialize("x", &soon(), None).unwrap(),
        json!({ "echo": "initialize" })
    );
    assert_eq!(
        remote.request("tools/list", None, &soon()).unwrap(),
        json!({ "echo": "tools/list" })
    );
    let seen = server.seen();
    assert_eq!(seen[0].line, "GET /v1/sse?k=1 HTTP/1.1");
    assert_eq!(seen[0].header("accept"), Some("text/event-stream"));
    assert_eq!(seen[1].line, "POST /v1/messages?s=1 HTTP/1.1");
    assert_eq!(seen[1].header("x-key"), Some("abc"));
    drop(push.lock().unwrap().take());
    let started = Instant::now();
    while remote.request("ping", None, &soon()) != Err(Failure::Network("event stream ended")) {
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn a_legacy_endpoint_on_another_origin_is_refused() {
    for endpoint in [
        "http://127.0.0.1:1/messages",
        "//evil.test/messages",
        "https://127.0.0.1/messages",
    ] {
        let (server, _push) = legacy(endpoint);
        let remote = quiet(
            json!({ "type": "sse", "url": server.url("/sse"), "headers": { "authorization": "Bearer t" } }),
        );
        assert_eq!(
            remote.request("tools/list", None, &soon()),
            Err(Failure::Protocol("invalid endpoint event")),
            "{endpoint}"
        );
        assert_eq!(server.seen().len(), 1, "{endpoint}");
    }
}

#[test]
fn a_plain_http_server_is_reached_through_the_proxy_unless_no_proxy_names_it() {
    let proxy = Server::start(|seen| {
        json_answer(
            json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "via": "proxy" } }),
        )
    });
    let server = json!({ "type": "http", "url": "http://mcp.example.test:8080/mcp?x=1" });
    let env = [(
        "HTTP_PROXY",
        format!("http://user:p%40ss@127.0.0.1:{}", proxy.port),
    )];
    let remote = client(server.clone(), &env, channel().0);
    assert_eq!(
        remote.request("tools/list", None, &soon()).unwrap(),
        json!({ "via": "proxy" })
    );
    let seen = proxy.seen();
    assert_eq!(
        seen[0].line,
        "POST http://mcp.example.test:8080/mcp?x=1 HTTP/1.1"
    );
    assert_eq!(seen[0].header("host"), Some("mcp.example.test:8080"));
    assert!(
        seen[0]
            .header("proxy-authorization")
            .is_some_and(|value| value.starts_with("Basic "))
    );
    let bypass = [env[0].clone(), ("NO_PROXY", "example.test".to_owned())];
    let direct = client(server, &bypass, channel().0);
    assert_eq!(
        direct.request("tools/list", None, &soon()),
        Err(Failure::Network("request failed"))
    );
    assert_eq!(proxy.seen().len(), 1);
}

#[test]
fn a_proxy_may_answer_in_chunks_and_a_legacy_stream_runs_through_it() {
    let push: Arc<Mutex<Option<Sender<String>>>> = Arc::new(Mutex::new(None));
    let stream = Arc::clone(&push);
    let proxy = Server::start(move |seen| {
        if seen.line.starts_with("GET ") {
            let (events, more) = channel();
            *stream.lock().unwrap() = Some(events);
            return Answer::Stream("event: endpoint\ndata: /messages\n\n".into(), more);
        }
        if seen.method() == "chunked" {
            let reply =
                json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "chunked": true } })
                    .to_string();
            let (first, second) = reply.split_at(7);
            return Answer::Raw(format!(
                "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x};ext=1\r\n{second}\r\n0\r\n\r\n",
                first.len(),
                second.len()
            ));
        }
        if seen.body.get("id").is_some() {
            let reply = json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "echo": seen.method() } });
            let _ = stream
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .send(format!("data: {reply}\n\n"));
        }
        Answer::Fixed(202, vec![], String::new())
    });
    let env = [("http_proxy", format!("127.0.0.1:{}", proxy.port))];
    let plain = client(
        json!({ "type": "http", "url": "http://mcp.example.test/mcp" }),
        &env,
        channel().0,
    );
    assert_eq!(
        plain.request("chunked", None, &soon()).unwrap(),
        json!({ "chunked": true })
    );
    let legacy = client(
        json!({ "type": "sse", "url": "http://mcp.example.test/sse" }),
        &env,
        channel().0,
    );
    assert_eq!(
        legacy.request("tools/list", None, &soon()).unwrap(),
        json!({ "echo": "tools/list" })
    );
    let seen = proxy.seen();
    assert_eq!(seen[1].line, "GET http://mcp.example.test/sse HTTP/1.1");
    assert_eq!(seen[1].header("host"), Some("mcp.example.test"));
    assert_eq!(
        seen[2].line,
        "POST http://mcp.example.test/messages HTTP/1.1"
    );
}

#[test]
fn no_proxy_follows_curls_rules() {
    let at = |url: &str| Address::parse(url).unwrap();
    for (url, no_proxy, bypassed) in [
        ("http://localhost:3000/", "", true),
        ("http://app.localhost/", "", true),
        ("http://127.9.9.9/", "", true),
        ("http://[::1]:9/", "", true),
        ("http://a.example.com/", "example.com", true),
        ("http://a.example.com/", ".example.com, other", true),
        ("http://a.example.com/", "*.example.com", true),
        ("http://badexample.com/", "example.com", false),
        ("http://example.com:8080/", "example.com:80", false),
        ("http://example.com/", "example.com:80", true),
        ("https://example.com/", "example.com:443", true),
        ("http://10.1.2.3/", "10.0.0.0/8", true),
        ("http://11.1.2.3/", "10.0.0.0/8", false),
        ("http://10.1.2.3/", "10.0.0.0/33", false),
        ("http://[fd00::1]/", "fd00::/8", true),
        ("http://[fd00::1]/", "[fd00::1]:80", true),
        ("http://[fd00::1]/", "[fd00::1]:81", false),
        ("http://10.1.2.3/", "fd00::/8", false),
        ("http://anything.test/", "*", true),
        ("http://anything.test/", "", false),
        ("http://192.168.42.7/mcp", "192.168.0.0/16", true),
        ("http://192.168.0.0/mcp", "192.168.0.0/16", true),
        ("http://192.168.255.255/mcp", "192.168.0.0/16", true),
        ("http://192.169.0.0/mcp", "192.168.0.0/16", false),
        ("http://10.1.2.3:8123/mcp", "10.1.2.3/32", true),
        ("http://10.1.2.4/mcp", "10.1.2.3/32", false),
        ("http://203.0.113.4/mcp", "0.0.0.0/0", true),
        ("http://192.168.42.7/mcp", "192.168.42.99/24", true),
        (
            "http://[fd12:3456:789a::abcd]/mcp",
            "fd12:3456:789a::/48",
            true,
        ),
        (
            "http://[fd12:3456:789b::]/mcp",
            "fd12:3456:789a::/48",
            false,
        ),
        (
            "http://[fd12:3456:789a:ffff:ffff:ffff:ffff:ffff]/mcp",
            "fd12:3456:789a::/48",
            true,
        ),
        (
            "http://[fd12::1]/mcp",
            "FD12:0000:0000:0000:0000:0000:0000:0001/128",
            true,
        ),
        ("http://[fd12::2]/mcp", "fd12::1/128", false),
        ("http://[2001:db8::1]/mcp", "::/0", true),
        (
            "http://[::ffff:192.0.2.8]/mcp",
            "::ffff:192.0.2.0/120",
            true,
        ),
        ("http://[::ffff:192.0.2.8]/mcp", "192.0.2.0/24", false),
        ("http://192.0.2.8/mcp", "::ffff:192.0.2.0/120", false),
        ("http://192.0.2.8/mcp", "::/0", false),
        ("http://[fd12::1]/mcp", "0.0.0.0/0", false),
        ("http://mcp.corp.internal/mcp", "0.0.0.0/0,::/0", false),
        (
            "http://192.168.42.7/mcp",
            "other.internal,\n192.168.0.0/16,elsewhere.test",
            true,
        ),
        (
            "http://mcp.corp.internal:8123/mcp",
            "192.168.0.0/16,corp.internal:8123",
            true,
        ),
        (
            "http://mcp.corp.internal/mcp",
            "other.internal, ,corp.internal:8080",
            false,
        ),
        ("http://notcorp.internal/mcp", ".corp.internal", false),
        ("http://[fd00::1]/mcp", "[fd00::1]", true),
    ] {
        assert_eq!(
            bypasses_proxy(&at(url), no_proxy),
            bypassed,
            "{url} with {no_proxy:?}"
        );
    }
    for invalid in [
        "192.168.0.0/33",
        "192.168.0.0/-1",
        "192.168.0.0/1.5",
        "192.168.0.0/",
        "192.168.0.0/nope",
        "192.168.0.0/9999999999999999999999999999999999999",
        "192.168.0.999/16",
        "192.168.0.0/16:80",
        "corp.internal/0",
        "fd12::/129",
        "fd12::/-1",
        "fd12::/word",
        "[fd12::]/16",
        "fe80::1%eth0/0",
    ] {
        for url in ["http://192.168.42.7/mcp", "http://[fd12::1]/mcp"] {
            assert!(!bypasses_proxy(&at(url), invalid), "{url} with {invalid}");
        }
        assert!(
            bypasses_proxy(
                &at("http://mcp.corp.internal/mcp"),
                &format!("{invalid},corp.internal")
            ),
            "{invalid}"
        );
    }
}

#[test]
fn an_address_is_http_or_https_without_credentials_and_resolves_references_on_its_origin() {
    for refused in [
        "ftp://a/",
        "http://user@a/",
        "http://u:p@a/",
        "http:///x",
        "a/b",
        "http://a b/",
        "http://a:x/",
        "http://a\\b/",
    ] {
        assert!(Address::parse(refused).is_none(), "{refused}");
        assert!(
            remote_spec(&json!({ "type": "http", "url": refused })).is_none(),
            "{refused}"
        );
    }
    assert!(remote_spec(&json!({ "type": "stdio", "url": "http://a/" })).is_none());
    assert!(
        remote_spec(&json!({ "type": "http", "url": "http://a/", "headers": { "x": 1 } }))
            .is_none()
    );
    assert!(
        remote_spec(&json!({ "type": "http", "url": "http://a/", "headers": { "bad name": "v" } }))
            .is_none()
    );
    assert!(
        remote_spec(&json!({ "type": "http", "url": "http://a/", "headers": { "x": "a\nb" } }))
            .is_none()
    );
    let base = Address::parse("HTTPS://Example.com:443/v1/sse?k=1#frag").unwrap();
    assert_eq!(base.origin(), "https://example.com");
    assert_eq!(base.href(), "https://example.com/v1/sse?k=1");
    assert_eq!(
        Address::parse("http://a:8080").unwrap().href(),
        "http://a:8080/"
    );
    assert_eq!(
        Address::parse("http://a?x=1").unwrap().href(),
        "http://a/?x=1"
    );
    for (reference, href) in [
        ("/messages?s=1", "https://example.com/messages?s=1"),
        ("messages", "https://example.com/v1/messages"),
        ("?s=2", "https://example.com/v1/sse?s=2"),
        ("", "https://example.com/v1/sse?k=1"),
        ("https://example.com/m", "https://example.com/m"),
        ("//example.com/m", "https://example.com/m"),
        ("http://example.com/m", "http://example.com/m"),
    ] {
        assert_eq!(base.resolve(reference).unwrap().href(), href, "{reference}");
    }
    assert_ne!(
        base.resolve("http://example.com/m").unwrap().origin(),
        base.origin()
    );
    assert!(base.resolve("\\\\evil.test/m").is_none());
    assert!(base.resolve("javascript:alert(1)").is_none());
}

#[test]
fn the_gate_serves_a_remote_server_itself_and_never_echoes_its_address_or_token() {
    use std::process::{Command, Stdio};
    let server = Server::start(|seen| {
        match (
            seen.method(),
            seen.body["params"]["arguments"]["fail"].as_str(),
        ) {
            ("initialize", _) => initialized(&seen.body["id"]),
            ("tools/call", Some("rpc")) => json_answer(
                json!({ "jsonrpc": "2.0", "id": seen.body["id"], "error": { "code": -32000, "message": "denied for tok-0123456789 at /private-path-0123456789/mcp" } }),
            ),
            ("tools/call", Some("status")) => Answer::Fixed(
                418,
                vec![("content-type", "application/json".into())],
                json!({ "detail": "tok-0123456789 is a teapot" }).to_string(),
            ),
            ("tools/call", Some("hold")) => Answer::Hang,
            ("tools/call", _) => json_answer(
                json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "content": [{ "type": "text", "text": "done" }] } }),
            ),
            _ => Answer::Fixed(202, vec![], String::new()),
        }
    });
    let upstream = json!({ "remote": { "type": "http", "url": server.url("/private-path-0123456789/mcp"), "headers": { "Authorization": "Bearer tok-0123456789" } } });
    let mut gate = Command::new(env!("CARGO_BIN_EXE_omb-gate"))
        .env_clear()
        .env("OMB_GATE_NAME", "fixture")
        .env("OMB_GATE_BUDGET", "0")
        .env("OMB_GATE_UPSTREAM", upstream.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = gate.stdin.take().unwrap();
    let mut output = BufReader::new(gate.stdout.take().unwrap());
    let mut say = |frame: Value| writeln!(input, "{frame}").unwrap();
    let mut hear = || -> Value {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let call = |id: u64, fail: &str| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": "x", "arguments": { "fail": fail }, "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } } });
    let hello = {
        say(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2026-07-28", "capabilities": { "roots": {} }, "clientInfo": { "name": "engine", "version": "9" } } }),
        );
        hear()
    };
    assert_eq!(hello["result"]["serverInfo"]["name"], "fake");
    assert_eq!(
        {
            say(call(2, ""));
            hear()
        }["result"]["content"][0]["text"],
        "done"
    );
    assert_eq!(
        {
            say(call(3, "rpc"));
            hear()
        }["error"],
        json!({ "code": -32000, "message": "denied for «redacted» at «redacted»" })
    );
    assert_eq!(
        {
            say(call(4, "status"));
            hear()
        }["error"],
        json!({ "code": -32603, "message": "Remote MCP request failed (HTTP 418): «redacted» is a teapot" })
    );
    say(call(5, "hold"));
    server.wait_for(|seen| seen.body["params"]["arguments"]["fail"] == "hold");
    let cancelled = {
        say(
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 5 } }),
        );
        hear()
    };
    assert_eq!(
        cancelled,
        json!({ "jsonrpc": "2.0", "id": 5, "error": { "code": -32800, "message": "MCP request cancelled" } })
    );
    let _ = (say, hear);
    drop(input);
    let finished = gate.wait_with_output().unwrap();
    assert_eq!(finished.status.code(), Some(0));
    let noted = String::from_utf8_lossy(&finished.stderr);
    assert!(
        !noted.contains("tok-0123456789") && !noted.contains("private-path"),
        "{noted}"
    );
    let seen = server.seen();
    assert_eq!(
        seen[0].body["params"],
        json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "OpenMyBot tool proxy", "version": "1" } })
    );
    assert!(
        seen.iter()
            .all(|seen| seen.body["params"].get("_meta").is_none())
    );
    assert!(
        seen.iter()
            .any(|seen| seen.method() == "notifications/cancelled")
    );
    assert!(seen.iter().any(|seen| seen.line.starts_with("DELETE ")));
}

#[test]
fn a_bridge_offers_apps_only_when_told_and_gives_up_a_tool_call_at_its_deadline() {
    use omb_gate::remote_bridge::{Options, serve};
    let server = Server::start(|seen| match seen.method() {
        "initialize" => initialized(&seen.body["id"]),
        "tools/call" => Answer::Hang,
        _ => Answer::Fixed(202, vec![], String::new()),
    });
    let url = server.url("/mcp");
    let run = |options: Options| -> Vec<Value> {
        let (frames, framed) = channel();
        let (out, lines) = channel();
        let spec = remote_spec(&json!({ "type": "http", "url": url })).unwrap();
        frames.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "capabilities": { "extensions": { "io.modelcontextprotocol/ui": { "mimeTypes": ["engine/own"] } } } } }).to_string()).unwrap();
        let serving = thread::spawn(move || {
            serve(
                spec,
                &|_| None,
                framed,
                options,
                move |line| {
                    let _ = out.send(line);
                },
                |_| {},
            )
        });
        let hear = || -> Value {
            serde_json::from_str(&lines.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap()
        };
        let mut replies = vec![hear()];
        if options.call_deadline.is_some() {
            frames.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "slow" } }).to_string()).unwrap();
            replies.push(hear());
        }
        drop(frames);
        serving.join().unwrap();
        replies
    };
    let capabilities = |at: usize| {
        server
            .seen()
            .into_iter()
            .filter(|seen| seen.method() == "initialize")
            .nth(at)
            .unwrap()
            .body["params"]["capabilities"]
            .clone()
    };
    run(Options::default());
    assert_eq!(capabilities(0), json!({}));
    let replies = run(Options {
        offers_apps: true,
        call_deadline: Some(Duration::from_millis(200)),
    });
    assert_eq!(
        capabilities(1),
        json!({ "extensions": { "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] } } })
    );
    assert_eq!(
        replies[1],
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32800, "message": "MCP request cancelled" } })
    );
}

#[test]
fn a_redirect_is_followed_and_credentials_stay_on_their_origin() {
    let elsewhere = Server::start(|seen| {
        json_answer(
            json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "at": "elsewhere" } }),
        )
    });
    let away = elsewhere.url("/mcp");
    let server = Server::start(
        move |seen| match seen.line.split(' ').nth(1).unwrap_or("") {
            "/mcp" => Answer::Fixed(307, vec![("location", "/moved?x=1".into())], String::new()),
            "/moved?x=1" => json_answer(
                json!({ "jsonrpc": "2.0", "id": seen.body["id"], "result": { "at": "moved" } }),
            ),
            "/away" => Answer::Fixed(308, vec![("location", away.clone())], String::new()),
            _ => Answer::Fixed(302, vec![("location", "/loop".into())], String::new()),
        },
    );
    let headers = json!({ "Authorization": "Bearer keep-home", "X-Org": "acme" });
    let at =
        |path: &str| quiet(json!({ "type": "http", "url": server.url(path), "headers": headers }));
    assert_eq!(
        at("/mcp").request("tools/list", None, &soon()).unwrap(),
        json!({ "at": "moved" })
    );
    let moved = server.wait_for(|seen| seen.line.starts_with("POST /moved"));
    assert_eq!(
        (moved.header("authorization"), moved.body["method"].as_str()),
        (Some("Bearer keep-home"), Some("tools/list"))
    );
    assert_eq!(
        at("/away").request("tools/list", None, &soon()).unwrap(),
        json!({ "at": "elsewhere" })
    );
    let carried = elsewhere.seen();
    assert_eq!(
        (
            carried[0].header("authorization"),
            carried[0].header("x-org")
        ),
        (None, Some("acme"))
    );
    assert_eq!(
        at("/loop").request("tools/list", None, &soon()),
        Err(Failure::Network("request failed"))
    );
    assert_eq!(
        server
            .seen()
            .iter()
            .filter(|seen| seen.line.contains("/loop"))
            .count(),
        21
    );
}

#[test]
fn the_gate_sends_settings_from_its_own_environment_as_the_headers_its_upstream_names() {
    use std::process::{Command, Stdio};
    let server = Server::start(|seen| match seen.method() {
        "initialize" => initialized(&seen.body["id"]),
        _ => Answer::Fixed(202, vec![], String::new()),
    });
    let upstream = json!({
        "command": "never-started", "args": [], "env": {},
        "remote": { "type": "http", "url": server.url("/mcp"), "headers": { "authorization": "Bearer turn", "x-limit": "9" } },
        "envHeaders": { "x-limit": "FIXTURE_LIMIT", "x-share": "FIXTURE_SHARE", "x-unset": "FIXTURE_UNSET" },
    });
    let mut gate = Command::new(env!("CARGO_BIN_EXE_omb-gate"))
        .env_clear()
        .env("OMB_GATE_NAME", "agents")
        .env("OMB_GATE_BUDGET", "0")
        .env("OMB_GATE_UPSTREAM", upstream.to_string())
        .env("FIXTURE_LIMIT", "40")
        .env("FIXTURE_SHARE", "share:1200")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = gate.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(gate.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("\"serverInfo\""), "{line}");
    drop(input);
    assert_eq!(gate.wait().unwrap().code(), Some(0));
    let first = &server.seen()[0];
    assert_eq!(
        (
            first.header("authorization"),
            first.header("x-limit"),
            first.header("x-share"),
            first.header("x-unset")
        ),
        (Some("Bearer turn"), Some("40"), Some("share:1200"), None)
    );
}
