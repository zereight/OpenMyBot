//! Where the person's programs are (server/env-path.ts). An app opened from Finder gets a bare PATH, so what their
//! login shell has is asked for once, beside the server's start, and the usual folders stand in until it answers.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const ANSWER_WAIT: Duration = Duration::from_secs(5);
const ANSWER_MAX: u64 = 1024 * 1024;

static LOGIN: OnceLock<String> = OnceLock::new();

fn version(folder: &Path) -> Vec<u64> {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    let numbers = name.trim_start_matches('v').split('.');
    numbers.map(|number| number.parse().unwrap_or(0)).collect()
}

fn usual(home: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = [".local/bin", ".npm-global/bin"]
        .iter()
        .map(|folder| home.join(folder))
        .collect();
    folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    let more = [
        ".volta/bin",
        ".bun/bin",
        ".asdf/shims",
        ".local/share/mise/shims",
        ".deno/bin",
        "bin",
    ];
    folders.extend(more.iter().map(|folder| home.join(folder)));
    let nodes = std::fs::read_dir(home.join(".nvm/versions/node"));
    let nodes = nodes.into_iter().flatten().flatten();
    let mut nodes: Vec<PathBuf> = nodes.map(|node| node.path()).collect();
    nodes.sort_by_key(|node| std::cmp::Reverse(version(node)));
    folders.extend(nodes.into_iter().map(|node| node.join("bin")));
    folders.retain(|folder| folder.is_dir());
    folders
}

fn merged(own: &str, login: &str, usual: &[PathBuf]) -> String {
    let given = own.split(':').chain(login.split(':')).map(str::to_owned);
    let usual = usual
        .iter()
        .map(|folder| folder.to_string_lossy().into_owned());
    let mut folders: Vec<String> = Vec::new();
    for folder in given.chain(usual) {
        if !folder.is_empty() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders.join(":")
}

/// The PATH an engine is looked for on and runs with.
pub fn path() -> String {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let own = std::env::var("PATH").unwrap_or_default();
    let login = LOGIN.get().map_or("", String::as_str);
    merged(&own, login, &usual(&home))
}

fn told(said: &str) -> Option<&str> {
    let (_, rest) = said.split_once("__OMB_PATH__")?;
    let (path, _) = rest.split_once("__OMB_END__")?;
    Some(path)
}

/// Asks the login shell, in a session of its own so that it takes no terminal, for at most five seconds.
pub fn ask_login_shell() {
    std::thread::spawn(|| {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
        let mut command = Command::new(shell);
        command
            .args(["-l", "-i", "-c"])
            .arg(r#"printf "__OMB_PATH__%s__OMB_END__" "$PATH""#)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: setsid(2) is async-signal-safe and touches nothing of the parent.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let Ok(mut child) = command.spawn() else {
            return;
        };
        let out = child.stdout.take().expect("stdout was piped");
        let reading = std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = out.take(ANSWER_MAX).read_to_end(&mut said);
            String::from_utf8_lossy(&said).into_owned()
        });
        let asked = Instant::now();
        while !reading.is_finished() && asked.elapsed() < ANSWER_WAIT {
            std::thread::sleep(Duration::from_millis(20));
        }
        // An interactive shell ignores SIGTERM, and what its startup files left behind may hold stdout open.
        crate::engine::signal_group(child.id(), libc::SIGKILL);
        let _ = child.wait();
        if let Some(path) = reading.join().ok().as_deref().and_then(told) {
            let _ = LOGIN.set(path.to_owned());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shells_folders_come_after_our_own_and_before_the_usual_ones() {
        let usual = [PathBuf::from("/usual"), PathBuf::from("/bin")];
        assert_eq!(
            merged("/bin::/own", "/login:/own", &usual),
            "/bin:/own:/login:/usual"
        );
        assert_eq!(told("noise__OMB_PATH__/a:/b__OMB_END__bye"), Some("/a:/b"));
        assert_eq!(told("command not found"), None);
        assert!(version(Path::new("/n/v24.9.0")) > version(Path::new("/n/v8.17.1")));
    }
}
