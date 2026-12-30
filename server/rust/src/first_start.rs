//! A data folder nobody has used yet, made ready for a server that has only ever opened one that was.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use rusqlite::Connection;
use serde_json::json;

use crate::sessions::now;
use crate::turns::iso;
use crate::{engine, stored};

const CONVERSATIONS: &str = "messages.db";
const DRAFT: &str = "messages.db.new";

pub fn folder(data: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data)
        .map_err(|error| format!("{}: {error}", data.display()))
}

/// Conversations go in last: a start cut short is taken up again, and a folder that lost some of its files is left as
/// it is for `serve` to refuse.
pub fn fill(data: &Path) -> Result<(), String> {
    let named = |error: io::Error| format!("{}: {error}", data.display());
    if !unused(data).map_err(named)? {
        return Ok(());
    }
    let put = |name: &str, text: String| {
        if data.join(name).exists() {
            return Ok(());
        }
        stored::write(data, name, &text).map_err(|error| format!("{name}: {error}"))
    };
    put("environment-id", format!("{}\n", engine::uuid()))?;
    put(
        "data-format.json",
        json!({ "format": stored::FORMAT, "writtenBy": env!("CARGO_PKG_VERSION"), "writtenAt": iso(now()) }).to_string(),
    )?;
    put("bots.json", "[]".into())?;
    let draft = data.join(DRAFT);
    for left in [
        DRAFT.to_owned(),
        format!("{DRAFT}-wal"),
        format!("{DRAFT}-shm"),
    ] {
        match fs::remove_file(data.join(left)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(named(error)),
            _ => {}
        }
    }
    Connection::open(&draft)
        .and_then(|database| {
            database.execute_batch(include_str!("messages.sql"))?;
            database.close().map_err(|(_, error)| error)
        })
        .map_err(|error| format!("{CONVERSATIONS}: {error}"))?;
    fs::rename(&draft, data.join(CONVERSATIONS)).map_err(named)
}

fn unused(data: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(data)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if name == CONVERSATIONS
            || name == "groups.json"
            || (name.starts_with("messages-") && name.ends_with(".json"))
        {
            return Ok(false);
        }
    }
    match fs::read_to_string(data.join("bots.json")) {
        Ok(bots) => Ok(bots.trim() == "[]"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Messages;
    use crate::roster::Roster;

    fn data() -> std::path::PathBuf {
        let data = std::env::temp_dir().join(format!("omb-first-{}", engine::uuid()));
        folder(&data).unwrap();
        data
    }

    #[test]
    fn a_new_folder_opens_and_is_filled_once() {
        let data = data();
        fs::write(data.join("messages.db.new"), "cut short").unwrap();
        fill(&data).unwrap();
        stored::check_format(&data).unwrap();
        Roster::read(&data).unwrap();
        Messages::open(&data, true).unwrap();
        let environment = fs::read(data.join("environment-id")).unwrap();
        fill(&data).unwrap();
        assert_eq!(fs::read(data.join("environment-id")).unwrap(), environment);
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_folder_with_anything_of_the_persons_is_left_alone() {
        for (name, text) in [
            ("bots.json", r#"[{"id":"a"}]"#),
            ("bots.json", ""),
            ("groups.json", "[]"),
            ("messages-1.json", "[]"),
            ("messages.db", ""),
        ] {
            let data = data();
            fs::write(data.join(name), text).unwrap();
            fill(&data).unwrap();
            let left: Vec<_> = fs::read_dir(&data)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(left, [name]);
            assert_eq!(fs::read_to_string(data.join(name)).unwrap(), text);
            fs::remove_dir_all(data).unwrap();
        }
    }
}
