use std::{fs, io, path::Path};

use rusty_leveldb::{DB, LdbIterator, Options};
use serde_json::{Map, Value, json};

/// Where the desktop app serves its page, and so whose settings its Chromium kept.
const DESKTOP_PAGE: &str = "http://127.0.0.1:8799";
const BROUGHT: &str = "rust-shell-page-settings.json";
const NOT_BROUGHT: [&str; 3] = ["ph_", "__ph_", "omb-analytics-"];

/// What the desktop app's page kept in its own storage (the sidebar's order, sizes, unsent drafts), for this shell's
/// page to start from: WebKit keeps a storage of its own, empty at first. None once it was brought over, or when there
/// is nothing to bring. The desktop app's files are read from a copy and never written.
pub fn to_bring(user_data: &Path) -> Option<Value> {
    if user_data.join(BROUGHT).exists() {
        return None;
    }
    let copy = std::env::temp_dir().join(format!("omb-page-settings-{}", std::process::id()));
    let found = copied(&user_data.join("Local Storage/leveldb"), &copy)
        .map_err(|error| error.to_string())
        .and_then(|()| read(&copy).map_err(|error| error.to_string()));
    let _ = fs::remove_dir_all(&copy);
    match found {
        Ok(found) if !found.is_empty() => Some(Value::Object(found)),
        Ok(_) => None,
        Err(why) => {
            eprintln!("omb-shell: the desktop app's page settings were not read: {why}");
            None
        }
    }
}

pub fn brought(user_data: &Path) -> io::Result<()> {
    fs::write(user_data.join(BROUGHT), json!({ "v": 1 }).to_string())
}

fn copied(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if !from.is_dir() {
        return fs::create_dir_all(to);
    }
    fs::DirBuilder::new().mode(0o700).create(to)?;
    for file in fs::read_dir(from)?.flatten() {
        if file.file_name() != "LOCK" && file.file_type()?.is_file() {
            fs::copy(file.path(), to.join(file.file_name()))?;
        }
    }
    Ok(())
}

fn read(store: &Path) -> Result<Map<String, Value>, rusty_leveldb::Status> {
    let mut found = Map::new();
    if !store.join("CURRENT").exists() {
        return Ok(found);
    }
    let options = Options {
        create_if_missing: false,
        ..Options::default()
    };
    let mut store = DB::open(store, options)?;
    let page = format!("_{DESKTOP_PAGE}\0");
    let mut entries = store.new_iter()?;
    while let Some((key, value)) = entries.next() {
        let Some(name) = key.strip_prefix(page.as_bytes()).and_then(text) else {
            continue;
        };
        if NOT_BROUGHT.iter().any(|kind| name.starts_with(kind)) {
            continue;
        }
        if let Some(value) = text(&value) {
            found.insert(name, json!(value));
        }
    }
    Ok(found)
}

/// Chromium's stored strings: a first byte of 0 is UTF-16, of 1 Latin-1.
fn text(stored: &[u8]) -> Option<String> {
    match stored.split_first()? {
        (0, wide) if wide.len() % 2 == 0 => {
            let units: Vec<u16> = wide
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16(&units).ok()
        }
        (1, narrow) => Some(narrow.iter().map(|byte| char::from(*byte)).collect()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rusty_leveldb::{DB, Options};
    use serde_json::json;

    use super::{brought, to_bring};

    fn wide(text: &str) -> Vec<u8> {
        std::iter::once(0)
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    }

    #[test]
    fn brings_the_desktop_pages_settings_once_and_leaves_the_rest() {
        let folder = std::env::temp_dir().join(format!("omb-shell-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(to_bring(&folder), None);
        let store = folder.join("Local Storage/leveldb");
        std::fs::create_dir_all(&store).unwrap();
        assert_eq!(to_bring(&folder), None);

        let mut kept = DB::open(&store, Options::default()).unwrap();
        let page = |origin: &str, name: &str| {
            let mut key = format!("_{origin}\0\u{1}{name}").into_bytes();
            key.shrink_to_fit();
            key
        };
        let here = "http://127.0.0.1:8799";
        for (key, value) in [
            (page(here, "sidebarWidth"), b"\x01280".to_vec()),
            (
                page(here, "omb-drafts"),
                wide("{\"a\":\"\u{d55c}\u{ae00}\"}"),
            ),
            (page(here, "omb-analytics-opt-out"), b"\x011".to_vec()),
            (page(here, "ph_phc_x_posthog"), b"\x01{}".to_vec()),
            (
                page("http://127.0.0.1:5199", "sidebarWidth"),
                b"\x011".to_vec(),
            ),
            (b"VERSION".to_vec(), b"1".to_vec()),
        ] {
            kept.put(&key, &value).unwrap();
        }
        kept.close().unwrap();
        let before = std::fs::read_dir(&store).unwrap().count();
        assert_eq!(
            to_bring(&folder),
            Some(json!({ "sidebarWidth": "280", "omb-drafts": "{\"a\":\"\u{d55c}\u{ae00}\"}" }))
        );
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), before);
        brought(&folder).unwrap();
        assert_eq!(to_bring(&folder), None);
    }
}
