//! `show_html`: a page a bot shows in a conversation, what its frame is given, and what it may ask for
//! (server/chat-apps.ts, server/routes/chat-apps.ts, server/page-files.ts and shared/app-frame/). Security: a page is
//! kept without its secrets, is served only to a sandboxed frame under a policy that leads the document, and a folder
//! page's files answer only to a token made for a page still in its conversation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, PoisonError};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, HeaderName, HeaderValue, RANGE,
};
use hyper::{HeaderMap, Method, Response, StatusCode};
use omb_gate::json::{cut_at, is_js_space, stringify, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};
use url::Url;

use crate::app_docs::{self, Stored};
use crate::engine::uuid;
use crate::held::Held;
use crate::messages::Error;
use crate::page_folder;
use crate::replies::one_line;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::sessions::now;
use crate::teammates::Asker;
use crate::turns::row;

/// The policies, the helper and the shells a page's frame is made of, written by server/apps-vectors.test.ts.
pub static FRAME: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("app_frame.json")).expect("the file is part of this program")
});
pub const FILES: &str = "/api/page-files/";
const HTML: usize = 256 * 1024;
const INDEX: usize = 2 * 1024 * 1024;
const TITLE: usize = 80;
const FALLBACK: usize = 1_500;
const EXCERPT: usize = 600;
const CONTEXT: usize = 4_000;
const VERSIONS: usize = 10;
const TOKENS: usize = 5_000;
const MINUTE: f64 = 60_000.0;
const HOUR: f64 = 60.0 * MINUTE;
const DAY: f64 = 24.0 * HOUR;
const NO_SUCH: &str = "No page with that id in this conversation.";
const NOT_HERE: &str = "That app is not in this conversation.";
const REFUSED: i64 = -32_000;
const WRONG: i64 = -32_602;

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub fn clip(text: &str, most: usize) -> String {
    if utf16_len(text) <= most {
        return text.to_owned();
    }
    let cut = cut_at(text, most - 1);
    format!("{}…", cut.trim_end_matches(is_js_space))
}

fn is_id(id: &str) -> bool {
    let kept = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (1..=128).contains(&id.len()) && id.bytes().all(kept)
}

#[derive(Debug, PartialEq)]
enum Page {
    Html(String),
    Jsx(String),
    Folder(String),
}

/// What a call asks to be shown. `app` is the page it takes the place of.
#[derive(Debug)]
struct Show {
    app: Option<String>,
    page: Page,
    title: Option<String>,
    frameless: Option<bool>,
    height: Option<i64>,
    fallback: Option<String>,
    /// `None` where the call does not say, so a page that takes another's place keeps what that one had.
    state: Option<bool>,
}

fn whole(html: &str) -> String {
    static ROOT: LazyLock<Regex> = LazyLock::new(|| fixed(r"<(?:html|body)(?:[\s>/]|$)"));
    if ROOT.find(html).is_some() {
        return html.to_owned();
    }
    format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body>{html}</body></html>")
}

fn fixed(source: &str) -> Regex {
    Regex::with_flags(source, "i").expect("a fixed pattern compiles")
}

fn page(asked: &Value) -> Result<Page, String> {
    let given = |name: &&&str| !asked[**name].is_null();
    if ["html", "jsx", "path"].iter().filter(given).count() > 1 {
        return Err("Send one of html, jsx or path.".into());
    }
    if !asked["path"].is_null() {
        let path = trimmed(asked["path"].as_str().unwrap_or_default());
        if path.is_empty() || utf16_len(path) > 4_096 {
            return Err(
                "path: the folder with index.html, or the .html file, in your working folder."
                    .into(),
            );
        }
        return Ok(Page::Folder(path.to_owned()));
    }
    let jsx = !asked["jsx"].is_null();
    let (name, holds, needs, advice) = match jsx {
        true => (
            "jsx",
            "one React component file",
            "send one React component file with a default export",
            "embed less data",
        ),
        false => (
            "html",
            "one HTML document",
            "send one HTML document with inline style and script",
            "load libraries from a CDN and embed less data",
        ),
    };
    let text = asked[name].as_str();
    let text = trimmed(text.ok_or_else(|| format!("{name}: must be a string holding {holds}."))?);
    if text.is_empty() {
        return Err(format!("{name}: is empty; {needs}."));
    }
    if text.len() > HTML {
        let bytes = text.len();
        return Err(format!(
            "{name}: is {bytes} bytes, over the {HTML}-byte limit; {advice}."
        ));
    }
    if !jsx {
        return Ok(Page::Html(whole(text)));
    }
    static EXPORT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bexport\s+default\b").expect("a fixed pattern compiles"));
    match EXPORT.find(text) {
        Some(_) => Ok(Page::Jsx(text.to_owned())),
        None => Err("jsx: needs `export default` of the page's component.".into()),
    }
}

fn title(given: &Value) -> Result<String, String> {
    let given = given
        .as_str()
        .ok_or("title: must be a string of 1 to 80 characters.")?;
    let title = one_line(given);
    if title.is_empty() || utf16_len(&title) > TITLE {
        return Err("title: must be 1 to 80 characters on one line.".into());
    }
    Ok(title)
}

fn flag(asked: &Value, name: &str) -> Result<Option<bool>, String> {
    match &asked[name] {
        Value::Null => Ok(None),
        Value::Bool(on) => Ok(Some(*on)),
        _ => Err(format!("{name}: must be true or false.")),
    }
}

