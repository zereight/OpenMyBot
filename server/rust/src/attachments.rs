//! Pictures and files in conversations: what the owner uploads, what a bot attaches, and what either is shown again
//! (server/attachments.ts, server/bot-attachment.ts and server/outside-file-guard.ts). Security: a stored file has a
//! name made here, never the sender's, so no request names a path; a type nothing here knows is kept as `.bin`, which
//! no page renders.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{CONTENT_DISPOSITION, CONTENT_TYPE, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use hyper::{Request, StatusCode};
use regress::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use url::form_urlencoded;

use crate::engine::uuid;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::routines::text;
use crate::teammates::Asker;
use crate::turns::row;

const IMAGE_MAX: usize = 10 * 1024 * 1024;
pub(crate) const FILE_MAX: usize = 100 * 1024 * 1024;
const SHOWN_MAX: usize = 8;
const SHOWN_BYTES: usize = 20 * 1024 * 1024;
const PER_TURN: usize = 10;
const IMAGES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
];
/// Types kept under their own extension, each extension's first being the one it is served as.
const FILES: [(&str, &str); 42] = [
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("audio/webm", "webm"),
    ("video/quicktime", "mov"),
    ("audio/opus", "opus"),
    ("audio/ogg", "ogg"),
    ("audio/mpeg", "mp3"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/aac", "aac"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/wave", "wav"),
    ("audio/flac", "flac"),
    ("audio/x-flac", "flac"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("text/csv", "csv"),
    ("text/tab-separated-values", "tsv"),
    ("application/json", "json"),
    ("application/pdf", "pdf"),
    ("application/rtf", "rtf"),
    ("text/rtf", "rtf"),
    ("application/msword", "doc"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    ("application/vnd.ms-excel", "xls"),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    ("application/vnd.ms-powerpoint", "ppt"),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("application/vnd.oasis.opendocument.presentation", "odp"),
    ("application/zip", "zip"),
    ("application/x-zip-compressed", "zip"),
    ("application/vnd.rar", "rar"),
    ("application/x-rar-compressed", "rar"),
    ("application/x-7z-compressed", "7z"),
    ("application/x-tar", "tar"),
    ("application/gzip", "gz"),
    ("application/x-compressed-tar", "tgz"),
    ("application/x-bzip2", "bz2"),
    ("application/x-xz", "xz"),
];
const CODE: [&str; 44] = [
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rs", "java", "kt", "swift", "c", "h",
    "cpp", "hpp", "cs", "rb", "php", "css", "scss", "sql", "sh", "bash", "zsh", "yaml", "yml",
    "toml", "ini", "xml", "lua", "r", "pl", "dart", "scala", "vue", "svelte", "diff", "patch",
    "log", "puml", "proto", "graphql", "conf",
];
const BIN: &str = "application/octet-stream";

type Stopped = (StatusCode, String);

/// A file a bot named, read.
pub struct Taken {
    pub name: String,
    pub mime: &'static str,
    pub picture: bool,
    extension: String,
    source: PathBuf,
    pub bytes: Vec<u8>,
}

fn no<T>(status: StatusCode, why: impl Into<String>) -> Result<T, Stopped> {
    Err((status, why.into()))
}

fn image(mime: &str) -> Option<&'static str> {
    IMAGES
        .iter()
        .find(|(known, _)| *known == mime)
        .map(|(_, extension)| *extension)
}

pub(crate) fn served_as(extension: &str) -> &'static str {
    let known = IMAGES.iter().chain(&FILES);
    let known = known.into_iter().find(|(_, one)| *one == extension);
    match known {
        Some((mime, _)) => mime,
        None if extension == "jpeg" => "image/jpeg",
        None => BIN,
    }
}

fn is_id(name: &str) -> bool {
    let shape = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = name.split('-').collect();
    parts.len() == 5
        && parts.iter().zip(shape).all(|(part, length)| {
            part.len() == length && part.chars().all(|c| c.is_ascii_hexdigit())
        })
}

