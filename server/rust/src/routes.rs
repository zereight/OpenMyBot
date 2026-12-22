use std::sync::Arc;

use hyper::body::Incoming;
use hyper::{Method, Request, StatusCode};
use url::Url;

use crate::access;
use crate::messages::{Messages, Place};
use crate::owners::Owners;
use crate::reply::{self, Reply};

const DEFAULT_PAGE: usize = 50;
const PAGE_MAX: f64 = 200.0;

pub struct Server {
    pub owners: Owners,
    pub messages: Messages,
}

impl Server {
    pub async fn answer(self: Arc<Self>, request: Request<Incoming>) -> Reply {
        let Ok(url) = Url::parse("http://localhost").and_then(|base| {
            base.join(
                request
                    .uri()
                    .path_and_query()
                    .map_or("/", |path| path.as_str()),
            )
        }) else {
            return reply::error(StatusCode::BAD_REQUEST, "invalid request URL");
        };
        if let Err(refusal) = access::owner(request.headers()) {
            return refusal.reply();
        }
        if request.method() == Method::GET
            && let Some(thread) = messages_of(url.path())
        {
            let thread = thread.to_owned();
            return tokio::task::spawn_blocking(move || self.thread_messages(&thread, &url))
                .await
                .expect("a reading task neither panics nor is cancelled");
        }
        reply::error(
            StatusCode::NOT_IMPLEMENTED,
            &format!(
                "{} {} is not ported to omb-server",
                request.method(),
                url.path()
            ),
        )
    }

    fn thread_messages(&self, thread: &str, url: &Url) -> Reply {
        if !self.owners.has(thread) {
            return reply::error(StatusCode::NOT_FOUND, "no such conversation");
        }
        let asked = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let limit = match asked("limit").map(|raw| page_size(&raw)) {
            None => DEFAULT_PAGE,
            Some(Some(limit)) => limit,
            Some(None) => {
                return reply::error(
                    StatusCode::BAD_REQUEST,
                    "limit must be a non-negative whole number",
                );
            }
        };
        let given = |name| asked(name).filter(|id| !id.is_empty());
        let place = match (given("before"), given("around")) {
            (Some(_), Some(_)) => {
                return reply::error(
                    StatusCode::BAD_REQUEST,
                    "before and around cannot be combined",
                );
            }
            (Some(id), None) => Place::Before(id),
            (None, Some(id)) => Place::Around(id),
            (None, None) => Place::Newest,
        };
        match self.messages.page(thread, &place, limit) {
            Ok(Some(page)) => reply::json(StatusCode::OK, &page),
            Ok(None) => reply::error(StatusCode::NOT_FOUND, "no such message"),
            Err(error) => {
                eprintln!("omb-server: reading {thread}: {error}");
                reply::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not read the conversation",
                )
            }
        }
    }
}

fn messages_of(path: &str) -> Option<&str> {
    let thread = path
        .strip_prefix("/api/threads/")?
        .strip_suffix("/messages")?;
    let word = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (!thread.is_empty() && thread.bytes().all(word)).then_some(thread)
}

/// `Number(raw)` in JavaScript, kept when it is a whole number from 0, at most a page.
fn page_size(raw: &str) -> Option<usize> {
    let raw = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let digits = |prefix: [&str; 2], radix| {
        prefix
            .iter()
            .find_map(|prefix| raw.strip_prefix(prefix))
            .filter(|digits| !digits.starts_with('+'))
            .map(|digits| {
                u128::from_str_radix(digits, radix)
                    .ok()
                    .map(|size| size as f64)
            })
    };
    let size = if raw.is_empty() {
        0.0
    } else if let Some(size) = digits(["0x", "0X"], 16)
        .or_else(|| digits(["0o", "0O"], 8))
        .or_else(|| digits(["0b", "0B"], 2))
    {
        size?
    } else if raw
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        raw.parse::<f64>().ok()?
    } else {
        return None;
    };
    (size.is_finite() && size.fract() == 0.0 && size >= 0.0).then(|| size.min(PAGE_MAX) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_size_reads_as_javascript_reads_a_number() {
        for (raw, size) in [
            ("", Some(0)),
            ("0", Some(0)),
            ("-0", Some(0)),
            (" 7 ", Some(7)),
            ("1e1", Some(10)),
            ("0x10", Some(16)),
            ("0b11", Some(3)),
            ("5.0", Some(5)),
            ("5.", Some(5)),
            ("+5", Some(5)),
            ("201", Some(200)),
            ("1e999", None),
            ("1.5", None),
            ("-1", None),
            ("x", None),
            ("Infinity", None),
            ("nan", None),
            ("1_0", None),
            ("0x", None),
            ("0x+1", None),
            (".", None),
        ] {
            assert_eq!(page_size(raw), size, "{raw:?}");
        }
    }

    #[test]
    fn only_a_conversations_messages_path_names_one() {
        assert_eq!(messages_of("/api/threads/a-B_1/messages"), Some("a-B_1"));
        for path in [
            "/api/threads//messages",
            "/api/threads/a/b/messages",
            "/api/threads/a%20/messages",
            "/api/threads/a/messages/",
        ] {
            assert_eq!(messages_of(path), None, "{path}");
        }
    }
}