/// Whether the page keeps state of its own, the one thing of `uses` this server has.
fn uses(asked: &Value) -> Result<Option<bool>, String> {
    let read;
    let list = match asked {
        Value::Null => return Ok(None),
        Value::String(text) if trimmed(text).starts_with('[') => {
            read = serde_json::from_str(text).unwrap_or(Value::Null);
            &read
        }
        Value::String(text) => {
            read = text.split(',').map(Value::from).collect();
            &read
        }
        list => list,
    };
    let is_state = |one: &Value| {
        one.as_str()
            .is_some_and(|one| trimmed(one).eq_ignore_ascii_case("state"))
    };
    match list.as_array() {
        Some(list) if list.iter().all(is_state) => Ok(Some(!list.is_empty())),
        _ => Err("uses: only \"state\" works in this app; a page here cannot read Data tables or call connected apps. Put the data in the page, or in files beside its index.html.".into()),
    }
}

impl Show {
    /// `parseShowHtmlInput` and `parseUpdateHtmlInput`.
    fn read(asked: &Value) -> Result<Self, String> {
        let app = match asked["app_id"].as_str().map(trimmed) {
            None | Some("") => None,
            Some(id) if is_id(id) => Some(id.to_owned()),
            Some(_) => return Err("app_id: is required, the id show_html returned.".into()),
        };
        let page = page(asked)?;
        let title = match &asked["title"] {
            Value::Null if app.is_some() => None,
            given => Some(title(given)?),
        };
        let frameless = flag(asked, "frameless")?;
        if flag(asked, "live")? == Some(true) {
            return Err(match page {
                Page::Folder(_) => "live: a page does not reload by itself in this app. Show it without live, and call show_html again with its app_id after a change.",
                _ => "live: only a page from a folder (path) can be live.",
            }
            .into());
        }
        let mut show = Self {
            app,
            page,
            title,
            frameless,
            height: None,
            fallback: None,
            state: uses(&asked["uses"])?,
        };
        if show.app.is_some() {
            return Ok(show);
        }
        show.height = match &asked["height"] {
            Value::Null => None,
            Value::Number(px) => {
                let px = px.as_f64().unwrap_or_default().clamp(80.0, 720.0);
                Some((px + 0.5).floor() as i64)
            }
            _ => return Err("height: must be a number of pixels, 80 to 720.".into()),
        };
        show.fallback = match &asked["fallback_text"] {
            Value::Null => None,
            Value::String(text) if utf16_len(trimmed(text)) > FALLBACK => {
                return Err(format!(
                    "fallback_text: must be at most {FALLBACK} characters."
                ));
            }
            Value::String(text) => Some(trimmed(text).to_owned()).filter(|text| !text.is_empty()),
            _ => return Err("fallback_text: must be a string.".into()),
        };
        Ok(show)
    }
}

/// The words of a page: without what `hidden` matches, its entities read.
fn words_of(html: &str, hidden: &[Regex]) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| fixed(r"&(#\d+|#x[\da-f]+|[a-z]+\d*);"));
    let mut text = html.to_owned();
    for pattern in hidden {
        text = pattern.replace_all_with(&text, |_| " ".into());
    }
    let text = ENTITY.replace_all_with(&text, |found| {
        let whole = &text[found.range()];
        let name = whole[1..whole.len() - 1].to_lowercase();
        let known = match &*name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                let code = match (name.strip_prefix("#x"), name.strip_prefix('#')) {
                    (Some(hex), _) => u32::from_str_radix(hex, 16).ok(),
                    (_, Some(digits)) => digits.parse().ok(),
                    _ => None,
                };
                code.filter(|code| *code > 0).and_then(char::from_u32)
            }
        };
        known.map_or_else(|| whole.to_owned(), String::from)
    });
    one_line(&text)
}

/// A preview of what a page says, never a sanitizer (`htmlVisibleText`).
fn visible(html: &str) -> String {
    static HIDDEN: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            fixed(r"<!--[\s\S]*?(?:-->|$)"),
            fixed(r"<(script|style|template|noscript|title|head)\b[\s\S]*?(?:<\/\1\s*>|$)"),
            fixed(r"<[^>]*>?"),
        ]
    });
    words_of(html, &*HIDDEN)
}

/// All the words of a page on the web, its title too (`pageText` in server/wait-probes.ts).
pub fn page_text(html: &str) -> String {
    static HIDDEN: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            fixed(r"<!--[\s\S]*?(?:-->|$)"),
            fixed(r"<(script|style)\b[\s\S]*?(?:<\/\1[^>]*>|$)"),
            fixed(r"<[a-z!?/][^>]*>"),
        ]
    });
    words_of(html, &*HIDDEN)
}

/// `htmlFallbackText`.
fn told(title: &str, html: &str, given: Option<&str>) -> String {
    if let Some(given) = given {
        return clip(given, FALLBACK);
    }
    let said = clip(&visible(html), EXCERPT);
    let said = if said.is_empty() {
        said
    } else {
        format!("\n{said}")
    };
    clip(&format!("[App] {title}{said}"), FALLBACK)
}

/// Nothing of the page's own comes before the policy (`stripDocumentPreamble`).
fn stripped(html: &str) -> &str {
    let mut rest = html;
    loop {
        let before = rest.len();
        rest = rest.trim_start_matches(is_js_space);
        let end = if let Some(comment) = rest.strip_prefix("<!--") {
            Some(comment.find("-->").map(|at| at + 7))
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            Some(rest.find('>').map(|at| at + 1))
        } else {
            None
        };
        rest = match end {
            Some(Some(end)) => &rest[end..],
            Some(None) => "",
            None => rest,
        };
        if rest.len() == before {
            return rest;
        }
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn frame(name: &str) -> &'static str {
    FRAME[name].as_str().expect("the file has it")
}

/// What the conversation says of a page's frame, and where a folder page's files are.
struct Shown<'a> {
    message: &'a str,
    rev: u64,
    title: &'a str,
    room: bool,
    files: Option<&'a str>,
}

