//! Playing a video or a sound from a message (server/message-media-links.ts and `parseAudioRange` in
//! server/attachments.ts). A player cannot send the body that names a file, so it is handed a link for the one file it
//! asked for. Security: the link alone opens nothing. Each use needs the same viewer, and what the message shares is
//! judged again.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;
use hyper::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_RANGE, HeaderName, HeaderValue,
    X_CONTENT_TYPE_OPTIONS,
};
use serde_json::{Value, json};

use crate::attachments::{FILE_MAX, disposition, served_as};
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;
use crate::sessions::now;
use crate::webhooks::random_word;

const IDLE: f64 = 15.0 * 60_000.0;
const LONGEST: f64 = 4.0 * 60.0 * 60_000.0;
const LINKS: usize = 512;
/// The most one answer carries; the player asks again for the rest.
const CHUNK: u64 = 8 * 1024 * 1024;

struct Link {
    id: String,
    /// The session that asked, or none for the owner on this computer.
    viewer: Option<String>,
    thread: String,
    message: String,
    path: String,
    idle_until: f64,
    ends: f64,
}

#[derive(Default)]
pub struct Links(Mutex<VecDeque<Link>>);

impl Links {
    fn issue(
        &self,
        viewer: Option<&str>,
        (thread, message): (&str, &str),
        path: &str,
        now: f64,
    ) -> String {
        let mut links = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        links.retain(|link| now < link.idle_until && now < link.ends);
        while links.len() >= LINKS {
            links.pop_front();
        }
        let id = random_word();
        links.push_back(Link {
            id: id.clone(),
            viewer: viewer.map(str::to_owned),
            thread: thread.to_owned(),
            message: message.to_owned(),
            path: path.to_owned(),
            idle_until: now + IDLE,
            ends: now + LONGEST,
        });
        id
    }

    /// The path the link stands for. A use keeps the link from going idle.
    fn follow(
        &self,
        id: &str,
        viewer: Option<&str>,
        (thread, message): (&str, &str),
        now: f64,
    ) -> Option<String> {
        let mut links = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let link = links.iter_mut().find(|link| {
            link.id == id
                && link.viewer.as_deref() == viewer
                && link.thread == thread
                && link.message == message
        })?;
        if now >= link.idle_until || now >= link.ends {
            return None;
        }
        link.idle_until = now + IDLE;
        Some(link.path.clone())
    }
}

#[derive(Debug, PartialEq)]
enum Part {
    Whole,
    /// The first and the last byte.
    Bytes(u64, u64),
    Nowhere,
}

fn part(asked: Option<&str>, size: u64) -> Part {
    let read = asked.and_then(|asked| asked.trim().strip_prefix("bytes=")?.split_once('-'));
    let number = |digits: &str| match digits {
        "" => Some(None),
        _ if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(Some(digits.parse().unwrap_or(u64::MAX)))
        }
        _ => None,
    };
    let Some((Some(from), Some(to))) = read.map(|(from, to)| (number(from), number(to))) else {
        return Part::Whole;
    };
    let (first, last) = match (from, to) {
        (None, None) => return Part::Whole,
        (None, Some(0)) => return Part::Nowhere,
        (None, Some(_)) if size == 0 => return Part::Nowhere,
        (None, Some(tail)) => (size.saturating_sub(tail), size - 1),
        (Some(first), _) if first >= size => return Part::Nowhere,
        (Some(first), Some(last)) if last < first => return Part::Whole,
        (Some(first), last) => (first, last.unwrap_or(u64::MAX).min(size - 1)),
    };
    Part::Bytes(first, last.min(first + CHUNK - 1))
}

fn played_as(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_string_lossy().to_lowercase();
    let kind = match &*extension {
        "m4v" => "video/x-m4v",
        extension => served_as(extension),
    };
    (kind.starts_with("video/") || kind.starts_with("audio/")).then_some(kind)
}

fn unplayable() -> Refused {
    let why = "only videos and audio can be played here";
    Refused::Asked(StatusCode::UNSUPPORTED_MEDIA_TYPE, why.into())
}

fn gone(_: io::Error) -> Refused {
    missing("the linked file is unavailable")
}

impl Server {
    /// A link the player of this message's file can read it from.
    pub(crate) fn media_link(
        &self,
        thread: &str,
        id: &str,
        body: &Value,
        viewer: Option<&str>,
    ) -> Result<Reply, Refused> {
        if !body["entry"].is_null() {
            let why = "a file inside a linked folder is not ported to omb-server";
            return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
        }
        let named = text(body, "path");
        let (path, _) = self.shared_file(thread, id, named, false)?;
        let kind = played_as(&path).ok_or_else(unplayable)?;
        let bytes = path.metadata().map_err(gone)?.len();
        let link = self.media.issue(viewer, (thread, id), named, now());
        let url = format!("/api/threads/{thread}/messages/{id}/file?media={link}");
        let answer = json!({ "url": url, "mime": kind, "bytes": bytes });
        let mut reply = reply::json(StatusCode::OK, &answer);
        let headers = reply.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        headers.insert(
            HeaderName::from_static("x-openmausbot-media"),
            HeaderValue::from_static("1"),
        );
        Ok(reply)
    }

