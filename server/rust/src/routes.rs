use std::sync::Arc;

use hyper::body::Incoming;
use hyper::header::SET_COOKIE;
use hyper::{Method, Request, StatusCode};
use serde_json::json;
use url::Url;

use crate::access::Gate;
use crate::messages::{Error, Messages, Page, Place};
use crate::reply::{self, Reply};
use crate::roster::{Bot, Roster};

const DEFAULT_PAGE: usize = 50;
const PAGE_MAX: f64 = 200.0;

pub struct Server {
    pub gate: Gate,
    pub roster: Roster,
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
        let allowed = match self.gate.judge(request.method(), request.headers()) {
            Ok(allowed) => allowed,
            Err(refusal) => return refusal.reply(),
        };
        let mut reply = self.route(request.method(), url).await;
        if let Some(cookie) = allowed.cookie {
            let cookie = cookie
                .parse()
                .expect("a cookie that came in a header fits one");
            reply.headers_mut().insert(SET_COOKIE, cookie);
        }
        reply
    }

    async fn route(self: Arc<Self>, method: &Method, url: Url) -> Reply {
        if method == Method::GET
            && let Some(route) = Route::of(url.path())
        {
            return tokio::task::spawn_blocking(move || self.read(&route, &url))
                .await
                .expect("a reading task neither panics nor is cancelled");
        }
        reply::error(
            StatusCode::NOT_IMPLEMENTED,
            &format!("{} {} is not ported to omb-server", method, url.path()),
        )
    }

    fn read(&self, route: &Route, url: &Url) -> Reply {
        let asked = Asked(url);
        let answered = match route {
            Route::Bots => self.bots(&asked),
            Route::Bot(id) => self.bot(id, &asked),
            Route::Messages(thread) => self.thread_messages(thread, &asked),
        };
        answered.unwrap_or_else(|refused| match refused {
            Refused::Asked(status, why) => reply::error(status, &why),
            Refused::Failed(error) => {
                eprintln!("omb-server: {}: {error}", url.path());
                reply::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not read the data folder",
                )
            }
        })
    }

    fn bots(&self, asked: &Asked) -> Result<Reply, Refused> {
        if asked.raw("threads").as_deref() == Some("page") {
            return Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "threads=page is not ported to omb-server".into(),
            ));
        }
        let limit = asked.size("messages")?;
        let tail = asked.size("tail")?;
        let open = asked.raw("open").unwrap_or_default();
        let open: Vec<&str> = open.split(',').collect();
        let bots = self
            .roster
            .bots
            .iter()
            .map(|bot| {
                let tail = tail.filter(|_| !open.contains(&bot.id()));
                Ok(bot.wire(&self.bot_page(bot, limit, tail)?)?)
            })
            .collect::<Result<Vec<_>, Refused>>()?;
        let rooms = self
            .roster
            .rooms
            .iter()
            .map(|room| {
                let page = self.newest(room.thread(), limit)?;
                Ok(room.wire(&page, &self.roster.chief_absent(room))?)
            })
            .collect::<Result<Vec<_>, Refused>>()?;
        let controls = self
            .roster
            .bots
            .iter()
            .map(|bot| {
                (
                    bot.id().to_owned(),
                    json!({ "held": false, "helpReason": null }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Snapshot<'a, B, R> {
            bots: Vec<B>,
            bot_queued_messages: serde_json::Value,
            sections: &'a [String],
            department_meta: serde_json::Value,
            groups: Vec<R>,
            computer_control: serde_json::Map<String, serde_json::Value>,
            together: serde_json::Value,
        }
        Ok(reply::json(
            StatusCode::OK,
            &Snapshot {
                bots,
                bot_queued_messages: json!({}),
                sections: &self.roster.sections,
                department_meta: json!({ "members": {}, "coordination": { "enabled": false, "mode": "all" } }),
                groups: rooms,
                computer_control: controls,
                together: json!({ "newBot": true }),
            },
        ))
    }

    fn bot(&self, id: &str, asked: &Asked) -> Result<Reply, Refused> {
        let bot = self.roster.bot(id).ok_or(missing("no such bot"))?;
        let page = self.bot_page(bot, asked.size("messages")?, None)?;
        #[derive(serde::Serialize)]
        struct One<B> {
            bot: B,
        }
        Ok(reply::json(
            StatusCode::OK,
            &One {
                bot: bot.wire(&page)?,
            },
        ))
    }

    fn bot_page(
        &self,
        bot: &Bot,
        limit: Option<usize>,
        tail: Option<usize>,
    ) -> Result<Page, Error> {
        match (limit, tail) {
            (Some(limit), Some(tail)) if tail < limit => {
                self.messages
                    .held(bot.thread(), tail, limit, bot.read_cursor())
            }
            _ => self.newest(bot.thread(), limit),
        }
    }

    fn newest(&self, thread: &str, limit: Option<usize>) -> Result<Page, Error> {
        match limit {
            None => self.messages.whole(thread),
            Some(limit) => Ok(self
                .messages
                .page(thread, &Place::Newest, limit)?
                .expect("the newest page names no message")),
        }
    }

    fn thread_messages(&self, thread: &str, asked: &Asked) -> Result<Reply, Refused> {
        if !self.roster.has_thread(thread) {
            return Err(missing("no such conversation"));
        }
        let limit = asked.size("limit")?.unwrap_or(DEFAULT_PAGE);
        let given = |name| asked.raw(name).filter(|id| !id.is_empty());
        let place = match (given("before"), given("around")) {
            (Some(_), Some(_)) => {
                return Err(Refused::Asked(
                    StatusCode::BAD_REQUEST,
                    "before and around cannot be combined".into(),
                ));
            }
            (Some(id), None) => Place::Before(id),
            (None, Some(id)) => Place::Around(id),
            (None, None) => Place::Newest,
        };
        let page = self.messages.page(thread, &place, limit)?;
        Ok(reply::json(
            StatusCode::OK,
            &page.ok_or(missing("no such message"))?,
        ))
    }
}

enum Refused {
    Asked(StatusCode, String),
    Failed(Error),
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

fn missing(why: &str) -> Refused {
    Refused::Asked(StatusCode::NOT_FOUND, why.into())
}

struct Asked<'a>(&'a Url);

impl Asked<'_> {
    fn raw(&self, name: &str) -> Option<String> {
        let mut pairs = self.0.query_pairs();
        pairs
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }

    fn size(&self, name: &str) -> Result<Option<usize>, Refused> {
        self.raw(name)
            .map(|raw| {
                page_size(&raw).ok_or_else(|| {
                    Refused::Asked(
                        StatusCode::BAD_REQUEST,
                        format!("{name} must be a non-negative whole number"),
                    )
                })
            })
            .transpose()
    }
}

