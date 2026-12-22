use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;

/// The conversations that belong to a bot or a room.
pub struct Owners(HashSet<String>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    thread_id: Option<String>,
    #[serde(default)]
    tasks: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    thread_id: String,
}

impl Owners {
    pub fn read(data: &Path) -> Result<Self, String> {
        let mut threads = HashSet::new();
        for name in ["bots.json", "groups.json"] {
            let file = data.join(name);
            let text = fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
            let owners: Vec<Owner> = serde_json::from_slice(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            for owner in owners {
                threads.extend(owner.thread_id);
                threads.extend(owner.tasks.into_iter().map(|task| task.thread_id));
            }
        }
        Ok(Self(threads))
    }

    pub fn has(&self, thread: &str) -> bool {
        self.0.contains(thread)
    }
}
