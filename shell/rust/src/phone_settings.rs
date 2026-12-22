use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const VERSION: u64 = 2;
pub const ROUTES: [&str; 4] = ["wifi", "relay", "tailscale", "https"];

/// `companion-settings.json` in the desktop app's own folder, as electron/companion-settings.mjs keeps it: each way
/// into this computer and whether the person turned it on. A file that is not of this version reads as all off, since
/// these flags open network listeners, and is replaced only once the person changes something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    version: u64,
    #[serde(default)]
    pub keep_awake: bool,
    #[serde(default)]
    pub routes: Routes,
    #[serde(default)]
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routes {
    pub wifi: Route,
    pub relay: Route,
    pub tailscale: Tailscale,
    pub https: Route,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    pub on: bool,
    pub since: Option<i64>,
}

/// `computers`: the person's other computers may open this one's server over it. `for_share`: turning that on is what
/// turned the route on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tailscale {
    pub on: bool,
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub computers: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub for_share: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            keep_awake: false,
            routes: Routes::default(),
            notices: Vec::new(),
        }
    }
}

fn file(user_data: &Path) -> PathBuf {
    user_data.join("companion-settings.json")
}

impl Settings {
    pub fn read(user_data: &Path) -> Self {
        fs::read(file(user_data))
            .ok()
            .and_then(|saved| serde_json::from_slice::<Self>(&saved).ok())
            .filter(|saved| saved.version == VERSION)
            .unwrap_or_default()
    }

    pub fn write(&self, user_data: &Path) -> io::Result<()> {
        fs::create_dir_all(user_data)?;
        let temporary = user_data.join(format!("companion-settings.{}.tmp", std::process::id()));
        fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temporary, file(user_data))
    }

    pub fn any_on(&self) -> bool {
        let routes = &self.routes;
        routes.wifi.on || routes.relay.on || routes.tailscale.on || routes.https.on
    }

    /// Turns a way in on or off. One already on keeps the time it was turned on; one turned off loses its notice.
    pub fn turn(&mut self, route: &str, on: bool, now: i64) {
        let since = |was: bool, since: Option<i64>| if was { since } else { Some(now) };
        let plain = match route {
            "wifi" => &mut self.routes.wifi,
            "relay" => &mut self.routes.relay,
            "https" => &mut self.routes.https,
            "tailscale" => {
                let tailscale = &mut self.routes.tailscale;
                if on {
                    tailscale.since = since(tailscale.on, tailscale.since);
                    tailscale.on = true;
                } else {
                    *tailscale = Tailscale::default();
                    self.notices.retain(|notice| notice != route);
                }
                return;
            }
            _ => return,
        };
        *plain = if on {
            Route {
                on,
                since: since(plain.on, plain.since),
            }
        } else {
            Route::default()
        };
        if !on {
            self.notices.retain(|notice| notice != route);
        }
    }

    /// What the page is shown whether or not the phone link runs.
    pub fn told(&self) -> Value {
        json!({ "keepAwake": self.keep_awake, "routes": self.routes, "notices": self.notices })
    }

    /// The direct ways in the sidecar listens on, as it takes them while it runs.
    pub fn direct(&self) -> Value {
        json!({
            "wifi": self.routes.wifi.on,
            "tailscale": self.routes.tailscale.on,
            "tailnetName": self.routes.tailscale.name,
        })
    }
}

/// The devices paired with this computer, in the sidecar's own store.
pub fn paired_file(home: &Path) -> PathBuf {
    std::env::var_os("OMB_COMPANION_DIR")
        .map_or_else(|| home.join(".openmausbot-companion"), PathBuf::from)
        .join("devices.json")
}

/// None when the store exists but cannot be read.
pub fn paired(file: &Path) -> Option<Vec<Value>> {
    match fs::read(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(Vec::new()),
        read => serde_json::from_slice::<Value>(&read.ok()?).ok()?["devices"]
            .as_array()
            .cloned(),
    }
}

/// Takes one device out of the store while no sidecar runs. An unreadable store is never written over.
pub fn unpair_at_rest(file: &Path, id: &str) -> Result<(), String> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut devices = paired(file).ok_or("the paired devices could not be read")?;
    let before = devices.len();
    devices.retain(|device| device["id"] != id);
    if devices.len() == before {
        return Ok(());
    }
    let temporary = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut out| out.write_all(json!({ "devices": devices }).to_string().as_bytes()))
        .and_then(|()| fs::rename(&temporary, file))
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!("the paired devices could not be saved: {error}")
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Settings, paired, unpair_at_rest};

    fn folder(name: &str) -> std::path::PathBuf {
        let folder =
            std::env::temp_dir().join(format!("omb-shell-phone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn keeps_the_desktop_apps_file_as_it_wrote_it() {
        let folder = folder("settings");
        let file = folder.join("companion-settings.json");
        let saved = json!({
            "version": 2, "keepAwake": true,
            "routes": {
                "wifi": { "on": true, "since": 1 }, "relay": { "on": true, "since": 2 },
                "tailscale": { "on": true, "since": 3, "name": "mac.tail1.ts.net", "computers": true },
                "https": { "on": false, "since": null },
            },
            "notices": ["wifi"],
        });
        std::fs::write(&file, saved.to_string()).unwrap();
        let mut settings = Settings::read(&folder);
        settings.write(&folder).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(written, saved);

        settings.turn("wifi", true, 9);
        assert_eq!(settings.routes.wifi.since, Some(1));
        settings.turn("wifi", false, 9);
        assert_eq!(
            (settings.routes.wifi.since, settings.notices.len()),
            (None, 0)
        );
        settings.turn("wifi", true, 9);
        assert_eq!(settings.routes.wifi.since, Some(9));
        settings.turn("tailscale", false, 9);
        assert!(!settings.routes.tailscale.computers);
        settings.turn("relay", false, 9);
        settings.turn("elsewhere", true, 9);
        assert!(settings.any_on());
        settings.turn("wifi", false, 9);
        assert!(!settings.any_on());
    }

    #[test]
    fn anything_else_opens_no_way_in() {
        let folder = folder("odd");
        assert_eq!(Settings::read(&folder), Settings::default());
        for odd in [
            "",
            "[]",
            r#"{"enabled":true}"#,
            r#"{"version":3,"routes":{"wifi":{"on":true}}}"#,
            r#"{"version":2,"routes":{"wifi":{"on":"yes"}}}"#,
        ] {
            std::fs::write(folder.join("companion-settings.json"), odd).unwrap();
            assert!(!Settings::read(&folder).any_on(), "{odd}");
        }
    }

    #[test]
    fn takes_a_device_out_at_rest_and_never_writes_over_an_unreadable_store() {
        let folder = folder("devices");
        let file = folder.join("devices.json");
        assert_eq!(paired(&file), Some(vec![]));
        std::fs::write(
            &file,
            r#"{"devices":[{"id":"a"},{"id":"b","tokenHash":"h"}]}"#,
        )
        .unwrap();
        unpair_at_rest(&file, "a").unwrap();
        assert_eq!(
            paired(&file),
            Some(vec![json!({ "id": "b", "tokenHash": "h" })])
        );
        std::fs::write(&file, "torn").unwrap();
        assert!(unpair_at_rest(&file, "b").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"torn");
    }
}
