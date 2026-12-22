use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;

use crate::json::{self, MAX_DEPTH};

pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_BUDGET_MS: f64 = 4_000.0;
const HOOK_PATH: &str = "/api/internal/hook";

/// How long the helper may run: `OMB_HOOK_TIMEOUT_MS` when it is a positive number, never above four seconds.
pub fn budget(requested: Option<&str>) -> Duration {
    let ms = requested
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map_or(MAX_BUDGET_MS, |ms| ms.min(MAX_BUDGET_MS));
    Duration::from_secs_f64(ms / 1_000.0)
}

/// The time left for the request once the budget's last 300 ms are kept for answering, at least 200 ms.
pub fn request_budget(budget: Duration) -> Duration {
    budget
        .saturating_sub(Duration::from_millis(300))
        .max(Duration::from_millis(200))
}

/// The harness's address when the URL is `http://127.0.0.1` with an optional port and nothing after it.
pub fn loopback_address(url: &str) -> Option<SocketAddr> {
    let port = match url.strip_prefix("http://127.0.0.1")? {
        "" => 80,
        rest => {
            let digits = rest.strip_prefix(':')?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            digits.parse::<u16>().ok()?
        }
    };
    Some(SocketAddr::from(([127, 0, 0, 1], port)))
}

struct EventName(Option<Value>);

impl<'de> Deserialize<'de> for EventName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = EventName;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<EventName, A::Error> {
                let mut name = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "hook_event_name" {
                        name = Some(map.next_value::<Value>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(EventName(name))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

/// The `hook_event_name` of a hook payload, when the payload is a JSON object that names one.
pub fn event_name(payload: &str) -> Option<String> {
    if !json::nests_within(payload, MAX_DEPTH) {
        return None;
    }
    let mut reader = serde_json::Deserializer::from_str(payload);
    reader.disable_recursion_limit();
    let EventName(name) = EventName::deserialize(&mut reader).ok()?;
    reader.end().ok()?;
    match name? {
        Value::String(name) if !name.is_empty() => Some(name),
        _ => None,
    }
}

fn without_spacing(payload: &str) -> String {
    let (mut quoted, mut escaped) = (false, false);
    payload
        .chars()
        .filter(|&character| {
            if quoted {
                match character {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => quoted = false,
                    _ => {}
                }
                return true;
            }
            quoted = character == '"';
            !matches!(character, ' ' | '\t' | '\n' | '\r')
        })
        .collect()
}

/// The request body: the payload's own text without the spacing between its tokens, so the harness parses
/// the values Claude Code wrote and the body is no larger than a re-serialised one.
pub fn request_body(event: &str, payload: &str) -> String {
    format!(
        "{{\"event\":{},\"payload\":{}}}",
        json::stringify(event),
        without_spacing(payload)
    )
}

fn usable_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| (0x21..0x7f).contains(&byte))
}

/// The token for this turn, read when the hook runs because it changes per turn.
pub fn read_token(file: &str) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let token = text.trim();
    usable_token(token).then(|| token.to_owned())
}

fn unchunked(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|pair| pair == b"\r\n")?;
        let line = std::str::from_utf8(&body[..line_end]).ok()?;
        let size = usize::from_str_radix(line.split(';').next()?.trim(), 16).ok()?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(..size)?);
        body = body.get(size..)?.strip_prefix(b"\r\n")?;
    }
}

enum Framing {
    Chunked,
    Length(usize),
    UntilClose,
}

fn framed(response: &[u8]) -> Option<(u16, Framing, &[u8])> {
    let head_end = response.windows(4).position(|four| four == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&response[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()?
        .split_ascii_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let header = |wanted: &str| {
        lines.clone().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case(wanted)
                .then(|| value.trim())
        })
    };
    let framing =
        if header("transfer-encoding").is_some_and(|value| value.eq_ignore_ascii_case("chunked")) {
            Framing::Chunked
        } else {
            match header("content-length") {
                Some(length) => Framing::Length(length.parse().ok()?),
                None => Framing::UntilClose,
            }
        };
    Some((status, framing, &response[head_end + 4..]))
}