    /// The part of the linked file its player asks for.
    pub(crate) fn play(
        &self,
        thread: &str,
        id: &str,
        link: &str,
        viewer: Option<&str>,
        range: Option<&str>,
    ) -> Result<Reply, Refused> {
        let followed = self.media.follow(link, viewer, (thread, id), now());
        let Some(named) = followed else {
            let why =
                json!({ "error": "that video link has expired", "code": "media_link_expired" });
            return Err(Refused::Told(StatusCode::NOT_FOUND, why));
        };
        let (path, name) = self.shared_file(thread, id, &named, false)?;
        let kind = played_as(&path).ok_or_else(unplayable)?;
        let file = File::open(&path).map_err(gone)?;
        let size = file.metadata().map_err(gone)?.len();
        let part = part(range, size);
        if part == Part::Whole && size > FILE_MAX as u64 {
            let why = "the file is too large to open here";
            return Err(Refused::Asked(StatusCode::PAYLOAD_TOO_LARGE, why.into()));
        }
        let (status, first, long) = match part {
            Part::Whole => (StatusCode::OK, 0, size),
            Part::Bytes(first, last) => (StatusCode::PARTIAL_CONTENT, first, last - first + 1),
            Part::Nowhere => (StatusCode::RANGE_NOT_SATISFIABLE, 0, 0),
        };
        let mut bytes = vec![0; long as usize];
        file.read_exact_at(&mut bytes, first).map_err(gone)?;
        let mut reply = reply::private(kind, bytes);
        *reply.status_mut() = status;
        let headers = reply.headers_mut();
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        let spot = match part {
            Part::Whole => None,
            Part::Bytes(first, last) => Some(format!("bytes {first}-{last}/{size}")),
            Part::Nowhere => Some(format!("bytes */{size}")),
        };
        if let Some(spot) = spot {
            let spot = HeaderValue::from_str(&spot).expect("a range is plain text");
            headers.insert(CONTENT_RANGE, spot);
        }
        let real = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(shown) = disposition("inline", name.as_deref().unwrap_or(&real)) {
            headers.insert(CONTENT_DISPOSITION, shown);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_plays_only_for_who_asked_on_the_same_message() {
        let links = Links::default();
        let id = links.issue(Some("a"), ("t1", "m1"), "/w/clip.mp4", 0.0);
        let follow = |id: &str, viewer, at| links.follow(id, viewer, at, 1.0);
        assert_eq!(
            follow(&id, Some("a"), ("t1", "m1")).as_deref(),
            Some("/w/clip.mp4")
        );
        assert_eq!(follow(&id, Some("b"), ("t1", "m1")), None);
        assert_eq!(follow(&id, None, ("t1", "m1")), None);
        assert_eq!(follow(&id, Some("a"), ("t1", "m2")), None);
        assert_eq!(follow(&id, Some("a"), ("t2", "m1")), None);
        assert_eq!(follow("made-up", Some("a"), ("t1", "m1")), None);
    }

    #[test]
    fn a_link_ends_when_idle_and_at_its_longest() {
        let links = Links::default();
        let at = ("t1", "m1");
        let idle = links.issue(None, at, "/w/a.mp4", 0.0);
        assert_eq!(links.follow(&idle, None, at, IDLE), None);
        let busy = links.issue(None, at, "/w/a.mp4", 0.0);
        let mut now = 0.0;
        while now + IDLE / 2.0 < LONGEST {
            now += IDLE / 2.0;
            assert!(links.follow(&busy, None, at, now).is_some(), "{now}");
        }
        assert_eq!(links.follow(&busy, None, at, LONGEST), None);
    }

    #[test]
    fn the_oldest_link_makes_room() {
        let links = Links::default();
        let first = links.issue(None, ("t", "m"), "/w/a.mp4", 0.0);
        for _ in 0..LINKS {
            links.issue(None, ("t", "m"), "/w/a.mp4", 0.0);
        }
        assert_eq!(links.follow(&first, None, ("t", "m"), 1.0), None);
    }

    #[test]
    fn a_player_gets_the_part_it_asks_for_and_no_more_than_a_chunk() {
        let size = 500 * 1024 * 1024;
        let of = |asked: &str| part(Some(asked), size);
        assert_eq!(of("bytes=0-"), Part::Bytes(0, CHUNK - 1));
        assert_eq!(of("bytes=0-1"), Part::Bytes(0, 1));
        assert_eq!(
            of(&format!("bytes=100-{}", size - 1)),
            Part::Bytes(100, 99 + CHUNK)
        );
        assert_eq!(of("bytes=-4"), Part::Bytes(size - 4, size - 1));
        assert_eq!(of(&format!("bytes={size}-")), Part::Nowhere);
        assert_eq!(of("bytes=-0"), Part::Nowhere);
        assert_eq!(part(Some("bytes=-4"), 0), Part::Nowhere);
        for whole in ["bytes=-", "bytes=9-3", "bytes=0-1,4-5", "lines=1-2", ""] {
            assert_eq!(of(whole), Part::Whole, "{whole}");
        }
        assert_eq!(part(None, size), Part::Whole);
    }

    #[test]
    fn only_videos_and_sounds_play() {
        let kind = |path| played_as(Path::new(path));
        assert_eq!(kind("/w/a.MP4"), Some("video/mp4"));
        assert_eq!(kind("/w/a.mov"), Some("video/quicktime"));
        assert_eq!(kind("/w/a.m4v"), Some("video/x-m4v"));
        assert_eq!(kind("/w/a.mp3"), Some("audio/mpeg"));
        for other in ["/w/a.html", "/w/a.png", "/w/a.pdf", "/w/mp4"] {
            assert_eq!(kind(other), None, "{other}");
        }
    }
}
