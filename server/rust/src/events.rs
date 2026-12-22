//! The live event stream (server/routes/event-feed.ts, server/sse-fanout.ts, server/host/sse-replay.ts): what changed,
//! numbered, to every open stream, and the newest of it again to one that comes back.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::Response;
use hyper::body::{Body, Frame};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderName};
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, Interval, interval_at};

use crate::reply::Reply;
use crate::routes::number;
use crate::sessions::now;

const HEARTBEAT: Duration = Duration::from_secs(15);
const ALIVE: &str = ": keepalive\n\ndata: {\"kind\":\"ping\"}\n\n";
const KEPT_EVENTS: usize = 500;
/// In UTF-16 units, each event counted twice, as the original counts its text and its value.
const KEPT_UNITS: usize = 8_000_000;
/// A stream that has not taken this much is let go; it comes back and is told what it missed.
const MAX_WAITING_BYTES: usize = 4 * 1024 * 1024;

/// Which streams an event about one conversation of a bot goes to: those that asked for it alone, or the rest.
#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Thread,
    Whole,
}

pub struct Events {
    id: String,
    log: Mutex<Log>,
}

#[derive(Default)]
struct Log {
    last: u64,
    kept: VecDeque<Event>,
    units: usize,
    streams: Vec<Listener>,
    /// The last event whose whole form was never made, because no stream took it.
    skipped_whole: u64,
}

struct Event {
    number: u64,
    form: Option<Form>,
    units: usize,
    text: Bytes,
}

struct Listener {
    form: Form,
    waiting: Arc<AtomicUsize>,
    to: UnboundedSender<Bytes>,
}

impl Listener {
    fn takes(&self, form: Option<Form>) -> bool {
        form.is_none_or(|form| form == self.form)
    }

    /// False once the stream is gone or too far behind.
    fn tell(&self, text: &Bytes) -> bool {
        let waiting = self.waiting.fetch_add(text.len(), Ordering::Relaxed);
        waiting <= MAX_WAITING_BYTES && self.to.send(text.clone()).is_ok()
    }
}

impl Events {
    pub fn new() -> Self {
        let id = RandomState::new().build_hasher().finish();
        Self {
            id: format!("{:08x}", id >> 32),
            log: Mutex::default(),
        }
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn cursor(&self) -> String {
        format!("{}:{}", self.id, self.log().last)
    }

    pub fn tell(&self, event: &impl Serialize) {
        self.log().tell(&self.id, event, None);
    }

    /// One conversation of a bot changed: `thread` carries it alone, `whole` makes the bot with all of them, which is
    /// made only while a stream takes it.
    pub fn tell_thread<W: Serialize, E>(
        &self,
        thread: &impl Serialize,
        whole: impl FnOnce() -> Result<W, E>,
    ) -> Result<(), E> {
        let mut log = self.log();
        log.tell(&self.id, thread, Some(Form::Thread));
        if log.streams.iter().any(|stream| stream.form == Form::Whole) {
            log.tell(&self.id, &whole()?, Some(Form::Whole));
        } else {
            log.skipped_whole = log.last;
        }
        Ok(())
    }

    fn place(&self, cursor: &str) -> Option<u64> {
        let mut parts = cursor.split(':');
        let ours = parts.next() == Some(self.id.as_str());
        let place = parts.next().filter(|_| ours).and_then(number)?;
        let whole = place >= 0.0 && place.fract() == 0.0 && place < 9_007_199_254_740_992.0;
        whole.then_some(place as u64)
    }

    /// `until` ends the stream with the session it was opened by.
    pub fn open(
        &self,
        asked: &HeaderMap,
        since: Option<&str>,
        form: Form,
        until: Option<f64>,
    ) -> Reply {
        let last = asked.get("last-event-id").and_then(|id| id.to_str().ok());
        let place = last
            .and_then(|last| self.place(last))
            .or_else(|| since.and_then(|since| self.place(since)));
        let (to, from) = unbounded_channel();
        let listener = Listener {
            form,
            waiting: Arc::default(),
            to,
        };
        let stream = Stream {
            waiting: listener.waiting.clone(),
            from,
            heartbeat: interval_at(Instant::now() + HEARTBEAT, HEARTBEAT),
            until,
        };
        let mut log = self.log();
        let resumed = place.filter(|place| log.covers(*place, form));
        let cursor = format!("{}:{}", self.id, log.last);
        let hello = json!({ "kind": "hello", "cursor": cursor, "resumed": resumed.is_some() });
        let mut missed = log
            .kept
            .iter()
            .filter(|event| resumed.is_some_and(|place| event.number > place))
            .filter(|event| listener.takes(event.form));
        let told = listener.tell(&Bytes::from(format!("data: {hello}\n\n")))
            && missed.all(|event| listener.tell(&event.text));
        if told {
            log.streams.push(listener);
        }
        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .header(CACHE_CONTROL, "no-cache")
            .header(HeaderName::from_static("x-accel-buffering"), "no")
            .body(stream.boxed())
            .expect("the headers are fixed text")
    }
}

impl Log {
    fn tell(&mut self, id: &str, event: &impl Serialize, form: Option<Form>) {
        self.last += 1;
        let number = self.last;
        let mut json = serde_json::to_string(event).expect("an event is plain JSON");
        assert_eq!(json.pop(), Some('}'), "an event is an object with members");
        json.push_str(&format!(",\"seq\":{number}}}"));
        let text = Bytes::from(format!("id: {id}:{number}\ndata: {json}\n\n"));
        self.streams
            .retain(|stream| !stream.to.is_closed() && (!stream.takes(form) || stream.tell(&text)));
        let units = 2 * json.encode_utf16().count();
        self.units += units;
        self.kept.push_back(Event {
            number,
            form,
            units,
            text,
        });
        while self.kept.len() > 1 && (self.kept.len() > KEPT_EVENTS || self.units > KEPT_UNITS) {
            let oldest = self.kept.pop_front().expect("more than one is kept");
            self.units -= oldest.units;
        }
    }

