//! What a bot's way of working is drawn from: its instructions, the skills they name, and the notes (.md) these name by
//! path. Security: a note is read only from the bot's own workspace or the folder of the skill that names it.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use omb_gate::json::is_js_space;
use regress::Regex;
use serde_json::Value;

use crate::engine::digest;
use crate::skills;

const FILES: usize = 8;
const BYTES: usize = 120 * 1024;

/// A skill's name: in backticks, or of several words.
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"`([a-z0-9]+(?:-[a-z0-9]+)*)`|(?<![\w./-])([a-z0-9]+(?:-[a-z0-9]+)+)(?![\w/-]|\.\w)",
    )
    .expect("a fixed pattern compiles")
});
static NOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[^\s`"'()<>\[\]{}|,*:]+\.md(?!\w)"#).expect("a fixed pattern compiles")
});

pub struct Source {
    /// Empty for the instructions themselves.
    pub file: String,
    pub text: String,
}

pub struct Sources(pub Vec<Source>);

impl Sources {
    pub fn read(data: &Path, bot: &Value, library: bool, home: Option<&Path>) -> Self {
        let soul = bot["soul"].as_str().unwrap_or_default().to_owned();
        let workspace = data
            .join("workspaces")
            .join(bot["id"].as_str().unwrap_or_default());
        let mut names: Vec<String> = Vec::new();
        for found in NAMED.find_iter(&soul) {
            let name = found.group(1).or(found.group(2)).expect("one of the two");
            let name = soul[name].to_owned();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let skills = skills::files(data, bot, library, home, &names);
        let skills = names.iter().filter_map(|name| skills.get(name));
        let mut waiting: Vec<PathBuf> = skills.map(PathBuf::from).collect();
        waiting.extend(notes(&soul, &workspace, &workspace, home));

        let mut left = BYTES;
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut read = vec![Source {
            file: String::new(),
            text: soul,
        }];
        for last in [false, true] {
            for path in std::mem::take(&mut waiting) {
                if read.len() > FILES || seen.contains(&path) {
                    continue;
                }
                let Some((bytes, _)) = skills::plain_file(&path, left as u64) else {
                    continue;
                };
                left -= bytes.len();
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let folder = path.parent().unwrap_or(&path);
                if !last {
                    waiting.extend(notes(&text, folder, &workspace, home));
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let file = match name.as_ref() {
                    "SKILL.md" => folder.file_name().unwrap_or_default().to_string_lossy(),
                    _ => name,
                };
                read.push(Source {
                    file: file.into_owned(),
                    text,
                });
                seen.push(path);
            }
        }
        Self(read)
    }

    /// Every line, with the place of its file.
    pub fn lines(&self) -> Vec<(usize, &str)> {
        let files = self.0.iter().enumerate();
        files
            .flat_map(|(at, one)| one.text.lines().map(move |line| (at, line)))
            .collect()
    }

    /// Each file between tags, its lines numbered on from the file before.
    pub fn numbered(&self) -> String {
        let mut text = String::new();
        let mut number = 0;
        for source in &self.0 {
            let (open, close) = match source.file.as_str() {
                "" => (
                    "<assistant-instructions>".to_owned(),
                    "</assistant-instructions>",
                ),
                file => (format!("<file name=\"{file}\">"), "</file>"),
            };
            text.push_str(&format!("{open}\n"));
            for line in source.text.lines() {
                number += 1;
                if !line.trim_matches(is_js_space).is_empty() {
                    text.push_str(&format!("{number} | {line}\n"));
                }
            }
            text.push_str(&format!("{close}\n\n"));
        }
        text
    }

    pub fn digest(&self) -> String {
        let all = self.0.iter().map(|one| digest(&one.text));
        digest(all.collect::<String>())
    }
}

fn notes(text: &str, folder: &Path, workspace: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    let roots: Vec<PathBuf> = [folder, workspace].into_iter().filter_map(real).collect();
    NOTE.find_iter(text)
        .filter_map(|found| {
            let named = &text[found.range()];
            let path = match named.strip_prefix("~/") {
                Some(rest) => home?.join(rest),
                None => folder.join(named),
            };
            let path = real(&path)?;
            roots
                .iter()
                .any(|root| path.starts_with(root))
                .then_some(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::uuid;
    use serde_json::json;
    use std::fs;

    #[test]
    fn a_named_skill_and_the_notes_it_names_are_read_and_nothing_outside_is() {
        let home = std::env::temp_dir().join(format!("omb-way-{}", uuid()));
        let (data, skill) = (home.join("data"), home.join(".agents/skills/pr-review"));
        let workspace = data.join("workspaces/b");
        fs::create_dir_all(workspace.join("docs")).unwrap();
        fs::create_dir_all(&skill).unwrap();
        let playbook = workspace.join("docs/PLAYBOOK.md");
        fs::write(&playbook, "1. 준비한다\n2. 읽는다 (`deeper.md`)").unwrap();
        fs::write(workspace.join("docs/deeper.md"), "too deep").unwrap();
        fs::write(home.join("secret.md"), "secret").unwrap();
        std::os::unix::fs::symlink(home.join("secret.md"), workspace.join("link.md")).unwrap();
        let text = format!(
            "---\nname: pr-review\ndescription: d\n---\n| 공통 | `{}` | `{}` |",
            playbook.display(),
            home.join("secret.md").display()
        );
        fs::write(skill.join("SKILL.md"), text).unwrap();
        let bot = json!({ "id": "b", "soul": "- 절차는 `pr-review` 스킬을 따른다.\n- link.md, ../../../secret.md, gone.md" });
        let read = Sources::read(&data, &bot, false, Some(&home));
        let files: Vec<&str> = read.0.iter().map(|one| one.file.as_str()).collect();
        assert_eq!(files, ["", "pr-review", "PLAYBOOK.md"]);
        assert!(read.numbered().contains("\n8 | 1. 준비한다\n"));
        assert_eq!(read.lines()[7], (2, "1. 준비한다"));
        let before = read.digest();
        fs::write(&playbook, "changed").unwrap();
        assert_ne!(
            Sources::read(&data, &bot, false, Some(&home)).digest(),
            before
        );
        fs::remove_dir_all(home).unwrap();
    }
}
