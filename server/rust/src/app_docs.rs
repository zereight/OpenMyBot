//! What the pages of a conversation are kept in: each version by what it holds under app-docs/ (server/app-docs.ts),
//! and what a page keeps for itself under app-state/ (server/app-state.ts). A Node server reads and sweeps the same
//! files; this one only adds to them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use omb_gate::json::{stringify, utf16_len};
use serde_json::{Map, Value, json};

use crate::engine::{digest, private_dir, uuid};

const MOST: u64 = 512 * 1024 * 1024;
pub const KEY: usize = 200;
const STATE_VALUE: usize = 64 * 1024;
const STATE: usize = 256 * 1024;
const KEYS: usize = 200;

/// A page as it is stored, scrubbed of secrets.
pub struct Stored {
    pub html: String,
    pub data: Value,
    pub source: String,
}

fn is_digest(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn place(data: &Path, kind: &str, id: &str) -> PathBuf {
    let ending = match kind {
        "html" => "html",
        "file" => "bin",
        _ => "json",
    };
    data.join("app-docs")
        .join(kind)
        .join(format!("{id}.{ending}"))
}

fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    private_dir(path.parent().expect("a file is in a folder"))?;
    let draft = path.with_extension(format!("{}.tmp", uuid()));
    let mut options = OpenOptions::new();
    let mut file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)?;
    file.write_all(bytes)?;
    fs::rename(draft, path)
}

fn used(data: &Path) -> u64 {
    let folders = fs::read_dir(data.join("app-docs"))
        .into_iter()
        .flatten()
        .flatten();
    let files =
        folders.flat_map(|folder| fs::read_dir(folder.path()).into_iter().flatten().flatten());
    files
        .filter_map(|file| file.metadata().ok())
        .map(|about| about.len())
        .sum()
}

/// Keeps a page and answers what it is called; `None` where there is no room for it.
pub fn put(
    data: &Path,
    html: &str,
    mut about: Map<String, Value>,
    files: &[(String, Vec<u8>)],
) -> io::Result<Option<String>> {
    let mut blobs = vec![("html", digest(html), html.as_bytes().to_vec())];
    if !files.is_empty() {
        let mut named = Map::new();
        for (path, bytes) in files {
            let id = digest(bytes);
            named.insert(path.clone(), id.as_str().into());
            blobs.push(("file", id, bytes.clone()));
        }
        about.insert("files".into(), named.into());
    }
    let mut ids = json!({ "html": blobs[0].1, "data": null });
    if !about.is_empty() {
        let about = stringify(&about);
        let id = digest(&about);
        ids["data"] = id.as_str().into();
        blobs.push(("data", id, about.into_bytes()));
    }
    let doc = digest(stringify(&ids));
    let manifest = json!({ "v": 1, "source": "html", "html": ids["html"], "data": ids["data"] });
    blobs.push(("doc", doc.clone(), stringify(&manifest).into_bytes()));
    // One that is kept already is only made new again, so a sweep leaves it for the message about to name it.
    blobs.retain(|(kind, id, _)| {
        let kept = File::options().append(true).open(place(data, kind, id));
        kept.and_then(|file| file.set_modified(SystemTime::now()))
            .is_err()
    });
    let adding: u64 = blobs.iter().map(|(_, _, bytes)| bytes.len() as u64).sum();
    if adding > 0 && used(data) + adding > MOST {
        return Ok(None);
    }
    for (kind, id, bytes) in blobs {
        save(&place(data, kind, &id), &bytes)?;
    }
    Ok(Some(doc))
}

fn about(data: &Path, doc: &str) -> Option<(Value, Value)> {
    let read = |kind: &str, id: &str| {
        let text = is_digest(id).then(|| fs::read_to_string(place(data, kind, id)).ok())??;
        serde_json::from_str::<Value>(&text).ok()
    };
    let manifest = read("doc", doc).filter(|manifest| manifest["v"] == 1)?;
    let about = match manifest["data"].as_str() {
        Some(id) => read("data", id)?,
        None => Value::Null,
    };
    Some((manifest, about))
}

pub fn read(data: &Path, doc: &str) -> Option<Stored> {
    let (manifest, about) = about(data, doc)?;
    let html = manifest["html"].as_str().filter(|id| is_digest(id))?;
    Some(Stored {
        html: fs::read_to_string(place(data, "html", html)).ok()?,
        data: about,
        source: manifest["source"].as_str()?.to_owned(),
    })
}