    /// Whether a stream that saw everything up to `place` can be told all it missed.
    fn covers(&self, place: u64, form: Form) -> bool {
        let held = match self.kept.front() {
            None => place == self.last,
            Some(oldest) => oldest.number <= place + 1,
        };
        place <= self.last && held && (form == Form::Thread || self.skipped_whole <= place)
    }
}

struct Stream {
    waiting: Arc<AtomicUsize>,
    from: UnboundedReceiver<Bytes>,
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
        if let Poll::Ready(told) = self.from.poll_recv(context) {
            return Poll::Ready(told.map(|text| {
                self.waiting.fetch_sub(text.len(), Ordering::Relaxed);
                Ok(Frame::data(text))
            }));
        }
        ready!(self.heartbeat.poll_tick(context));
        let live = self.until.is_none_or(|until| until > now());
        Poll::Ready(live.then(|| Ok(Frame::data(Bytes::from_static(ALIVE.as_bytes())))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events() -> Events {
        Events {
            id: "ab".into(),
            log: Mutex::default(),
        }
    }

    fn listen(events: &Events, form: Form) -> UnboundedReceiver<Bytes> {
        let (to, from) = unbounded_channel();
        events.log().streams.push(Listener {
            form,
            waiting: Arc::default(),
            to,
        });
        from
    }

    fn told(from: &mut UnboundedReceiver<Bytes>) -> Vec<String> {
        std::iter::from_fn(|| from.try_recv().ok())
            .map(|text| String::from_utf8(text.to_vec()).unwrap())
            .collect()
    }

    #[test]
    fn a_cursor_counts_only_in_the_run_that_gave_it() {
        for (cursor, place) in [
            ("ab:0", Some(0)),
            ("ab:7", Some(7)),
            ("ab:", Some(0)),
            ("ab:0:x", Some(0)),
            ("ab", None),
            ("cd:0", None),
            ("", None),
            ("ab:-1", None),
            ("ab:x", None),
            ("ab:1.5", None),
        ] {
            assert_eq!(events().place(cursor), place, "{cursor}");
        }
    }

    #[test]
    fn a_thread_event_goes_to_each_stream_in_the_form_it_takes() {
        let events = events();
        let mut thread = listen(&events, Form::Thread);
        let part = json!({ "kind": "bot", "part": true });
        let whole = || Ok::<_, ()>(json!({ "kind": "bot" }));
        events.tell_thread(&part, whole).unwrap();
        assert!(events.log().covers(0, Form::Thread) && !events.log().covers(0, Form::Whole));
        let mut all = listen(&events, Form::Whole);
        events.tell_thread(&part, whole).unwrap();
        events.tell(&json!({ "kind": "x" }));
        let part =
            |n| format!("id: ab:{n}\ndata: {{\"kind\":\"bot\",\"part\":true,\"seq\":{n}}}\n\n");
        let last = "id: ab:4\ndata: {\"kind\":\"x\",\"seq\":4}\n\n".to_owned();
        assert_eq!(told(&mut thread), [part(1), part(2), last.clone()]);
        assert_eq!(
            told(&mut all),
            [
                "id: ab:3\ndata: {\"kind\":\"bot\",\"seq\":3}\n\n".to_owned(),
                last
            ]
        );
        assert!(events.log().covers(1, Form::Whole) && !events.log().covers(5, Form::Thread));
    }

    #[test]
    fn only_the_newest_is_kept_and_a_stream_that_takes_nothing_is_let_go() {
        let events = events();
        let mut slow = listen(&events, Form::Whole);
        let large = json!({ "kind": "x", "text": "y".repeat(1_000_000) });
        for _ in 0..8 {
            events.tell(&large);
        }
        let log = events.log();
        assert!(log.streams.is_empty() && told(&mut slow).len() == 5);
        assert!(log.kept.len() == 3 && log.covers(5, Form::Thread) && !log.covers(4, Form::Thread));
    }
}