/// `botHtmlDocument`.
fn document(stored: &Stored, shown: &Shown) -> Value {
    let jsx = stored.data["format"] == "jsx";
    let script = |text: &str| stringify(text).replace('<', "\\u003c");
    let html = if jsx {
        let part = |at: usize| FRAME["jsx"][at].as_str().expect("the file has four");
        let title = [escaped(shown.title), script(shown.title)];
        let source = script(&stored.html);
        [
            part(0),
            &title[0],
            part(1),
            &title[1],
            part(2),
            &source,
            part(3),
        ]
        .concat()
    } else {
        stored.html.clone()
    };
    let (csp, network) = match shown.files {
        Some(files) => (
            frame("folderCsp").replace("{files}", files),
            serde_json::from_str(&FRAME["folderNetwork"].to_string().replace("{files}", files))
                .expect("an address needs no escaping"),
        ),
        None => (frame("csp").to_owned(), FRAME["network"].clone()),
    };
    let base = shown
        .files
        .map(|files| format!("<base href=\"{}\">", escaped(files)));
    let helper = frame(if shown.room { "roomHelper" } else { "helper" });
    let policy = escaped(&csp);
    let srcdoc = [
        "<!DOCTYPE html><meta http-equiv=\"Content-Security-Policy\" content=\"",
        &policy,
        "\">",
        base.as_deref().unwrap_or_default(),
        helper,
        stripped(&html),
    ]
    .concat();
    let mut can = json!({
        "serverTools": false, "serverResources": false, "message": !shown.room, "openLinks": true, "modelContext": !shown.room,
    });
    if !shown.room {
        let uses = stored.data["uses"].as_array().into_iter().flatten();
        for one in uses.filter_map(Value::as_str) {
            can[one] = true.into();
        }
        if stored.data["connectors"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
        {
            can["connectors"] = stored.data["connectors"].clone();
        }
    }
    let mut document = json!({
        "v": 1, "messageId": shown.message, "rev": shown.rev, "srcdoc": srcdoc, "csp": csp, "network": network, "can": can,
    });
    if shown.room {
        document["room"] = true.into();
    }
    document
}

/// The page a message shows, or `None` for any other message.
pub fn app_of(message: &Value) -> Option<&Value> {
    Some(&message["app"]).filter(|app| message["kind"] == "app" && app.is_object())
}

/// What a version of a page is kept as.
fn version(app: &Value, rev: Option<u64>) -> Option<(&str, u64)> {
    let current = app["rev"].as_u64().unwrap_or(0);
    let rev = rev.unwrap_or(current);
    let doc = if rev == current {
        &app["doc"]
    } else {
        let earlier = app["history"].as_array()?;
        let back = usize::try_from(current.checked_sub(rev)?).ok()?;
        &earlier[earlier.len().checked_sub(back)?]
    };
    Some((doc.as_str().filter(|doc| !doc.is_empty())?, rev))
}

/// `appContextText`.
fn context_text(content: &Value, structured: &Value) -> String {
    let blocks = content.as_array().into_iter().flatten();
    let texts = blocks.filter(|block| block["type"] == "text");
    let texts: Vec<&str> = texts.filter_map(|block| block["text"].as_str()).collect();
    let said = trimmed(&texts.join("\n")).to_owned();
    let structured = match structured {
        Value::Object(_) => stringify(structured),
        _ => String::new(),
    };
    let parts = [said, structured];
    let parts: Vec<&str> = parts
        .iter()
        .map(|part| &**part)
        .filter(|part| !part.is_empty())
        .collect();
    clip(&parts.join("\n"), CONTEXT)
}

/// The files of one version of one page, as its frame asks for them.
struct Token {
    thread: String,
    message: String,
    doc: String,
    used: f64,
}

/// When something was done, and the send it was for.
type Times = Vec<(f64, Option<String>)>;

#[derive(Default)]
pub struct Apps {
    tokens: Mutex<HashMap<String, Token>>,
    /// When each page last did what it may do only so often.
    done: Mutex<HashMap<String, Times>>,
}

impl Apps {
    /// False once `key` did it `most` times in the time before now. The same send counts once.
    pub fn may(&self, key: String, most: usize, within: f64, send: Option<&str>) -> bool {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now();
        done.retain(|_, times| times.iter().any(|(time, _)| at - time < HOUR));
        let times = done.entry(key).or_default();
        times.retain(|(time, _)| at - time < within);
        if send.is_some() && times.iter().any(|(_, known)| known.as_deref() == send) {
            return true;
        }
        let may = times.len() < most;
        if may {
            times.push((at, send.map(str::to_owned)));
        }
        may
    }

    fn folder(&self, thread: &str, message: &str, doc: &str) -> String {
        let mut tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now();
        tokens.retain(|_, token| at - token.used < DAY);
        let same =
            |token: &Token| token.thread == thread && token.message == message && token.doc == doc;
        let known = tokens.iter_mut().find(|(_, token)| same(token));
        let name = match known {
            Some((name, token)) => {
                token.used = at;
                name.clone()
            }
            None => {
                let oldest = tokens.iter().min_by(|a, b| a.1.used.total_cmp(&b.1.used));
                let oldest = oldest.map(|(name, _)| name.clone());
                if let Some(oldest) = oldest.filter(|_| tokens.len() >= TOKENS) {
                    tokens.remove(&oldest);
                }
                let name = format!("{}{}", uuid(), uuid()).replace('-', "");
                let token = Token {
                    thread: thread.into(),
                    message: message.into(),
                    doc: doc.into(),
                    used: at,
                };
                tokens.insert(name.clone(), token);
                name
            }
        };
        format!("{FILES}{name}/")
    }
}

/// `decodeURIComponent` of each part, and no part that leaves the folder.
fn inside(path: &str) -> Option<String> {
    if path.is_empty() {
        return Some("index.html".into());
    }
    let parts = path.split('/').map(|part| {
        let mut bytes = Vec::new();
        let mut rest = part.bytes();
        while let Some(byte) = rest.next() {
            if byte == b'%' {
                let hex = [rest.next()?, rest.next()?];
                bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
            } else {
                bytes.push(byte);
            }
        }
        let part = String::from_utf8(bytes).ok()?;
        let plain = !["", ".", ".."].contains(&&*part) && !part.contains(['\\', '\0', '/']);
        plain.then_some(part)
    });
    parts
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

/// The bytes a Range header asks for of a file this long.
fn range(header: &str, size: usize) -> Option<(usize, usize)> {
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(start) || !digits(end) {
        return None;
    }
    let last = size.checked_sub(1)?;
    let (start, end) = match (start, end) {
        ("", end) => (size.saturating_sub(end.parse().ok()?), last),
        (start, "") => (start.parse().ok()?, last),
        (start, end) => (start.parse().ok()?, end.parse::<usize>().ok()?.min(last)),
    };
    (start < size && end >= start).then_some((start, end))
}

fn answer(status: StatusCode, kind: &'static str, bytes: Vec<u8>) -> Reply {
    let mut reply = Response::new(Full::new(Bytes::from(bytes)).boxed());
    *reply.status_mut() = status;
    let headers = reply.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    for (name, value) in [
        ("access-control-allow-origin", "*"),
        (
            "access-control-expose-headers",
            "Content-Length, Content-Range, Accept-Ranges",
        ),
        ("cross-origin-resource-policy", "cross-origin"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "private, no-store"),
        (
            "content-security-policy",
            "sandbox allow-scripts; default-src 'none'",
        ),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    reply
}

fn rpc_error(status: StatusCode, code: i64, why: &str) -> Reply {
    reply::json(
        status,
        &json!({ "error": { "code": code, "message": why } }),
    )
}

impl Server {
    pub(crate) fn show_html(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let failed = |error: Error| format!("the page was not shown: {error}");
        let show = Show::read(asked)?;
        let held = Held::read(&self.data)?;
        let mut about = Map::new();
        let (mut files, mut left_out) = (Vec::new(), None);
        let given = match show.page {
            Page::Html(html) => html,
            Page::Jsx(jsx) => {
                about.insert("format".into(), "jsx".into());
                jsx
            }
            Page::Folder(path) => {
                let read = page_folder::read(&path, &self.own_folders(asker));
                let read = read.map_err(|why| format!("path: {why}"))?;
                if read.index.len() > INDEX {
                    return Err(format!(
                        "path: index.html is {} bytes, over the {INDEX}-byte limit for a page's index.html. Keep the data out of it: save it in files beside index.html and fetch them from the page by relative path.",
                        read.index.len()
                    ));
                }
                about.insert("folder".into(), read.source.to_string_lossy().into());
                left_out = page_folder::left_out(&read.skipped);
                files = read.files;
                String::from_utf8_lossy(&read.index).into_owned()
            }
        };
        let html = held.redact(&given);

        let _alone = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        let before = match &show.app {
            None => None,
            Some(id) => {
                let shown = self.row_of(&asker.thread, id).map_err(failed)?;
                let other = |one: &Value| {
                    one["from"]["botId"]
                        .as_str()
                        .is_some_and(|by| by != asker.bot)
                };
                let shown = shown.filter(|one| app_of(one).is_some() && !other(one));
                let shown = shown.ok_or(NO_SUCH)?;
                if shown["app"]["source"] != "html" {
                    return Err("That app came from an MCP server, not from show_html; it cannot be replaced. Show a new page instead.".into());
                }
                Some(shown)
            }
        };
        let earlier = before.as_ref().map(|shown| &shown["app"]);
        let title = show
            .title
            .or_else(|| earlier?["title"].as_str().map(str::to_owned));
        let title = title.unwrap_or_else(|| "Page".into());
        let clean = one_line(&held.redact(&title));
        let clean = match cut_at(&clean, TITLE) {
            "" => "Page".to_owned(),
            clean => clean.to_owned(),
        };
        let masked = html != given || clean != title;
        match show.state {
            Some(true) => drop(about.insert("uses".into(), json!(["state"]))),
            Some(false) => {}
            None => {
                let kept = earlier.and_then(|app| app["doc"].as_str());
                let kept = kept.and_then(|doc| app_docs::read(&self.data, doc));
                for name in ["uses", "connectors"] {
                    let had = kept.as_ref().map(|kept| &kept.data[name]);
                    if let Some(had) =
                        had.filter(|had| had.as_array().is_some_and(|had| !had.is_empty()))
                    {
                        about.insert(name.into(), had.clone());
                    }
                }
            }
        }
        let jsx = about.contains_key("format");
        let size = html.len() + files.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        let doc = app_docs::put(&self.data, &html, about, &files)
            .map_err(|error| format!("the page was not kept: {error}"))?;
        if let Some((app, id)) = earlier.zip(show.app.as_deref()) {
            let framed = show
                .frameless
                .is_none_or(|frameless| app["border"] == !frameless);
            if framed
                && doc.is_some()
                && app["doc"].as_str() == doc.as_deref()
                && app["title"] == *clean
            {
                return Ok(format!("Updated app {id}."));
            }
        }
        let read = if jsx { "" } else { &*html };
        let text = held.redact(&told(&clean, read, show.fallback.as_deref()));

        let mut app = match earlier {
            None => {
                json!({ "v": 1, "source": "html", "border": true, "network": FRAME["network"] })
            }
            Some(app) => app.clone(),
        };
        let members = app.as_object_mut().expect("a page is an object");
        // The page loads anew: what the old one said of itself no longer holds.
        for gone in ["context", "blocked", "format", "live", "liveHeld"] {
            members.shift_remove(gone);
        }
        members.insert("title".into(), clean.into());
        members.insert("bytes".into(), size.into());
        if jsx {
            members.insert("format".into(), "jsx".into());
        }
        if let Some(height) = show.height {
            members.insert("height".into(), height.into());
        }
        if let Some(frameless) = show.frameless {
            members.insert("border".into(), (!frameless).into());
        }
        let rev = earlier.map_or(0, |app| app["rev"].as_u64().unwrap_or(0) + 1);
        members.insert("rev".into(), rev.into());
        if let Some(old) = members
            .get("doc")
            .and_then(Value::as_str)
            .filter(|doc| !doc.is_empty())
        {
            let old = Value::from(old);
            let kept = members.get("history").and_then(Value::as_array);
            let mut kept: Vec<Value> = kept.cloned().unwrap_or_default();
            kept.push(old);
            let extra = kept.len().saturating_sub(VERSIONS - 1);
            members.insert("history".into(), kept.split_off(extra).into());
        }
        if doc.is_none() {
            members.insert("blocked".into(), "too-large".into());
        }
        members.insert("doc".into(), doc.unwrap_or_default().into());

        let mut said = match &show.app {
            None => {
                let mut message = row("bot", "app", None);
                let id = message["id"].as_str().expect("a row has an id").to_owned();
                message.insert("text".into(), text.into());
                message.insert("app".into(), app);
                self.tell_line(&asker.thread, message, None)
                    .map_err(failed)?;
                format!(
                    "Shown as app {id}. To change it, call show_html again with app_id \"{id}\"."
                )
            }
            Some(id) => {
                let members = [("text", text.into()), ("app", app)];
                self.mark(&asker.thread, id, &members).map_err(failed)?;
                format!("Updated app {id}.")
            }
        };
        if let Some(left_out) = left_out {
            said = format!("{said} {left_out}");
        }
        if masked {
            said.push_str(" Something in it read as a secret and was masked before it was stored. Never put secrets in a page or a widget.");
        }
        Ok(said)
    }

    /// The folders a bot shows pages and sends files from.
    pub(crate) fn own_folders(&self, asker: &Asker) -> [PathBuf; 3] {
        [
            PathBuf::from(&asker.cwd),
            self.data.join("workspaces").join(&asker.bot),
            self.data.join("task-workspaces").join(&asker.bot),
        ]
    }

    fn shown_page(&self, thread: &str, message: &str) -> Result<Value, Refused> {
        if !self.roster().has_thread(thread) {
            return Err(missing("no such conversation"));
        }
        let shown = self.row_of(thread, message)?;
        let shown = shown.filter(|shown| app_of(shown).is_some());
        let shown = shown.ok_or(missing("no app on that message"))?;
        if shown["app"]["source"] != "html" {
            let why = "a page from an MCP server is not ported to omb-server";
            return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
        }
        Ok(shown)
    }

    /// What a client mounts a page's frame from. `origin` is where that client reaches this server.
    pub(crate) fn app_document(
        &self,
        (thread, message): (&str, &str),
        rev: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Reply, Refused> {
        let shown = self.shown_page(thread, message)?;
        let (stored, doc, rev) = self.version_of(&shown, rev)?;
        let origin = origin.filter(|origin| {
            let url = Url::parse(origin).ok();
            url.is_some_and(|url| {
                ["http", "https"].contains(&url.scheme())
                    && url.origin().ascii_serialization() == *origin
            })
        });
        let origin =
            origin.map_or_else(|| format!("http://127.0.0.1:{}", self.port), str::to_owned);
        let folder = stored.data["folder"].is_string();
        let files = folder.then(|| origin + &self.apps.folder(thread, message, &doc));
        let document = document(
            &stored,
            &Shown {
                message,
                rev,
                title: shown["app"]["title"].as_str().unwrap_or("Page"),
                room: self
                    .roster()
                    .rooms
                    .iter()
                    .any(|room| room.thread() == thread),
                files: files.as_deref(),
            },
        );
        Ok(reply::json(StatusCode::OK, &document))
    }

    fn version_of(
        &self,
        shown: &Value,
        rev: Option<&str>,
    ) -> Result<(Stored, String, u64), Refused> {
        let rev = match rev {
            None => None,
            Some(rev) => match rev.parse().ok().filter(|_| rev.len() <= 6) {
                Some(rev) => Some(rev),
                None => {
                    return Err(Refused::Asked(
                        StatusCode::BAD_REQUEST,
                        "rev must be a version number".into(),
                    ));
                }
            },
        };
        let found = version(&shown["app"], rev);
        let stored = found.and_then(|(doc, _)| app_docs::read(&self.data, doc));
        let stored = stored.filter(|stored| stored.source == "html");
        match (stored, found) {
            (Some(stored), Some((doc, rev))) => Ok((stored, doc.to_owned(), rev)),
            _ if rev.is_some() => Err(missing("That version of the page is no longer kept.")),
            _ => Err(missing("This app's page is not stored on this computer.")),
        }
    }

    /// One version of a page to save as a file.
    pub(crate) fn app_download(
        &self,
        thread: &str,
        message: &str,
        rev: Option<&str>,
    ) -> Result<Reply, Refused> {
        let shown = self.shown_page(thread, message)?;
        let (stored, _, _) = self.version_of(&shown, rev)?;
        let no = |status, why: &str| Err(Refused::Asked(status, why.into()));
        if stored.data["format"] == "jsx" {
            return no(
                StatusCode::NOT_IMPLEMENTED,
                "saving a React page as a file is not ported to omb-server",
            );
        }
        if stored.data["files"]
            .as_object()
            .is_some_and(|files| !files.is_empty())
        {
            return no(
                StatusCode::CONFLICT,
                "This page has files beside it, so it can't be saved as one file. Share it for a link instead.",
            );
        }
        let html = frame("published").to_owned() + stripped(&stored.html);
        let name = one_line(shown["app"]["title"].as_str().unwrap_or("page"));
        let mut sent = reply::private("application/octet-stream", html.into_bytes());
        let headers = sent.headers_mut();
        if let Some(named) = crate::attachments::disposition("attachment", &format!("{name}.html"))
        {
            headers.insert(CONTENT_DISPOSITION, named);
        }
        headers.insert(
            "content-security-policy",
            HeaderValue::from_static("sandbox"),
        );
        headers.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
        Ok(sent)
    }

    /// A folder page's files. The frame's requests carry no sign-in, so its token is all that lets them in.
    pub(crate) fn page_file(&self, method: &Method, path: &str, headers: &HeaderMap) -> Reply {
        const PLAIN: &str = "text/plain; charset=utf-8";
        if method == Method::OPTIONS {
            let mut reply = answer(StatusCode::NO_CONTENT, PLAIN, Vec::new());
            for (name, value) in [
                ("access-control-allow-methods", "GET, HEAD, OPTIONS"),
                ("access-control-allow-headers", "Range"),
                ("access-control-max-age", "600"),
            ] {
                reply
                    .headers_mut()
                    .insert(name, HeaderValue::from_static(value));
            }
            return reply;
        }
        if ![Method::GET, Method::HEAD].contains(method) {
            return answer(
                StatusCode::METHOD_NOT_ALLOWED,
                PLAIN,
                b"Read only.".to_vec(),
            );
        }
        let gone = || answer(StatusCode::NOT_FOUND, PLAIN, b"Not found.".to_vec());
        let Some((token, path)) = path
            .strip_prefix(FILES)
            .and_then(|rest| rest.split_once('/'))
        else {
            return gone();
        };
        let found = {
            let mut tokens = self
                .apps
                .tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let token = tokens
                .get_mut(token)
                .filter(|token| now() - token.used < DAY);
            token.map(|token| {
                token.used = now();
                (
                    token.thread.clone(),
                    token.message.clone(),
                    token.doc.clone(),
                )
            })
        };
        let Some((thread, message, doc)) = found else {
            return gone();
        };
        let shown = self.shown_page(&thread, &message).ok();
        let still = shown.is_some_and(|shown| {
            let app = &shown["app"];
            app["doc"] == *doc
                || app["history"]
                    .as_array()
                    .is_some_and(|old| old.contains(&doc.as_str().into()))
        });
        if !still {
            return gone();
        }
        let Some(path) = inside(path) else {
            return answer(
                StatusCode::BAD_REQUEST,
                PLAIN,
                b"Not a file of this page.".to_vec(),
            );
        };
        let bytes = match &*path {
            "index.html" => app_docs::read(&self.data, &doc).map(|stored| stored.html.into_bytes()),
            path => app_docs::file(&self.data, &doc, path),
        };
        let Some(bytes) = bytes else {
            return gone();
        };
        let kind = page_folder::served_as(&path).unwrap_or("application/octet-stream");
        let size = bytes.len();
        let mut reply = match headers.get(RANGE) {
            None => answer(StatusCode::OK, kind, bytes),
            Some(asked) => {
                let part = asked.to_str().ok().and_then(|asked| range(asked, size));
                let (mut reply, told) = match part {
                    Some((start, end)) => (
                        answer(
                            StatusCode::PARTIAL_CONTENT,
                            kind,
                            bytes[start..=end].to_vec(),
                        ),
                        format!("bytes {start}-{end}/{size}"),
                    ),
                    None => (
                        answer(StatusCode::RANGE_NOT_SATISFIABLE, kind, Vec::new()),
                        format!("bytes */{size}"),
                    ),
                };
                let told = told.parse().expect("digits fit a header");
                reply.headers_mut().insert(CONTENT_RANGE, told);
                reply
            }
        };
        reply
            .headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        reply
    }

    /// What a page asks for or says of itself, from its frame.
    pub(crate) fn app_asks(
        &self,
        bot: &str,
        message: &str,
        rpc: bool,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let no = |status, why: &str| Err(Refused::Asked(status, why.into()));
        let thread = body["threadId"].as_str().unwrap_or_default();
        if !is_id(thread) {
            return no(StatusCode::BAD_REQUEST, "threadId is required");
        }
        {
            let roster = self.roster();
            if roster.rooms.iter().any(|room| room.thread() == thread) {
                return no(
                    StatusCode::CONFLICT,
                    "In a room, pages, apps and widgets are view-only: they cannot send messages or tell a bot what anyone sees.",
                );
            }
            let own = roster.bot(bot).ok_or(missing("no such bot"))?;
            own.has(thread).ok_or(missing("no such conversation"))?;
        }
        let shown = self.row_of(thread, message)?;
        let other = |shown: &Value| shown["from"]["botId"].as_str().is_some_and(|by| by != bot);
        let shown = shown.filter(|shown| app_of(shown).is_some() && !other(shown));
        let shown = shown.ok_or(missing(NOT_HERE))?;
        let key = format!("{thread}:{message}");
        if !rpc {
            if !self.apps.may(format!("context:{key}"), 120, MINUTE, None) {
                return no(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many context updates from this app.",
                );
            }
            return self.set_context(thread, message, body);
        }
        if shown["app"]["source"] != "html" {
            let why = "a page from an MCP server is not ported to omb-server";
            return no(StatusCode::NOT_IMPLEMENTED, why);
        }
        let Some(method) = body["method"]
            .as_str()
            .and_then(|method| method.strip_prefix("mausbot/"))
        else {
            return no(StatusCode::NOT_FOUND, "That app has no server to call.");
        };
        if !self.apps.may(format!("rpc:{key}"), 60, MINUTE, None) {
            let why = "Too many calls from this page. Wait a moment.";
            return Ok(rpc_error(StatusCode::TOO_MANY_REQUESTS, REFUSED, why));
        }
        let doc = shown["app"]["doc"].as_str().unwrap_or_default();
        let stored = app_docs::read(&self.data, doc).map_or(Value::Null, |stored| stored.data);
        let declared = |one: &str| {
            stored["uses"]
                .as_array()
                .is_some_and(|uses| uses.contains(&one.into()))
        };
        Ok(match method {
            "state/get" | "state/set" | "state/keys" if !declared("state") => {
                let why = "This page did not declare \"state\": show it with uses: [\"state\"] to keep state.";
                rpc_error(StatusCode::CONFLICT, REFUSED, why)
            }
            "state/get" | "state/set" | "state/keys" => {
                self.app_state(thread, message, method, &body["params"])?
            }
            "data/query" => {
                let why = "This page cannot read data on this computer.";
                rpc_error(StatusCode::SERVICE_UNAVAILABLE, REFUSED, why)
            }
            _ => {
                let why = "This page cannot reach connected apps on this computer.";
                rpc_error(StatusCode::SERVICE_UNAVAILABLE, REFUSED, why)
            }
        })
    }

    fn app_state(
        &self,
        thread: &str,
        message: &str,
        method: &str,
        params: &Value,
    ) -> Result<Reply, Refused> {
        let _alone = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = |body: Value| Ok(reply::json(StatusCode::OK, &body));
        if method == "state/keys" {
            let kept = app_docs::state(&self.data, thread, message);
            return ok(json!({ "keys": kept.keys().collect::<Vec<_>>() }));
        }
        let key = params["key"].as_str().unwrap_or_default();
        if !(1..=app_docs::KEY).contains(&utf16_len(key)) {
            let why = "A state key is text of 1 to 200 characters.";
            return Ok(rpc_error(StatusCode::BAD_REQUEST, WRONG, why));
        }
        if method == "state/get" {
            let mut kept = app_docs::state(&self.data, thread, message);
            return ok(kept
                .shift_remove(key)
                .map_or(json!({}), |value| json!({ "value": value })));
        }
        match app_docs::set_state(&self.data, (thread, message), key, params.get("value")) {
            Ok(Ok(())) => ok(json!({})),
            Ok(Err(why)) => Ok(rpc_error(StatusCode::PAYLOAD_TOO_LARGE, REFUSED, &why)),
            Err(error) => Err(Refused::Failed(Error::File(error))),
        }
    }

    /// What the page says it shows now, for the bot to read with the owner's next message (`setAppContext`).
    fn set_context(&self, thread: &str, message: &str, body: &Value) -> Result<Reply, Refused> {
        let (content, structured) = (&body["content"], &body["structuredContent"]);
        if !(content.is_null() || content.is_array())
            || !(structured.is_null() || structured.is_object())
        {
            let why = "context takes {threadId, content?, structuredContent?}.";
            return Err(Refused::Asked(StatusCode::BAD_REQUEST, why.into()));
        }
        let held = Held::read(&self.data);
        let held = held.map_err(|why| Refused::Asked(StatusCode::INTERNAL_SERVER_ERROR, why))?;
        let text = held.redact(&context_text(content, structured));
        let _alone = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        let shown = self.row_of(thread, message)?.ok_or(missing(NOT_HERE))?;
        let mut app = shown["app"].clone();
        match (&*text, app.as_object_mut()) {
            (_, None) => return Err(missing(NOT_HERE)),
            ("", Some(app)) => drop(app.shift_remove("context")),
            (text, Some(app)) => {
                let context = json!({ "text": text, "at": now() as u64, "delivered": false });
                app.insert("context".into(), context);
            }
        }
        self.mark(thread, message, &[("app", app)])?;
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }

    /// What the pages of the conversation said of themselves has reached the bot.
    pub(crate) fn contexts_told(
        &self,
        thread: &str,
        told: &[(String, Value)],
    ) -> Result<(), Error> {
        let _alone = self.cards.lock().unwrap_or_else(PoisonError::into_inner);
        for (message, at) in told {
            let Some(shown) = self.row_of(thread, message)? else {
                continue;
            };
            let mut app = shown["app"].clone();
            if app["context"]["at"] == *at {
                app["context"]["delivered"] = true.into();
                self.mark(thread, message, &[("app", app)])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("apps.vectors.json")).expect("the vectors are JSON")
    }

    fn read(asked: &Value) -> Value {
        match Show::read(asked) {
            Err(why) => json!({ "ok": false, "error": why }),
            Ok(show) => {
                let (kind, page) = match show.page {
                    Page::Html(html) => ("html", html),
                    Page::Jsx(jsx) => ("jsx", jsx),
                    Page::Folder(path) => ("path", path),
                };
                let mut value = json!({ kind: page });
                for (name, given) in [
                    ("appId", show.app.map(Value::from)),
                    ("title", show.title.map(Value::from)),
                    ("frameless", show.frameless.map(Value::from)),
                    ("height", show.height.map(Value::from)),
                    ("fallbackText", show.fallback.map(Value::from)),
                    (
                        "uses",
                        show.state.filter(|on| *on).map(|_| json!(["state"])),
                    ),
                ] {
                    if let Some(given) = given {
                        value[name] = given;
                    }
                }
                json!({ "ok": true, "value": value })
            }
        }
    }

    #[test]
    fn a_page_is_read_and_told_as_the_node_server_does() {
        let cases = vectors();
        for case in cases["shown"]
            .as_array()
            .unwrap()
            .iter()
            .chain(cases["updated"].as_array().unwrap())
        {
            let mut expected = case["read"].clone();
            if let Some(Value::Object(value)) = expected.get_mut("value") {
                value.shift_remove("connectors");
                value.shift_remove("live");
            }
            assert_eq!(read(&case["input"]), expected, "{}", case["input"]);
        }
        for case in cases["htmls"].as_array().unwrap() {
            let html = case["html"].as_str().unwrap();
            assert_eq!(stripped(html), case["stripped"].as_str().unwrap(), "{html}");
            assert_eq!(
                told("T", html, None),
                case["told"].as_str().unwrap(),
                "{html}"
            );
        }
        for case in cases["contexts"].as_array().unwrap() {
            assert_eq!(
                context_text(&case["content"], &case["structured"]),
                case["text"].as_str().unwrap()
            );
        }
        for uses in [json!(["data"]), json!("gmail:X"), json!("["), json!(4)] {
            let asked = json!({ "title": "T", "html": "x", "uses": uses });
            assert!(
                Show::read(&asked).unwrap_err().starts_with("uses:"),
                "{uses}"
            );
        }
        let long = json!({ "title": "T", "html": "x".repeat(HTML + 1) });
        assert!(
            Show::read(&long)
                .unwrap_err()
                .contains("over the 262144-byte limit")
        );
    }

    #[test]
    fn a_frame_is_given_what_the_node_server_gives_it() {
        for case in vectors()["documents"].as_array().unwrap() {
            let input = &case["input"];
            let stored = Stored {
                html: input["html"].as_str().unwrap().into(),
                data: input.clone(),
                source: "html".into(),
            };
            let mut made = document(
                &stored,
                &Shown {
                    message: "m",
                    rev: 1,
                    title: input["title"].as_str().unwrap_or("Page"),
                    room: input["room"] == true,
                    files: input["files"].as_str(),
                },
            );
            let srcdoc = made
                .as_object_mut()
                .unwrap()
                .shift_remove("srcdoc")
                .unwrap();
            assert_eq!(made, case["made"], "{input}");
            assert_eq!(
                crate::engine::digest(srcdoc.as_str().unwrap()),
                case["srcdoc"].as_str().unwrap(),
                "{input}"
            );
        }
    }

    #[test]
    fn an_earlier_version_is_found_while_it_is_kept() {
        let app = json!({ "doc": "d5", "rev": 5, "history": ["d3", "d4"] });
        assert_eq!(version(&app, None), Some(("d5", 5)));
        assert_eq!(version(&app, Some(3)), Some(("d3", 3)));
        for gone in [2, 6] {
            assert_eq!(version(&app, Some(gone)), None);
        }
    }

    #[test]
    fn a_frame_asks_only_for_what_is_in_the_folder() {
        assert_eq!(inside("").as_deref(), Some("index.html"));
        assert_eq!(inside("d/a%20b.js").as_deref(), Some("d/a b.js"));
        for wrong in ["..", "a/../b", "a%2Fb", "%2e%2e/x", "a//b", "a%", "a\\b"] {
            assert_eq!(inside(wrong), None, "{wrong}");
        }
        assert_eq!(range("bytes=0-", 10), Some((0, 9)));
        assert_eq!(range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(range("bytes=2-99", 10), Some((2, 9)));
        for wrong in [
            "bytes=10-",
            "bytes=5-2",
            "bytes=-",
            "items=0-1",
            "bytes=0-1,3-4",
        ] {
            assert_eq!(range(wrong, 10), None, "{wrong}");
        }
    }

    #[test]
    fn a_page_does_something_only_so_often() {
        let apps = Apps::default();
        let may = |send| apps.may("k".into(), 2, HOUR, send);
        assert!(
            may(Some("a")) && may(Some("a")) && may(Some("b")) && !may(Some("c")) && may(Some("a"))
        );
    }
}