/// A file beside a folder page's index.html, by its path in the folder.
pub fn file(data: &Path, doc: &str, path: &str) -> Option<Vec<u8>> {
    let (_, about) = about(data, doc)?;
    let id = about["files"]
        .get(path)?
        .as_str()
        .filter(|id| is_digest(id))?;
    fs::read(place(data, "file", id)).ok()
}

fn state_file(data: &Path, thread: &str, message: &str) -> PathBuf {
    data.join("app-state")
        .join(thread)
        .join(format!("{message}.json"))
}

/// What a page keeps for itself. The ids are those of a message the caller found.
pub fn state(data: &Path, thread: &str, message: &str) -> Map<String, Value> {
    let kept = fs::read_to_string(state_file(data, thread, message)).ok();
    let kept = kept.and_then(|kept| serde_json::from_str::<Value>(&kept).ok());
    let kept = kept.filter(|kept| kept["v"] == 1);
    match kept.map(|mut kept| kept["values"].take()) {
        Some(Value::Object(values)) => values,
        _ => Map::new(),
    }
}

/// `None` for the value takes the key away. The error is told to the page, and is not a failure of this computer.
pub fn set_state(
    data: &Path,
    (thread, message): (&str, &str),
    key: &str,
    value: Option<&Value>,
) -> io::Result<Result<(), String>> {
    debug_assert!((1..=KEY).contains(&utf16_len(key)));
    let mut values = state(data, thread, message);
    match value {
        None => {
            if values.shift_remove(key).is_none() {
                return Ok(Ok(()));
            }
        }
        Some(value) => {
            if stringify(value).len() > STATE_VALUE {
                let why = format!("A state value is at most {STATE_VALUE} bytes as JSON.");
                return Ok(Err(why));
            }
            if !values.contains_key(key) && values.len() >= KEYS {
                let why = format!("A page keeps at most {KEYS} keys; remove one first.");
                return Ok(Err(why));
            }
            values.insert(key.to_owned(), value.clone());
        }
    }
    let file = state_file(data, thread, message);
    if values.is_empty() {
        return match fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(Ok(())),
        };
    }
    let body = stringify(&json!({ "v": 1, "values": values }));
    if body.len() > STATE {
        let why = format!("A page keeps at most {STATE} bytes of state; remove something first.");
        return Ok(Err(why));
    }
    save(&file, body.as_bytes())?;
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let data = std::env::temp_dir().join(format!("omb-docs-{}", uuid()));
        fs::create_dir_all(&data).unwrap();
        data
    }

    #[test]
    fn a_page_is_called_what_the_node_server_calls_it() {
        let cases: Value = serde_json::from_str(include_str!("apps.vectors.json")).unwrap();
        let data = folder();
        let of = |about: Value| about.as_object().unwrap().clone();
        let files = [
            ("a.js".to_owned(), b"1".to_vec()),
            ("d/b.css".to_owned(), b"2".to_vec()),
        ];
        let made = [
            put(&data, "<p>x</p>", Map::new(), &[]),
            put(
                &data,
                "j",
                of(json!({ "format": "jsx", "uses": ["state"] })),
                &[],
            ),
            put(&data, "i", of(json!({ "folder": "/w/site" })), &files),
        ]
        .map(|made| made.unwrap().unwrap());
        assert_eq!(json!(made), cases["docs"]);
        assert_eq!(read(&data, &made[1]).unwrap().data["format"], "jsx");
        assert_eq!(file(&data, &made[2], "d/b.css").unwrap(), b"2");
        assert!(file(&data, &made[2], "../a.js").is_none() && read(&data, "../x").is_none());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_page_keeps_a_little_for_itself() {
        let data = folder();
        let at = ("t", "m");
        let set =
            |key: &str, value: Option<Value>| set_state(&data, at, key, value.as_ref()).unwrap();
        assert!(set("a", Some(json!([1, null]))).is_ok());
        assert_eq!(state(&data, "t", "m")["a"], json!([1, null]));
        assert!(set("b", Some("x".repeat(STATE_VALUE).into())).is_err());
        for key in 1..KEYS {
            assert!(set(&key.to_string(), Some(1.into())).is_ok());
        }
        assert!(set("one more", Some(1.into())).is_err() && set("a", Some(2.into())).is_ok());
        for key in state(&data, "t", "m").keys() {
            assert!(set(key, None).is_ok());
        }
        assert!(!state_file(&data, "t", "m").exists());
        fs::remove_dir_all(data).unwrap();
    }
}
