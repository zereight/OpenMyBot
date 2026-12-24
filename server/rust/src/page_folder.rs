//! The files of a page a bot shows from its own folder (server/pages/bundle.ts). Security: a path is resolved before
//! it is compared, every file is checked again once it is open, and a hidden file or a link out of the folder never
//! goes. What is left out is named to the bot.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::apps::FRAME;

const BYTES: u64 = 5 * 1024 * 1024;
const FILES: usize = 200;
const DEPTH: usize = 9;
const SECRETS: &str = ".openmausbot-secrets";

/// In the order the bot is told them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Why {
    Type,
    Name,
    Link,
    Deep,
    Packages,
    Hidden,
}

pub struct Bundle {
    pub source: PathBuf,
    pub index: Vec<u8>,
    pub files: Vec<(String, Vec<u8>)>,
    pub skipped: Vec<(String, Why)>,
}

fn is_secret(path: &Path) -> bool {
    path.iter().any(|part| part == SECRETS)
}

fn extension(name: &str) -> String {
    let ending = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty() && !stem.ends_with('/'));
    ending
        .map(|(_, ending)| ending.to_lowercase())
        .unwrap_or_default()
}

/// What a page's file is served as.
pub fn served_as(name: &str) -> Option<&'static str> {
    FRAME["types"].get(extension(name)).and_then(Value::as_str)
}

/// A name a page can carry.
fn is_plain(name: &str) -> bool {
    let first = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let kept = |c: char| c.is_ascii_alphanumeric() || "._ ()+@-".contains(c);
    name.len() <= 100 && name.starts_with(first) && name.chars().all(kept) && !name.ends_with('.')
}

/// The file at `real` where what was opened is still that file, inside `root`.
fn contained(real: &Path, root: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut file = File::open(real)?;
    let opened = file.metadata()?;
    let Ok(now) = real.canonicalize() else {
        return Ok(None);
    };
    let there = fs::metadata(&now)?;
    if !now.starts_with(root)
        || is_secret(&now)
        || (there.dev(), there.ino()) != (opened.dev(), opened.ino())
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn locate(asked: &str, roots: &[PathBuf]) -> Result<(PathBuf, PathBuf), String> {
    let roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    let mut outside = false;
    for root in &roots {
        let Ok(target) = root.join(asked).canonicalize() else {
            continue;
        };
        if let Some(root) = roots.iter().find(|root| target.starts_with(root)) {
            if is_secret(&target) {
                return Err("That file holds a secret the person gave for your own commands only: it cannot be opened from chat, attached, published, uploaded or read by a helper.".into());
            }
            return Ok((target, root.clone()));
        }
        outside = true;
    }
    Err(match outside {
        true => {
            "Only files in your working folder can be published. Save the page there first.".into()
        }
        false => format!(
            "Nothing was found at {asked}. Save the page in your working folder and pass its exact path."
        ),
    })
}

/// The page at `asked`: one .html file, or a folder with index.html at its top.
pub fn read(asked: &str, roots: &[PathBuf]) -> Result<Bundle, String> {
    let (target, root) = locate(asked, roots)?;
    let failed = |error: io::Error| format!("The page could not be read: {error}");
    let about = target.metadata().map_err(failed)?;
    if about.is_file() {
        if !["html", "htm"].contains(&&*extension(&target.to_string_lossy())) {
            return Err("A single file must be an .html page. For anything else, publish a folder with an index.html.".into());
        }
        if about.len() > BYTES {
            return Err(format!(
                "The page is {} bytes; a page can be at most {BYTES}.",
                about.len()
            ));
        }
        let index = contained(&target, &root).map_err(failed)?;
        return Ok(Bundle {
            index: index.ok_or("The page moved while it was being read. Publish it again.")?,
            source: target,
            files: Vec::new(),
            skipped: Vec::new(),
        });
    }
    let mut walk = Walk {
        target: &target,
        root: &root,
        bytes: 0,
        files: Vec::new(),
        skipped: Vec::new(),
    };
    walk.folder(&target, 0)?;
    let Walk {
        mut files, skipped, ..
    } = walk;
    let Some(index) = files.iter().position(|(path, _)| path == "index.html") else {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        return Err(format!(
            "{name} has no index.html at its top. Name the main page index.html, then publish again."
        ));
    };
    let (_, index) = files.remove(index);
    Ok(Bundle {
        source: target,
        index,
        files,
        skipped,
    })
}

struct Walk<'a> {
    target: &'a Path,
    root: &'a Path,
    bytes: u64,
    files: Vec<(String, Vec<u8>)>,
    skipped: Vec<(String, Why)>,
}

