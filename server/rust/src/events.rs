//! The live event stream (server/routes/event-feed.ts, server/sse-fanout.ts). Nothing happens in this server yet, so a
//! stream says hello and then only that it is alive.

use std::convert::Infallible;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::Response;
use hyper::body::{Body, Frame};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderName};
use serde_json::json;
use tokio::time::{Instant, Interval, interval_at};

use crate::reply::Reply;
use crate::routes::number;
use crate::sessions::now;

const HEARTBEAT: Duration = Duration::from_secs(15);
const ALIVE: &str = ": keepalive\n\ndata: {\"kind\":\"ping\"}\n\n";

/// This run's stream: its id makes a cursor from an earlier run worthless here.
pub struct Events {
    id: String,
    last: u64,
}

impl Events {
    pub fn new() -> Self {
        let id = RandomState::new().build_hasher().finish();
        Self {
            id: format!("{:08x}", id >> 32),
            last: 0,
        }
    }

    pub fn cursor(&self) -> String {
        format!("{}:{}", self.id, self.last)
    }

    fn place(&self, cursor: &str) -> Option<f64> {
        let mut parts = cursor.split(':');
        let ours = parts.next() == Some(self.id.as_str());
        parts
            .next()
            .filter(|_| ours)
            .and_then(number)
            .filter(|place| {
                *place >= 0.0 && place.fract() == 0.0 && *place < 9_007_199_254_740_992.0
            })
    }

    /// `until` ends the stream with the session it was opened by.
    pub fn open(&self, asked: &HeaderMap, since: Option<&str>, until: Option<f64>) -> Reply {
        let last = asked.get("last-event-id").and_then(|id| id.to_str().ok());
        let place = last
            .and_then(|last| self.place(last))
            .or_else(|| since.and_then(|since| self.place(since)));
        let resumed = place == Some(self.last as f64);
        let hello = json!({ "kind": "hello", "cursor": self.cursor(), "resumed": resumed });
        let stream = Stream {
            hello: Some(Bytes::from(format!("data: {hello}\n\n"))),
            heartbeat: interval_at(Instant::now() + HEARTBEAT, HEARTBEAT),
            until,
        };
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .header(CACHE_CONTROL, "no-cache")
            .header(HeaderName::from_static("x-accel-buffering"), "no")
            .body(stream.boxed())
            .expect("the headers are fixed text")
    }
}

struct Stream {
    hello: Option<Bytes>,
    heartbeat: Interval,
    until: Option<f64>,
}

impl Body for Stream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if let Some(hello) = self.hello.take() {
            return Poll::Ready(Some(Ok(Frame::data(hello))));
        }
        ready!(self.heartbeat.poll_tick(context));
        let live = self.until.is_none_or(|until| until > now());
        Poll::Ready(live.then(|| Ok(Frame::data(Bytes::from_static(ALIVE.as_bytes())))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_counts_only_in_the_run_that_gave_it() {
        let events = Events {
            id: "ab".into(),
            last: 0,
        };
        for (cursor, place) in [
            ("ab:0", Some(0.0)),
            ("ab:7", Some(7.0)),
            ("ab:", Some(0.0)),
            ("ab:0:x", Some(0.0)),
            ("ab", None),
            ("cd:0", None),
            ("", None),
            ("ab:-1", None),
            ("ab:x", None),
            ("ab:1.5", None),
        ] {
            assert_eq!(events.place(cursor), place, "{cursor}");
        }
    }
}
