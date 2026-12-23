//! The app's own page and its files, as server/static-files.ts serves them. Public: they hold no secret, and the sign-in
//! page must load before anyone is signed in.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HeaderMap,
    IF_NONE_MATCH, REFERRER_POLICY, X_FRAME_OPTIONS,
};
use hyper::{Response, StatusCode};

use crate::reply::Reply;

const HTML: &str = "text/html";

pub struct Pages(pub PathBuf);

fn content_type(file: &Path) -> &'static str {
    match file.extension().and_then(|extension| extension.to_str()) {
        Some("html") => HTML,
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("txt") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

impl Pages {
    /// `path` as the request's URL spells it: a percent sign in it is part of a file's name.
    pub fn answer(&self, path: &str, asked: &HeaderMap) -> io::Result<Reply> {
        let named = match path {
            "/" => "/index.html".to_owned(),
            "/rail" | "/point" => format!("{path}.html"),
            _ => path.replace("..", ""),
        };
        let inside = Path::new(named.trim_start_matches('/'));
        let plain = |part| matches!(part, Component::Normal(_) | Component::CurDir);
        if inside.components().all(plain) {
            let file = self.0.join(inside);
            let cache = if content_type(&file) == HTML {
                Some("no-cache")
            } else if named.starts_with("/assets/") {
                Some("public, max-age=31536000, immutable")
            } else {
                None
            };
            match send(&file, cache, asked) {
                Err(error) if absent(&error) => {}
                sent => return sent,
            }
        }
        send(&self.0.join("index.html"), Some("no-cache"), asked)
    }
}

fn absent(error: &io::Error) -> bool {
    use io::ErrorKind::{InvalidFilename, IsADirectory, NotADirectory, NotFound};
    matches!(
        error.kind(),
        NotFound | NotADirectory | IsADirectory | InvalidFilename
    )
}

fn send(file: &Path, cache: Option<&'static str>, asked: &HeaderMap) -> io::Result<Reply> {
    let about = fs::metadata(file)?;
    if !about.is_file() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let changed = about
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let tag = format!("W/\"{:x}-{:x}\"", about.len(), changed.as_millis());
    let kept = asked
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.trim() == "*" || value.split(',').any(|part| part.trim() == tag));
    let kind = content_type(file);
    let mut reply = Response::builder()
        .status(if kept {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        })
        .header(CONTENT_TYPE, kind)
        .header(ETAG, tag);
    if kind == HTML {
        reply = reply
            .header(CONTENT_SECURITY_POLICY, "frame-ancestors 'none'")
            .header(X_FRAME_OPTIONS, "DENY")
            .header(REFERRER_POLICY, "no-referrer");
    }
    if let Some(cache) = cache {
        reply = reply.header(CACHE_CONTROL, cache);
    }
    let body = if kept {
        Bytes::new()
    } else {
        let data = Bytes::from(fs::read(file)?);
        reply = reply.header(CONTENT_LENGTH, data.len());
        data
    };
    Ok(reply
        .body(Full::new(body).boxed())
        .expect("the headers are fixed text and hex"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(path: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("omb-pages-{}-{}", std::process::id(), path.len()));
        let pages = dir.join("ui");
        fs::create_dir_all(pages.join("assets")).unwrap();
        fs::write(dir.join("secret"), "secret").unwrap();
        fs::write(pages.join("index.html"), "app").unwrap();
        fs::write(pages.join("rail.html"), "rail").unwrap();
        fs::write(pages.join("assets/a.js"), "js").unwrap();
        let reply = Pages(pages).answer(path, &HeaderMap::new()).unwrap();
        fs::remove_dir_all(dir).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let bytes = runtime
            .block_on(reply.into_body().collect())
            .unwrap()
            .to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn a_path_never_leaves_the_folder_and_an_unknown_one_is_the_app() {
        assert_eq!(body("/assets/a.js"), "js");
        assert_eq!(body("/rail"), "rail");
        for path in [
            "/",
            "/settings",
            "/assets",
            "/../secret",
            "/....//secret",
            "/.../secret",
            "//etc/hosts",
            "/%2e%2e/secret",
        ] {
            assert_eq!(body(path), "app", "{path}");
        }
    }
}