/// The body of a response, when its status is 2xx and all of the body its framing announces has arrived.
pub fn response_body(response: &[u8]) -> Option<Vec<u8>> {
    let (status, framing, body) = framed(response)?;
    if !(200..300).contains(&status) {
        return None;
    }
    match framing {
        Framing::Chunked => unchunked(body),
        Framing::Length(length) => body.get(..length).map(<[u8]>::to_vec),
        Framing::UntilClose => Some(body.to_vec()),
    }
}

fn arrived(response: &[u8]) -> bool {
    match framed(response) {
        Some((_, Framing::Chunked, body)) => unchunked(body).is_some(),
        Some((_, Framing::Length(length), body)) => body.len() >= length,
        Some((_, Framing::UntilClose, _)) | None => false,
    }
}

/// What the helper prints for the harness's answer: its `hookSpecificOutput`, or on the two events where
/// Claude Code reads plain stdout as context, its `context`.
pub fn hook_output(event: &str, answer: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(answer);
    let answer = json::parse(text.strip_prefix('\u{feff}').unwrap_or(&text))?;
    let answer = answer.as_object()?;
    if let Some(output @ (Value::Object(_) | Value::Array(_))) = answer.get("hookSpecificOutput") {
        return Some(format!(
            "{{\"hookSpecificOutput\":{}}}",
            json::stringify(output)
        ));
    }
    match answer.get("context") {
        Some(Value::String(context))
            if !context.is_empty() && matches!(event, "SessionStart" | "UserPromptSubmit") =>
        {
            Some(context.clone())
        }
        _ => None,
    }
}

