use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

const CLI: [&str; 2] = ["/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"];
const APP: &str = "/Applications/Tailscale.app";

/// This computer on the person's tailnet: its MagicDNS name, whether the tailnet hands out certificates, and the
/// command-line tool that said so.
pub struct Tailnet {
    pub name: String,
    pub https: bool,
    pub cli: PathBuf,
}

/// Err is the state in the words the page shows, as electron/tailscale-check.mjs reads it.
pub fn check() -> Result<Tailnet, &'static str> {
    let Some(cli) = CLI.iter().map(Path::new).find(|cli| cli.exists()) else {
        return Err(if Path::new(APP).exists() {
            "no-cli"
        } else {
            "not-installed"
        });
    };
    // The app's tool opens the app instead of answering unless it is told it runs as a tool.
    let asked = Command::new(cli)
        .args(["status", "--json"])
        .env("TAILSCALE_BE_CLI", "1")
        .output()
        .map_err(|_| "not-running")?;
    let (name, https) = read(&asked.stdout, &String::from_utf8_lossy(&asked.stderr))?;
    Ok(Tailnet {
        name,
        https,
        cli: cli.to_owned(),
    })
}

fn read(stdout: &[u8], stderr: &str) -> Result<(String, bool), &'static str> {
    let Some(status) = serde_json::from_slice::<Value>(stdout)
        .ok()
        .filter(Value::is_object)
    else {
        let said = stderr.to_lowercase();
        let refused = [
            "access denied",
            "permission denied",
            "operator",
            "not permitted",
        ];
        return Err(if refused.iter().any(|word| said.contains(word)) {
            "needs-permission"
        } else {
            "not-running"
        });
    };
    match status["BackendState"].as_str().unwrap_or_default() {
        "Running" => {}
        "NeedsMachineAuth" => return Err("needs-approval"),
        "Stopped" | "Starting" | "NoState" => return Err("not-running"),
        _ => return Err("signed-out"),
    }
    let name = status["Self"]["DNSName"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_lowercase();
    if name.is_empty() {
        return Err("magicdns");
    }
    if !is_tailnet_name(&name) {
        return Err("custom-name");
    }
    let certificates = status["CertDomains"]
        .as_array()
        .is_some_and(|domains| !domains.is_empty())
        || status["Self"]["CapMap"].get("https").is_some();
    Ok((name, certificates))
}

pub fn is_tailnet_name(name: &str) -> bool {
    name.ends_with(".ts.net")
        && name.split('.').count() >= 4
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::read;

    #[test]
    fn reads_this_computers_name_or_why_there_is_none() {
        let say = |state: &str, name: &str| {
            json!({ "BackendState": state, "CertDomains": ["mac.tail1.ts.net"], "Self": { "DNSName": name } })
                .to_string()
        };
        for (stdout, stderr, told) in [
            (
                say("Running", "Mac.tail1.ts.net."),
                "",
                Ok(("mac.tail1.ts.net".to_owned(), true)),
            ),
            (say("Running", ""), "", Err("magicdns")),
            (say("Running", "mac.example.com."), "", Err("custom-name")),
            (say("Running", "a b.tail1.ts.net"), "", Err("custom-name")),
            (say("NeedsLogin", "x"), "", Err("signed-out")),
            (say("NeedsMachineAuth", "x"), "", Err("needs-approval")),
            (say("Stopped", "x"), "", Err("not-running")),
            (String::new(), "Access denied: x", Err("needs-permission")),
            (String::new(), "", Err("not-running")),
        ] {
            assert_eq!(read(stdout.as_bytes(), stderr), told, "{stdout}{stderr}");
        }
    }
}