impl Walk<'_> {
    fn folder(&mut self, folder: &Path, depth: usize) -> Result<(), String> {
        let failed = |error: io::Error| format!("The page could not be read: {error}");
        let mut names: Vec<_> = fs::read_dir(folder)
            .and_then(|entries| {
                entries
                    .map(|entry| Ok(entry?.file_name()))
                    .collect::<io::Result<_>>()
            })
            .map_err(failed)?;
        names.sort();
        for name in names {
            let full = folder.join(&name);
            let name = name.to_string_lossy();
            if name == SECRETS {
                continue;
            }
            let path = full
                .strip_prefix(self.target)
                .expect("the walk stays inside");
            let path = path.to_string_lossy().into_owned();
            if name.starts_with('.') {
                let folder = full.symlink_metadata().is_ok_and(|about| about.is_dir());
                self.skipped
                    .push((if folder { path + "/" } else { path }, Why::Hidden));
                continue;
            }
            // Every entry is resolved, not only links: a folder swapped for a link while it is read resolves outside.
            let real = full.canonicalize().ok();
            let real = real.filter(|real| real.starts_with(self.root) && !is_secret(real));
            let Some((real, about)) = real.and_then(|real| {
                Some((real.metadata().ok()?, real)).map(|(about, real)| (real, about))
            }) else {
                self.skipped.push((path, Why::Link));
                continue;
            };
            if about.is_dir() {
                let why = match () {
                    _ if ["node_modules", "__pycache__"].contains(&&*name) => Some(Why::Packages),
                    _ if depth >= DEPTH => Some(Why::Deep),
                    _ => (!is_plain(&name)).then_some(Why::Name),
                };
                match why {
                    Some(why) => self.skipped.push((path + "/", why)),
                    None => self.folder(&full, depth + 1)?,
                }
                continue;
            }
            if !about.is_file() {
                continue;
            }
            if served_as(&name).is_none() {
                self.skipped.push((path, Why::Type));
                continue;
            }
            if !is_plain(&name) {
                self.skipped.push((path, Why::Name));
                continue;
            }
            if self.files.len() >= FILES {
                return Err(format!(
                    "The folder has more than {FILES} files a page can hold. Publish a smaller folder."
                ));
            }
            self.bytes += about.len();
            if self.bytes > BYTES {
                return Err(format!(
                    "The folder's files come to more than {BYTES} bytes, a page's limit. Make the images smaller or leave some out."
                ));
            }
            match contained(&real, self.root).map_err(failed)? {
                Some(bytes) => self.files.push((path, bytes)),
                None => self.skipped.push((path, Why::Link)),
            }
        }
        Ok(())
    }
}

/// One sentence that names what a page left out and why (`skippedNote`).
pub fn left_out(skipped: &[(String, Why)]) -> Option<String> {
    let mut sorted: Vec<&(String, Why)> = skipped.iter().collect();
    sorted.sort_by_key(|(_, why)| *why);
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for (path, why) in sorted {
        let why = match why {
            Why::Type => match &*extension(path) {
                "" => "pages can't carry files without an extension".to_owned(),
                extension => format!("pages can't carry .{extension} files"),
            },
            Why::Name => "names with characters a page can't hold".into(),
            Why::Link => "links a page can't follow".into(),
            Why::Deep => "nested too deep".into(),
            Why::Packages => "package and cache folders".into(),
            Why::Hidden => "hidden".into(),
        };
        match groups.iter_mut().find(|(known, _)| *known == why) {
            Some((_, paths)) => paths.push(path),
            None => groups.push((why, vec![path])),
        }
    }
    let told = groups.iter().take(4);
    let mut rest = skipped.len();
    let mut parts: Vec<String> = told
        .map(|(why, paths)| {
            rest -= paths.len();
            let more = match paths.len().saturating_sub(3) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!("{}{more} ({why})", paths[..paths.len().min(3)].join(", "))
        })
        .collect();
    if rest > 0 {
        parts.push(format!("{rest} more"));
    }
    let last = parts.pop()?;
    Some(match parts.is_empty() {
        true => format!("Left out {last}."),
        false => format!("Left out {} and {last}.", parts.join(", ")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_carries_only_what_is_in_its_folder() {
        let base = std::env::temp_dir().join(format!("omb-page-{}", crate::engine::uuid()));
        let work = base.join("work");
        fs::create_dir_all(work.join("site/data")).unwrap();
        fs::create_dir_all(work.join("site/node_modules/x")).unwrap();
        for (path, text) in [
            ("work/site/index.html", "<p>"),
            ("work/site/data/a.json", "1"),
            ("work/site/.env", "s"),
            ("work/site/tool.exe", "x"),
            ("work/site/no?.css", "x"),
            ("outside.txt", "private"),
            ("work/one.html", "one"),
        ] {
            fs::write(base.join(path), text).unwrap();
        }
        std::os::unix::fs::symlink(base.join("outside.txt"), work.join("site/link.txt")).unwrap();
        let roots = [work.clone()];
        let site = read("site", &roots).unwrap();
        assert_eq!(site.index, b"<p>");
        assert_eq!(site.files, [("data/a.json".to_owned(), b"1".to_vec())]);
        let mut left: Vec<&str> = site.skipped.iter().map(|(path, _)| &**path).collect();
        left.sort();
        assert_eq!(
            left,
            [".env", "link.txt", "no?.css", "node_modules/", "tool.exe"]
        );
        assert_eq!(read("one.html", &roots).unwrap().index, b"one");
        for wrong in ["../outside.txt", "nothing", "site/data", "site/data/a.json"] {
            assert!(read(wrong, &roots).is_err(), "{wrong}");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn what_is_left_out_is_told_as_the_node_server_tells_it() {
        let cases: Value = serde_json::from_str(include_str!("apps.vectors.json")).unwrap();
        for case in cases["skipped"].as_array().unwrap() {
            let files = case["files"].as_array().unwrap().iter().map(|file| {
                let why = match file["why"].as_str().unwrap() {
                    "type" => Why::Type,
                    "name" => Why::Name,
                    "link" => Why::Link,
                    "deep" => Why::Deep,
                    "packages" => Why::Packages,
                    _ => Why::Hidden,
                };
                (file["path"].as_str().unwrap().to_owned(), why)
            });
            let files: Vec<_> = files.collect();
            assert_eq!(
                left_out(&files).unwrap_or_default(),
                case["note"].as_str().unwrap()
            );
        }
    }
}