/// Posts the event to the harness and returns the response once its announced body has arrived or the harness
/// closes, or nothing once the time is up.
pub fn post(address: SocketAddr, token: &str, body: &str, within: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + within;
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
    };
    let mut stream = TcpStream::connect_timeout(&address, left()?).ok()?;
    stream.set_write_timeout(left()).ok()?;
    let head = format!(
        "POST {HOOK_PATH} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body.as_bytes()).ok()?;
    let mut response = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        stream.set_read_timeout(Some(left()?)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) => return Some(response),
            Ok(read) => {
                response.extend_from_slice(&chunk[..read]);
                if arrived(&response) {
                    return Some(response);
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_is_the_requested_time_capped_at_four_seconds() {
        assert_eq!(budget(None), Duration::from_secs(4));
        assert_eq!(budget(Some("800")), Duration::from_millis(800));
        assert_eq!(budget(Some("9000")), Duration::from_secs(4));
        for raw in ["", "0", "-5", "soon", "NaN", "inf"] {
            assert_eq!(budget(Some(raw)), Duration::from_secs(4), "{raw}");
        }
        assert_eq!(
            request_budget(Duration::from_millis(800)),
            Duration::from_millis(500)
        );
        assert_eq!(
            request_budget(Duration::from_millis(300)),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn only_a_bare_loopback_url_is_an_address() {
        assert_eq!(
            loopback_address("http://127.0.0.1:8799"),
            Some(SocketAddr::from(([127, 0, 0, 1], 8799)))
        );
        assert_eq!(
            loopback_address("http://127.0.0.1"),
            Some(SocketAddr::from(([127, 0, 0, 1], 80)))
        );
        for url in [
            "",
            "http://127.0.0.1:8799/",
            "http://127.0.0.1:",
            "http://127.0.0.1:99999",
            "http://127.0.0.1.evil.test:80",
            "http://localhost:8799",
            "http://user@127.0.0.1:8799",
            "http://10.0.0.5:8799",
        ] {
            assert_eq!(loopback_address(url), None, "{url}");
        }
    }

    #[test]
    fn the_event_is_read_from_an_object_payload_only() {
        assert_eq!(
            event_name(r#"{"hook_event_name":"Stop","x":[1,{"y":null}]}"#).as_deref(),
            Some("Stop")
        );
        assert_eq!(
            event_name(r#"{"hook_event_name":"A","hook_event_name":"B"}"#).as_deref(),
            Some("B")
        );
        assert_eq!(
            event_name(r#"{"tool_response":"\ud83d","hook_event_name":"PostToolUse"}"#).as_deref(),
            Some("PostToolUse")
        );
        for payload in [
            "not json at all",
            "[]",
            "null",
            r#"{"hook_event_name":""}"#,
            r#"{"hook_event_name":7}"#,
            r#"{"other":"Stop"}"#,
            r#"{"hook_event_name":"Stop"} trailing"#,
        ] {
            assert_eq!(event_name(payload), None, "{payload}");
        }
    }

    #[test]
    fn the_payload_is_sent_without_the_spacing_between_tokens() {
        let payload = r#"{ "hook_event_name" : "Stop", "n": 1.0 }"#;
        let body = request_body("Stop", payload);
        let sent: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(sent["event"], "Stop");
        assert_eq!(
            body,
            r#"{"event":"Stop","payload":{"hook_event_name":"Stop","n":1.0}}"#
        );
        assert_eq!(
            request_body(
                "Stop",
                "{ \"a b\" :\t\"c \\\" d\\\\\" ,\r\n \"e\" : [ 1 , 2 ] }"
            ),
            r#"{"event":"Stop","payload":{"a b":"c \" d\\","e":[1,2]}}"#
        );
    }

    #[test]
    fn a_response_has_arrived_once_its_announced_body_is_in() {
        for (response, whole) in [
            ("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", true),
            ("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{", false),
            ("HTTP/1.1 413 Too Large\r\nContent-Length: 0\r\n\r\n", true),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
                true,
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n",
                false,
            ),
            ("HTTP/1.1 200 OK\r\n\r\n{}", false),
            ("HTTP/1.1 200 OK\r\nContent-Length: 2", false),
        ] {
            assert_eq!(arrived(response.as_bytes()), whole, "{response}");
        }
    }

    #[test]
    fn a_token_that_would_break_the_header_is_not_used() {
        assert!(usable_token("secret-token-123"));
        for token in ["", "two words", "line\nbreak", "tab\there", "caf\u{e9}"] {
            assert!(!usable_token(token), "{token:?}");
        }
    }

    #[test]
    fn a_response_body_is_read_by_length_by_chunks_or_to_the_end() {
        let ok = |response: &str| response_body(response.as_bytes());
        assert_eq!(
            ok("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}extra"),
            Some(b"{}".to_vec())
        );
        assert_eq!(
            ok(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=1\r\n\":1}\r\n0\r\n\r\n"
            ),
            Some(b"{\"a\":1}".to_vec())
        );
        assert_eq!(ok("HTTP/1.1 201 Created\r\n\r\n{}"), Some(b"{}".to_vec()));
        for refused in [
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1\r\n\r\n",
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\n{}",
            "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{}",
            "HTTP/1.1 200 OK\r\nContent-Length: 2",
        ] {
            assert_eq!(ok(refused), None, "{refused}");
        }
    }

    #[test]
    fn the_harness_answer_becomes_hook_output_or_context() {
        let out = |event: &str, answer: &str| hook_output(event, answer.as_bytes());
        assert_eq!(
            out(
                "PostToolUse",
                r#"{"ok":true,"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"x"},"context":"y"}"#
            )
            .as_deref(),
            Some(r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"x"}}"#)
        );
        assert_eq!(
            out("SessionStart", r#"{"context":"note"}"#).as_deref(),
            Some("note")
        );
        assert_eq!(
            out("UserPromptSubmit", r#"{"context":"note"}"#).as_deref(),
            Some("note")
        );
        for (event, answer) in [
            ("PostToolUse", r#"{"context":"note"}"#),
            ("SessionStart", r#"{"context":""}"#),
            ("SessionStart", r#"{"hookSpecificOutput":"text"}"#),
            ("SessionStart", r#"{"hookSpecificOutput":null}"#),
            ("SessionStart", "[]"),
            ("SessionStart", "not json"),
        ] {
            assert_eq!(out(event, answer), None, "{event} {answer}");
        }
    }
}
