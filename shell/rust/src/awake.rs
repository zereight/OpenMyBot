use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::Value;

/// "Use this computer as an always-on home", as the desktop app keeps it in its own folder.
fn always_on(user_data: &Path) -> bool {
    fs::read(user_data.join("always-on-home.json"))
        .ok()
        .and_then(|saved| serde_json::from_slice::<Value>(&saved).ok())
        .is_some_and(|saved| saved["v"] == 1 && saved["on"] == true)
}

/// Keeps the computer from sleeping while it is on power and this process runs, when the person chose that.
pub fn hold(user_data: &Path) -> io::Result<()> {
    if !always_on(user_data) {
        return Ok(());
    }
    Command::new("/usr/bin/caffeinate")
        .args(["-s", "-w", &std::process::id().to_string()])
        .stdin(Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::always_on;

    #[test]
    fn only_the_saved_switch_turned_on_counts() {
        let folder = std::env::temp_dir().join(format!("omb-shell-awake-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!always_on(&folder));
        for (saved, on) in [
            (r#"{"v":1,"on":true,"addedLogin":true}"#, true),
            (r#"{"v":1,"on":false}"#, false),
            (r#"{"v":2,"on":true}"#, false),
            (r#"{"v":1,"on":"true"}"#, false),
            ("not json", false),
        ] {
            std::fs::write(folder.join("always-on-home.json"), saved).unwrap();
            assert_eq!(always_on(&folder), on, "{saved}");
        }
    }
}
