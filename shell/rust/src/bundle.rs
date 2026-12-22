use objc2_foundation::{NSBundle, NSLocale, NSString, ns_string};
use std::{
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

/// The resources of the app this program is the main executable of; None when it is run on its own.
pub fn resources() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|executable| resources_of(&executable))
}

fn resources_of(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.ends_with("MacOS")
        && contents.ends_with("Contents")
        && app.extension().is_some_and(|extension| extension == "app"))
    .then(|| contents.join("Resources"))
}

/// As scripts/package-rust-shell.mjs names the app.
pub const ID: &str = "com.openmausbot.rust-shell";

/// The app these resources are in.
pub fn app(resources: &Path) -> Option<&Path> {
    resources.parent()?.parent()
}

/// The version in the app's Info.plist.
pub fn version() -> Option<String> {
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))
        .and_then(|version| version.downcast::<NSString>().ok())
        .map(|version| version.to_string())
}

/// The Mac's language and region, as "ko-KR": an app opened from Finder has no LANG.
pub fn locale() -> String {
    language_tag(&NSLocale::currentLocale().localeIdentifier().to_string())
}

fn language_tag(identifier: &str) -> String {
    identifier
        .split('@')
        .next()
        .unwrap_or_default()
        .replace('_', "-")
}

pub fn logs(home: &Path) -> PathBuf {
    home.join("Library/Logs/OpenMyBot Rust")
}

/// An app opened from Finder has nowhere to print, so this process and the server it starts write to `log`.
pub fn print_into(log: &Path) -> io::Result<()> {
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    let file = File::options().create(true).append(true).open(log)?;
    for stream in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        if unsafe { libc::dup2(file.as_raw_fd(), stream) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{language_tag, resources_of};

    #[test]
    fn a_locale_is_named_as_a_language_tag() {
        assert_eq!(language_tag("ko_KR"), "ko-KR");
        assert_eq!(language_tag("en_KR@calendar=buddhist"), "en-KR");
    }

    #[test]
    fn only_an_apps_main_executable_has_resources() {
        assert_eq!(
            resources_of(Path::new("/Applications/A b.app/Contents/MacOS/omb-shell")),
            Some(PathBuf::from("/Applications/A b.app/Contents/Resources"))
        );
        for elsewhere in [
            "/repo/shell/rust/target/release/omb-shell",
            "/repo/Contents/MacOS/omb-shell",
            "/Applications/A.app/Contents/Resources/omb-shell",
            "omb-shell",
        ] {
            assert_eq!(resources_of(Path::new(elsewhere)), None, "{elsewhere}");
        }
    }
}