/// A name to show, never one to store under (`sanitizeSharedFileName`).
fn shown_name(name: &str, extension: Option<&str>) -> Result<String, Stopped> {
    let name: String = name.nfkc().collect();
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) || name.len() > 1_024 {
        return no(
            StatusCode::BAD_REQUEST,
            "name must be a filename, not a path",
        );
    }
    let (stem, own) = match name.rfind('.').filter(|at| *at > 0) {
        Some(at) => (&name[..at], &name[at + 1..]),
        None => (name, ""),
    };
    let own = own.to_lowercase();
    let short = (1..=10).contains(&own.len()) && own.chars().all(|c| c.is_ascii_alphanumeric());
    let (stem, extension) = match extension {
        Some(extension) => (stem, extension.to_owned()),
        None if short => (stem, own),
        None => (name, String::new()),
    };
    let stem = stem.replace(|c: char| c.is_control() || "<>:\"|?*".contains(c), "_");
    let words: Vec<&str> = stem.trim_start_matches('.').split_whitespace().collect();
    let stem: String = words
        .join(" ")
        .trim_end_matches('.')
        .chars()
        .take(180)
        .collect();
    if stem.is_empty() {
        return no(
            StatusCode::BAD_REQUEST,
            "name must contain visible characters",
        );
    }
    Ok(match extension.is_empty() {
        true => stem,
        false => format!("{stem}.{extension}"),
    })
}

/// The header that names a file, to show in place (`inline`) or to save (`attachment`).
pub fn disposition(how: &str, name: &str) -> Option<HeaderValue> {
    let plain = name.replace(
        |c: char| !(' '..='~').contains(&c) || "\"\\".contains(c),
        "_",
    );
    let whole: String = form_urlencoded::byte_serialize(name.as_bytes()).collect();
    let whole = whole.replace('+', "%20");
    let shown = format!("{how}; filename=\"{plain}\"; filename*=UTF-8''{whole}");
    HeaderValue::from_str(&shown).ok()
}

/// Where a bot may not send a file from: a hidden folder, a browser's or the system's secrets, a key by its name.
fn holds_secrets(path: &Path) -> bool {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        let names = r"^(?:id_(?:rsa|ed25519|ecdsa|dsa)|credentials)|\.(?:pem|key|p12|pfx|p8|kdbx|kdb|ppk|jks|keystore|asc|gpg|env)$";
        Regex::with_flags(names, "i").expect("the pattern is fixed")
    });
    let mut parts = path.iter().map(|part| part.to_string_lossy());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let shown = path.to_string_lossy().to_lowercase();
    let stores = [
        "/library/keychains",
        "/library/cookies",
        "application support/google/chrome",
        "application support/chromium",
        "application support/bravesoftware",
        "application support/microsoft edge",
        "application support/firefox",
        "application support/arc",
        "application support/vivaldi",
        "application support/orion",
        "application support/zen",
    ];
    parts.any(|part| part.starts_with('.') && part.len() > 1)
        || SECRET.find(&name).is_some()
        || stores.iter().any(|store| shown.contains(store))
}

fn unescaped(said: &str) -> String {
    said.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The name of the file the owner sent from this path with these words.
fn sent_as(said: &str, path: &str) -> Option<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r#"^[\t ]*<attached-(?:image|file)[\t ]+path="([^"\r\n]*)"(?:[\t ]+name="([^"\r\n]*)")?[\t ]*/>[\t ]*$"#,
            "m",
        )
        .expect("the pattern is fixed")
    });
    let of = |range: std::ops::Range<usize>| unescaped(&said[range]);
    let sent = TAG
        .find_iter(said)
        .find(|sent| sent.group(1).map(of).as_deref() == Some(path))?;
    let own = || Path::new(path).file_name()?.to_str().map(str::to_owned);
    sent.group(2).map(of).or_else(own)
}

/// Whether the words link to this file: as a link's target, a tag's path or a bare one.
fn names(said: &str, href: &str) -> bool {
    let ends = |c: char| c.is_whitespace() || "()<>\"'`[]".contains(c);
    let said = unescaped(said);
    said.match_indices(href).any(|(at, _)| {
        let before = said[..at].chars().next_back();
        let after = said[at + href.len()..].trim_start_matches(['.', ',', ';', ':', '!', '?']);
        before.is_none_or(ends) && after.chars().next().is_none_or(ends)
    })
}