#[derive(Debug, PartialEq)]
enum Route {
    Bots,
    Bot(String),
    Messages(String),
}

impl Route {
    fn of(path: &str) -> Option<Self> {
        let word = |id: &str| {
            let kept = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
            (!id.is_empty() && id.bytes().all(kept)).then(|| id.to_owned())
        };
        if path == "/api/bots" {
            return Some(Self::Bots);
        }
        if let Some(id) = path.strip_prefix("/api/bots/") {
            return word(id).map(Self::Bot);
        }
        let thread = path
            .strip_prefix("/api/threads/")?
            .strip_suffix("/messages")?;
        word(thread).map(Self::Messages)
    }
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
    fn a_path_names_a_route_only_whole() {
        assert_eq!(Route::of("/api/bots"), Some(Route::Bots));
        assert_eq!(
            Route::of("/api/bots/a-B_1"),
            Some(Route::Bot("a-B_1".into()))
        );
        assert_eq!(
            Route::of("/api/threads/a/messages"),
            Some(Route::Messages("a".into()))
        );
        for path in [
            "/api/bots/",
            "/api/bots/a/threads",
            "/api/threads//messages",
            "/api/threads/a/b/messages",
            "/api/threads/a%20/messages",
            "/api/threads/a/messages/",
        ] {
            assert_eq!(Route::of(path), None, "{path}");
        }
    }
}
