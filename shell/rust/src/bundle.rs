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

pub fn log_file(home: &Path) -> PathBuf {
    home.join("Library/Logs/OpenMyBot Rust/server.log")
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

    use super::resources_of;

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