impl Server {
    fn store(&self) -> PathBuf {
        self.data.join("attachments")
    }

    /// Keeps the bytes under a name of their own. The same upload sent again is the same file.
    fn keep(&self, bytes: &[u8], extension: &str, id: Option<&str>) -> Result<PathBuf, Stopped> {
        let failed = |error: std::io::Error| {
            eprintln!("omb-server: an attachment was not kept: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the file could not be kept".to_owned(),
            )
        };
        let store = self.store();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store)
            .map_err(failed)?;
        let id = id.map_or_else(uuid, str::to_lowercase);
        let path = store.join(format!("{id}.{extension}"));
        if let Ok(kept) = fs::read(&path) {
            return match kept == bytes {
                true => Ok(path),
                false => no(
                    StatusCode::CONFLICT,
                    "uploadId was already used for different file bytes",
                ),
            };
        }
        let part = store.join(format!(".openmaus-upload-{id}-{}.partial", uuid()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)
            .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
            .and_then(|()| fs::rename(&part, &path));
        written
            .inspect_err(|_| drop(fs::remove_file(&part)))
            .map_err(failed)?;
        Ok(path)
    }

    /// The owner puts a picture or a file in a message.
    pub(crate) async fn upload(
        self: Arc<Self>,
        request: Request<Incoming>,
        name: Option<String>,
        id: Option<String>,
        picture: bool,
    ) -> Reply {
        let refuse = |(status, why): Stopped| reply::error(status, &why);
        if id.as_deref().is_some_and(|id| !is_id(id)) {
            return refuse((StatusCode::BAD_REQUEST, "uploadId must be a UUID".into()));
        }
        let mime = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|mime| mime.to_str().ok());
        let mime = mime
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let most = if picture { IMAGE_MAX } else { FILE_MAX };
        let sent = match Limited::new(request.into_body(), most).collect().await {
            Ok(sent) => sent.to_bytes(),
            Err(error) if error.is::<LengthLimitError>() => {
                let what = if picture { "image" } else { "file" };
                return refuse((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("{what} exceeds {most} bytes"),
                ));
            }
            Err(_) => return refuse((StatusCode::BAD_REQUEST, "the upload was cut short".into())),
        };
        let kept = tokio::task::spawn_blocking(move || {
            if sent.is_empty() {
                return no(StatusCode::BAD_REQUEST, "empty file");
            }
            if picture {
                let Some(extension) = image(&mime) else {
                    return no(
                        StatusCode::BAD_REQUEST,
                        "content-type must be an image type",
                    );
                };
                let path = self.keep(&sent, extension, id.as_deref())?;
                return Ok(json!({ "path": path, "mime": mime, "bytes": sent.len() }));
            }
            let known = FILES.iter().find(|(one, _)| *one == mime);
            let (mime, extension) = known.copied().unwrap_or((BIN, "bin"));
            let name = name.ok_or((StatusCode::BAD_REQUEST, "name is required".to_owned()))?;
            let name = shown_name(&name, known.map(|(_, extension)| *extension))?;
            let path = self.keep(&sent, extension, id.as_deref())?;
            Ok(json!({ "path": path, "name": name, "mime": mime, "bytes": sent.len() }))
        });
        match kept.await.expect("the task ends") {
            Ok(kept) => reply::json(StatusCode::CREATED, &kept),
            Err(stopped) => refuse(stopped),
        }
    }

    pub(crate) fn stored(&self, name: &str) -> Option<PathBuf> {
        let (id, extension) = name.split_once('.')?;
        let known = extension == "bin" || served_as(extension) != BIN;
        (is_id(id) && known).then(|| self.store().join(name))
    }

    pub(crate) fn attachment(&self, name: &str) -> Result<Reply, Refused> {
        let gone = || missing("no such attachment");
        let path = self.stored(name).ok_or(gone())?;
        let bytes = fs::read(&path).map_err(|_| gone())?;
        let extension = name.rsplit('.').next().unwrap_or_default();
        let mut shown = reply::private(served_as(extension), bytes);
        shown
            .headers_mut()
            .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        Ok(shown)
    }

    /// An upload the owner took out of the message before sending it.
    pub(crate) fn drop_attachment(&self, name: &str) -> Result<Reply, Refused> {
        let gone = || missing("no such attachment");
        let path = self
            .stored(name)
            .filter(|path| path.is_file())
            .ok_or(gone())?;
        let used = self.messages.snapshot(|database| {
            let query = "SELECT 1 FROM messages WHERE instr(json, ?) > 0 LIMIT 1";
            Ok(database.prepare_cached(query)?.exists([name])?)
        })?;
        let worn = self.roster().bots.iter().any(|bot| {
            bot.record()
                .is_ok_and(|bot| text(&bot, "avatarUrl").ends_with(name))
        });
        if used || worn {
            return Err(Refused::Asked(
                StatusCode::CONFLICT,
                "this file is already in a message".into(),
            ));
        }
        fs::remove_file(path).map_err(|_| gone())?;
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }

    /// The file a message shows or links to (server/routes/threads.ts). Security: only what this message itself names is
    /// opened: a stored attachment, or a file in the folders its bot works in; from anywhere else once the owner said
    /// so, and never one that holds secrets.
    pub(crate) fn message_file(
        &self,
        thread: &str,
        id: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        for (name, what) in [
            ("entry", "a file inside a linked folder"),
            ("imageRef", "a picture inside a linked file"),
        ] {
            if !matches!(body[name], Value::Null | Value::Bool(false)) {
                return Err(Refused::Asked(
                    StatusCode::NOT_IMPLEMENTED,
                    format!("{what} is not ported to omb-server"),
                ));
            }
        }
        let outside = body["allowOutsideWorkspace"] == true;
        let (path, name) = self.shared_file(thread, id, text(body, "path"), outside)?;
        self.send_file(&path, name.as_deref())
    }

    /// Where a file this message shares is, with the name it was sent under.
    pub(crate) fn shared_file(
        &self,
        thread: &str,
        id: &str,
        href: &str,
        outside: bool,
    ) -> Result<(PathBuf, Option<String>), Refused> {
        let message = self
            .messages
            .message(thread, id)?
            .ok_or(missing("no such message"))?;
        let message: Value =
            crate::stored::lossy(&message).map_err(crate::messages::Error::Json)?;
        let kept = || {
            let path = Path::new(href);
            let name = path.file_name()?.to_string_lossy();
            self.stored(&name).filter(|own| own.as_path() == path)
        };
        let mut files = message["attachments"].as_array().into_iter().flatten();
        if let Some(file) = files.find(|file| file["path"] == *href) {
            let path = kept().ok_or(missing("the linked file is unavailable"))?;
            return Ok((path, file["name"].as_str().map(str::to_owned)));
        }
        if message["role"] == "user"
            && let Some(name) = sent_as(text(&message, "text"), href)
        {
            let path = kept().ok_or(missing("the linked file is unavailable"))?;
            return Ok((path, Some(name)));
        }
        let says = message["kind"] == "text" && names(text(&message, "text"), href);
        if href.is_empty() || !says {
            return Err(Refused::Asked(
                StatusCode::FORBIDDEN,
                "that bot message does not link to this file".into(),
            ));
        }
        let path = match self.linked(thread, &message, href)? {
            Ok(path) => return Ok((path, None)),
            Err(path) => path,
        };
        let open =
            message["role"] == "bot" && !holds_secrets(&path) && !path.starts_with(&self.data);
        if open && outside {
            return Ok((path, None));
        }
        let why = json!({
            "error": "the linked file is outside this conversation's workspace",
            "code": "outside_workspace",
            "canOpenOutside": open,
        });
        Err(Refused::Told(StatusCode::FORBIDDEN, why))
    }

    /// The picture a message shows at that place in its text.
    pub(crate) fn message_picture(
        &self,
        thread: &str,
        id: &str,
        at: usize,
    ) -> Result<Reply, Refused> {
        let gone = || missing("the linked image is unavailable");
        let message = self
            .messages
            .message(thread, id)?
            .ok_or(missing("no such message"))?;
        let message: Value =
            crate::stored::lossy(&message).map_err(crate::messages::Error::Json)?;
        let said = text(&message, "text");
        let rest = &said[omb_gate::json::cut_at(said, at).len()..];
        let href = rest
            .split_once("](")
            .filter(|(alt, _)| alt.starts_with("![") && !alt.contains('\n'));
        let href = href
            .and_then(|(_, rest)| rest.split([')', '\n']).next())
            .ok_or(gone())?;
        let href = href.trim().trim_matches(['<', '>']);
        let path = self.linked(thread, &message, href)?.map_err(|_| {
            let why = json!({ "error": "the linked file is outside this conversation's workspace", "code": "outside_workspace" });
            Refused::Told(StatusCode::FORBIDDEN, why)
        })?;
        let extension = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if image(served_as(&extension)).is_none() {
            let why = "only images can be previewed here";
            return Err(Refused::Asked(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                why.into(),
            ));
        }
        let bytes = fs::read(&path).map_err(|_| gone())?;
        Ok(reply::private(served_as(&extension), bytes))
    }

    /// The real path of a link: `Ok` inside the folders of the bot that wrote it, `Err` elsewhere.
    fn linked(
        &self,
        thread: &str,
        message: &Value,
        href: &str,
    ) -> Result<Result<PathBuf, PathBuf>, Refused> {
        let gone = || missing("the linked file is unavailable");
        let roster = self.roster();
        let run = message["automation"]["executionThreadId"].as_str();
        let bot = roster
            .owner(thread)
            .map(|bot| bot.record())
            .transpose()?
            .ok_or(gone())?;
        let id = text(&bot, "id");
        let tasks = bot["tasks"].as_array().into_iter().flatten();
        let own =
            tasks.filter(|task| task["threadId"] == *thread || task["threadId"].as_str() == run);
        let mut folders: Vec<PathBuf> = own
            .filter_map(|task| task["cwd"].as_str())
            .map(PathBuf::from)
            .collect();
        folders.extend(bot["cwd"].as_str().map(PathBuf::from));
        for shared in ["workspaces", "task-workspaces"] {
            folders.push(self.data.join(shared).join(id));
        }
        let read = crate::webhooks::percent(href).unwrap_or_else(|| href.to_owned());
        let plain =
            [href, &read].map(|href| href.strip_prefix("file://").unwrap_or(href).to_owned());
        let folders: Vec<PathBuf> = folders
            .iter()
            .filter_map(|folder| folder.canonicalize().ok())
            .collect();
        for path in &plain {
            let places: Vec<PathBuf> = match Path::new(path).is_absolute() {
                true => vec![path.into()],
                false => folders.iter().map(|folder| folder.join(path)).collect(),
            };
            for place in places.iter().filter_map(|place| place.canonicalize().ok()) {
                if place.is_file() {
                    let inside = folders.iter().any(|folder| place.starts_with(folder));
                    return Ok(if inside { Ok(place) } else { Err(place) });
                }
            }
        }
        Err(gone())
    }

    fn send_file(&self, path: &Path, name: Option<&str>) -> Result<Reply, Refused> {
        let gone = || missing("the linked file is unavailable");
        let about = path.metadata().map_err(|_| gone())?;
        if about.len() as usize > FILE_MAX {
            let why = "the file is too large to open here";
            return Err(Refused::Asked(StatusCode::PAYLOAD_TOO_LARGE, why.into()));
        }
        let bytes = fs::read(path).map_err(|_| gone())?;
        let real = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let extension = real
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_lowercase())
            .unwrap_or_default();
        let kind = if CODE.contains(&&*extension) {
            "text/plain; charset=utf-8"
        } else {
            served_as(&extension)
        };
        let mut sent = reply::private(kind, bytes);
        let name = name.unwrap_or(&real);
        let headers = sent.headers_mut();
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        if let Some(shown) = disposition("attachment", name) {
            headers.insert(CONTENT_DISPOSITION, shown);
        }
        Ok(sent)
    }

    /// The pictures of a message as Pi takes them, and the message with each named as the file it is.
    pub(crate) fn pictures(&self, words: &str) -> Result<(String, Vec<Value>), Stopped> {
        static TAG: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"<attached-image[\t ]+path="([^"\r\n]*)"[^>\r\n]*>"#)
                .expect("the pattern is fixed")
        });
        let (mut said, mut from, mut shown, mut total) = (String::new(), 0, Vec::new(), 0);
        for found in TAG.find_iter(words) {
            let path = &words[found.group(1).expect("the pattern has one")];
            let path = unescaped(path);
            // Security: only a file this server stored, whatever path the words name.
            let name = Path::new(&path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let own = self.stored(&name).filter(|own| *own == Path::new(&path));
            let Some(bytes) = own.and_then(|own| fs::read(own).ok()) else {
                continue;
            };
            let mime = served_as(name.rsplit('.').next().unwrap_or_default());
            if image(mime).is_none() {
                continue;
            }
            total += bytes.len();
            if shown.len() == SHOWN_MAX {
                return no(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("Send no more than {SHOWN_MAX} images at a time"),
                );
            }
            if total > SHOWN_BYTES {
                return no(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Attached images exceed 20 MB total",
                );
            }
            shown
                .push(json!({ "type": "image", "data": STANDARD.encode(bytes), "mimeType": mime }));
            said.push_str(&words[from..found.start()]);
            said.push_str(&words[found.range()].replacen("<attached-image", "<attached-file", 1));
            from = found.end();
        }
        said.push_str(&words[from..]);
        Ok((said, shown))
    }

    /// Reads a file a bot names to show or to pass on, where it may send one from.
    pub(crate) fn take(&self, asker: &Asker, wanted: &str, name: &str) -> Result<Taken, String> {
        let local = wanted.strip_prefix("file://").unwrap_or(wanted);
        let local = match local.strip_prefix("~/") {
            Some(rest) => Path::new(&std::env::var_os("HOME").unwrap_or_default()).join(rest),
            None => Path::new(&asker.cwd).join(local),
        };
        let path = local.canonicalize().map_err(|_| {
            format!("No file at {wanted}. Finish writing it first, and give its whole path.")
        })?;
        if !path.is_file() {
            return Err(format!("{wanted} is not a file"));
        }
        let own = self.own_folders(asker);
        let own = own.iter().filter_map(|folder| folder.canonicalize().ok());
        let own = own.into_iter().any(|folder| path.starts_with(folder));
        let data = self
            .data
            .canonicalize()
            .unwrap_or_else(|_| self.data.clone());
        if !own && (holds_secrets(&path) || path.starts_with(data)) {
            return Err("That file is in a place that holds private data, so it is not sent. Copy what the person needs into your own folder first.".into());
        }
        let size = path
            .metadata()
            .map(|about| about.len() as usize)
            .unwrap_or(0);
        let real = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let extension = real
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_lowercase())
            .unwrap_or_default();
        let extension = if extension == "jpeg" {
            "jpg".into()
        } else {
            extension
        };
        let code = CODE.contains(&&*extension);
        let (mime, kept) = match served_as(&extension) {
            _ if code => ("text/plain; charset=utf-8", "txt"),
            BIN => {
                return Err(format!(
                    "{real} is not a supported attachment type. Supported: images, video, audio, pdf, Office and OpenDocument files, csv, tsv, txt, md, json, rtf, code files, and archives."
                ));
            }
            mime => (mime, &*extension),
        };
        let picture = image(mime).is_some();
        let most = if picture { IMAGE_MAX } else { FILE_MAX };
        if size > most {
            return Err(format!(
                "{} exceeds {most} bytes",
                if picture { "image" } else { "file" }
            ));
        }
        let bytes = fs::read(&path).map_err(|error| format!("{wanted} cannot be read: {error}"))?;
        let named = name.trim().rsplit(['/', '\\']).next().unwrap_or_default();
        let named = if named.is_empty() { &real } else { named };
        let shown =
            shown_name(named, if code { None } else { Some(kept) }).map_err(|(_, why)| why)?;
        Ok(Taken {
            name: shown,
            mime: mime.split(';').next().unwrap_or(mime),
            picture,
            extension: kept.to_owned(),
            source: path,
            bytes,
        })
    }

    pub(crate) fn keep_taken(&self, taken: &Taken) -> Result<PathBuf, String> {
        let kept = self.keep(&taken.bytes, &taken.extension, None);
        kept.map_err(|(_, why)| why)
    }

    /// A bot gives the owner a file (`attach_file`).
    pub(crate) fn attach_file(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let wanted = text(asked, "path").trim();
        if wanted.is_empty() {
            return Err("path is required".into());
        }
        let taken = self.take(asker, wanted, text(asked, "name"))?;
        if !self.turns.attaches(&asker.thread, PER_TURN) {
            return Err(format!(
                "You already attached {PER_TURN} files this turn. Put the rest in one document or archive summary instead."
            ));
        }
        let stored = self.keep_taken(&taken)?;
        let mut message = row("bot", "text", None);
        message.insert("text".into(), "".into());
        let kind = if taken.picture { "image" } else { "file" };
        message.insert(
            "attachments".into(),
            json!([{ "kind": kind, "path": stored, "mime": taken.mime, "name": taken.name, "source": taken.source }]),
        );
        message.insert("sentInTurn".into(), asker.turn.as_str().into());
        self.tell_line(&asker.thread, message, None)
            .map_err(|error| format!("the file was not shown: {error}"))?;
        let back = self
            .pass_back(asker, &taken, &stored)
            .unwrap_or_else(|error| {
                eprintln!("omb-server: a file did not go back with its work: {error}");
                false
            });
        Ok(format!(
            "Attached {} ({} bytes). It now appears in the chat with a preview.{}",
            taken.name,
            taken.bytes.len(),
            if back {
                " It also goes back with your result."
            } else {
                ""
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_shown_and_never_a_path() {
        let shown = |name, extension| shown_name(name, extension).ok();
        assert_eq!(
            shown("  보고서: 1.PDF", Some("pdf")).as_deref(),
            Some("보고서_ 1.pdf")
        );
        assert_eq!(shown("main.rs", None).as_deref(), Some("main.rs"));
        assert_eq!(shown("a/b.txt", Some("txt")), None);
        assert_eq!(shown("...", None), None);
        assert!(is_id("0f1e2d3c-aaaa-4bbb-8ccc-123456789abc") && !is_id("../../etc/passwd"));
    }

    #[test]
    fn a_message_opens_only_what_it_names() {
        let said = "See [the plan](/w/plan.md) and `/w/b c.txt`, not /w/secret.md.bak";
        assert!(names(said, "/w/plan.md") && names(said, "/w/b c.txt"));
        assert!(!names(said, "/w/secret.md") && !names(said, "/w") && !names(said, "/etc/hosts"));
    }

    #[test]
    fn a_file_the_owner_sent_is_known_by_its_tag_alone() {
        let said = "Look\n<attached-file path=\"/d/a&amp;b.mov\" name=\"화면.mov\" />\n<attached-image path=\"/d/c.png\" />\nand /d/e.mov";
        assert_eq!(sent_as(said, "/d/a&b.mov").as_deref(), Some("화면.mov"));
        assert_eq!(sent_as(said, "/d/c.png").as_deref(), Some("c.png"));
        assert_eq!(sent_as(said, "/d/e.mov"), None);
        let quoted = "see `<attached-file path=\"/d/a.mov\" />` here";
        assert_eq!(sent_as(quoted, "/d/a.mov"), None);
    }

    #[test]
    fn keys_and_hidden_folders_are_not_sent() {
        for path in [
            "/Users/a/.ssh/config",
            "/Users/a/x/id_rsa.pub",
            "/tmp/.env",
            "/tmp/server.pem",
            "/Users/a/Library/Keychains/login.db",
            "/Users/a/Library/Application Support/Google/Chrome/Default/Cookies",
        ] {
            assert!(holds_secrets(Path::new(path)), "{path}");
        }
        assert!(!holds_secrets(Path::new("/Users/a/Documents/key notes.md")));
    }
}
