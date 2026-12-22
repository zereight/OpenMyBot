use std::{
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};

const HTML_MOST_BYTES: usize = 2 * 1024 * 1024;
const HTML_KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
const COPY_MOST_CHARS: usize = 10_000_000;

fn open(arguments: &[&Path]) -> bool {
    Command::new("/usr/bin/open")
        .args(arguments)
        .status()
        .is_ok_and(|opened| opened.success())
}

/// A path on this computer that a bot wrote, so it is not trusted: no address, no network share, no way up.
fn local(raw: &Value) -> Option<PathBuf> {
    let raw = raw.as_str()?;
    let path = Path::new(raw);
    let plain = raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.contains('\0')
        && !path.components().any(|part| part == Component::ParentDir);
    plain.then(|| path.to_owned())
}

/// Shows a file or folder in Finder, without opening or reading it.
pub fn reveal(raw: &Value) -> Value {
    let Some(path) = local(raw) else {
        return json!("invalid");
    };
    json!(match fs::metadata(&path) {
        Err(_) => "missing",
        Ok(found) if !found.is_file() && !found.is_dir() => "invalid",
        Ok(_) => {
            open(&[Path::new("-R"), &path]);
            "shown"
        }
    })
}

/// Opening runs whatever it is given, so only a plain folder gets there: never a file, an app or a link to one.
fn plain_folder(path: &Path) -> Result<PathBuf, &'static str> {
    let real = fs::canonicalize(path).map_err(|_| "missing")?;
    let named_as_a_bundle = real.extension().is_some();
    if !real.is_dir() || named_as_a_bundle || real.join("Contents/Info.plist").exists() {
        return Err("not-folder");
    }
    Ok(real)
}

pub fn open_folder(raw: &Value) -> Value {
    let Some(path) = local(raw) else {
        return json!("invalid");
    };
    json!(match plain_folder(&path) {
        Err(problem) => problem,
        Ok(folder) if open(&[&folder]) => "opened",
        Ok(_) => "failed",
    })
}

pub fn open_logs(folder: &Path) -> Value {
    json!({ "folder": folder, "opened": open(&[folder]) })
}

fn html_name(name: &str) -> String {
    let kept: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|letter| !letter.is_control() && !"<>:\"|?*".contains(*letter))
        .collect();
    let kept = kept.trim_matches(|end: char| end == '.' || end.is_whitespace());
    let stem = kept
        .strip_suffix(".html")
        .or_else(|| kept.strip_suffix(".htm"))
        .unwrap_or(kept);
    let stem: String = stem.chars().take(80).collect();
    format!("{}.html", if stem.is_empty() { "page" } else { &stem })
}

fn write_html(source: &str, name: &str, folder: &Path) -> io::Result<PathBuf> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    for old in fs::read_dir(folder)?.flatten() {
        let lapsed = old
            .metadata()
            .and_then(|found| found.modified())
            .is_ok_and(|at| at.elapsed().unwrap_or_default() > HTML_KEPT_FOR);
        if lapsed && old.file_name().to_string_lossy().starts_with("p-") {
            let _ = fs::remove_dir_all(old.path());
        }
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let own = folder.join(format!("p-{}-{}", std::process::id(), now.as_nanos()));
    fs::DirBuilder::new().mode(0o700).create(&own)?;
    let file = own.join(html_name(name));
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)?;
    // Safari reads a file: page without the mark as Latin-1.
    copy.write_all("\u{feff}".as_bytes())?;
    copy.write_all(source.as_bytes())?;
    Ok(file)
}

/// Opens HTML the page already showed in the default browser, from a copy of this app's own.
pub fn open_html(source: &Value, name: &Value, folder: &Path) -> Result<Value, String> {
    let source = source.as_str().ok_or("There is nothing to open.")?;
    if source.len() > HTML_MOST_BYTES {
        return Err("That page is too large to open in the browser.".to_owned());
    }
    let file = write_html(source, name.as_str().unwrap_or_default(), folder)
        .map_err(|error| error.to_string())?;
    if open(&[&file]) {
        Ok(json!(true))
    } else {
        Err("The browser could not be opened.".to_owned())
    }
}

pub fn copy(text: &Value) -> bool {
    let Some(text) = text
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.chars().count() <= COPY_MOST_CHARS)
    else {
        return false;
    };
    // An app opened from Finder has no language set, and pbcopy then takes the text for MacRoman.
    let copied = || -> io::Result<bool> {
        let mut pbcopy = Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(mut to) = pbcopy.stdin.take() {
            to.write_all(text.as_bytes())?;
        }
        pbcopy.wait().map(|done| done.success())
    };
    copied().unwrap_or(false)
}

/// Copies an install command and opens a blank terminal to paste it into: the page's words are never run.
pub fn open_terminal(command: &Value) -> bool {
    copy(command) && open(&[Path::new("-a"), Path::new("Terminal")])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{html_name, local, plain_folder, write_html};

    #[test]
    fn takes_only_plain_paths_on_this_computer() {
        assert!(local(&json!("/Users/a/b c")).is_some());
        for odd in [
            json!("relative"),
            json!("//server/share"),
            json!("file:///etc"),
            json!("/a/../b"),
            json!("/a\0b"),
            json!(null),
        ] {
            assert!(local(&odd).is_none(), "{odd}");
        }
    }

    #[test]
    fn opens_folders_and_never_an_app_or_a_file() {
        let root = std::env::temp_dir().join(format!("omb-shell-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["plain", "Some.app", "hidden/Contents"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("hidden/Contents/Info.plist"), "").unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        std::os::unix::fs::symlink(root.join("Some.app"), root.join("link")).unwrap();
        assert!(plain_folder(&root.join("plain")).is_ok());
        for odd in ["Some.app", "hidden", "file", "link"] {
            assert_eq!(plain_folder(&root.join(odd)), Err("not-folder"), "{odd}");
        }
        assert_eq!(plain_folder(&root.join("gone")), Err("missing"));

        let copy = write_html("<p>\u{d55c}</p>", "../a/b.htm", &root.join("html")).unwrap();
        assert!(copy.ends_with("b.html") && copy.starts_with(root.join("html")));
        assert_eq!(
            std::fs::read_to_string(copy).unwrap(),
            "\u{feff}<p>\u{d55c}</p>"
        );
    }

    #[test]
    fn names_a_copy_safely() {
        for (given, name) in [
            ("report.html", "report.html"),
            ("", "page.html"),
            ("../..", "page.html"),
            ("a:b?.html", "ab.html"),
            ("C:\\x\\y", "y.html"),
        ] {
            assert_eq!(html_name(given), name, "{given}");
        }
    }
}
