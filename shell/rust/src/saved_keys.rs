use std::{
    fs, io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Map, Value, json};

use crate::{relay_token, safe_storage};

const FILE: &str = "credentials.bin";
const MCP_SIGN_IN_KEY: &str = "OMB_MCP_SIGN_IN_KEY";
const BOAT_SIGN_IN: &str = "OMB_BOAT_SIGN_IN";
const MANAGED_APPS_URL: &str = "OMB_COMPOSIO_BROKER_URL";
const MANAGED_APPS_TOKEN: &str = "OMB_COMPOSIO_BROKER_TOKEN";
/// OpenMyBot's connected-apps service, as electron/managed-composio.mjs names it.
const MANAGED_APPS_SERVICE: &str = "https://mcp.mausbot.com";

pub const NEVER_INHERITED: [&str; 4] = [
    MCP_SIGN_IN_KEY,
    BOAT_SIGN_IN,
    MANAGED_APPS_URL,
    MANAGED_APPS_TOKEN,
];

/// The connected-apps service's address as the server takes it: https, or http on this computer, with no credentials,
/// query or fragment. None for anything else.
fn managed_apps_address(given: &str) -> Option<String> {
    let parsed = url::Url::parse(given.trim()).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?;
    let here = ["localhost", "127.0.0.1", "[::1]"].contains(&host);
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && here) {
        return None;
    }
    Some(format!(
        "{}{}",
        parsed.origin().ascii_serialization(),
        parsed.path().trim_end_matches('/')
    ))
}

fn is_32_bytes(text: Option<&Value>) -> bool {
    text.and_then(Value::as_str)
        .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
        .is_some_and(|bytes| bytes.len() == 32)
}

const WORKSPACE_KEYS: [(&str, &str); 29] = [
    ("openaiApiKey", "OMB_OPENAI_API_KEY"),
    ("anthropicApiKey", "OMB_ANTHROPIC_API_KEY"),
    ("openrouterApiKey", "OMB_OPENROUTER_API_KEY"),
    ("mistralApiKey", "MISTRAL_API_KEY"),
    ("minimaxApiKey", "OMB_MINIMAX_API_KEY"),
    ("cerebrasApiKey", "CEREBRAS_API_KEY"),
    ("groqApiKey", "OMB_GROQ_API_KEY"),
    ("greenferenceApiKey", "OMB_GREENFERENCE_API_KEY"),
    ("modelgoApiKey", "OMB_MODELGO_API_KEY"),
    ("metaApiKey", "OMB_META_API_KEY"),
    ("deepseekApiKey", "OMB_DEEPSEEK_API_KEY"),
    ("openaiCompatApiKey", "OPENAI_COMPAT_API_KEY"),
    ("xaiApiKey", "XAI_API_KEY"),
    ("boxToken", "BOX_TOKEN"),
    ("ttsKey", "OMB_TTS_KEY"),
    ("fishAudioKey", "OMB_FISH_AUDIO_API_KEY"),
    ("geminiTtsKey", "OMB_GEMINI_API_KEY"),
    ("cartesiaTtsKey", "OMB_CARTESIA_API_KEY"),
    ("jevApiKey", "OMB_JEV_API_KEY"),
    ("openrouterDeciderKey", "OMB_OPENROUTER_DECIDER_KEY"),
    ("workersAiToken", "OMB_WORKERS_AI_TOKEN"),
    ("customDeciderKey", "OMB_CUSTOM_DECIDER_KEY"),
    ("openaiImageApiKey", "OMB_OPENAI_IMAGE_KEY"),
    ("customImageApiKey", "OMB_CUSTOM_IMAGE_KEY"),
    ("geminiImageApiKey", "OMB_GEMINI_IMAGE_KEY"),
    ("openaiLiveKey", "OMB_OPENAI_LIVE_KEY"),
    ("tregApiKey", "OMB_TREG_KEY"),
    ("postizApiKey", "OMB_POSTIZ_API_KEY"),
    ("opencodeGoApiKey", "OPENCODE_API_KEY"),
];

/// Where a saved key goes in the server's settings: `{ section: { field: key } }`, as electron/credential-patch.mjs.
const PATCHES: [(&str, &str, &str); 30] = [
    ("openaiApiKey", "openai", "key"),
    ("anthropicApiKey", "anthropic", "key"),
    ("openrouterApiKey", "openrouter", "key"),
    ("mistralApiKey", "mistral", "key"),
    ("minimaxApiKey", "minimax", "key"),
    ("cerebrasApiKey", "cerebras", "key"),
    ("groqApiKey", "groq", "key"),
    ("greenferenceApiKey", "greenference", "key"),
    ("modelgoApiKey", "modelgo", "key"),
    ("metaApiKey", "meta", "key"),
    ("deepseekApiKey", "deepseek", "key"),
    ("openaiCompatApiKey", "openaiCompat", "key"),
    ("composioApiKey", "composio", "apiKey"),
    ("xaiApiKey", "xai", "key"),
    ("boxToken", "box", "token"),
    ("opencodeGoApiKey", "opencodeGo", "apiKey"),
    ("ttsKey", "tts", "key"),
    ("fishAudioKey", "tts", "fishKey"),
    ("geminiTtsKey", "tts", "geminiKey"),
    ("cartesiaTtsKey", "tts", "cartesiaKey"),
    ("jevApiKey", "decider", "key"),
    ("openrouterDeciderKey", "decider", "openrouterKey"),
    ("workersAiToken", "decider", "workersAiToken"),
    ("customDeciderKey", "decider", "customKey"),
    ("openaiImageApiKey", "imageGen", "key"),
    ("customImageApiKey", "imageGen", "customApiKey"),
    ("geminiImageApiKey", "imageGen", "geminiKey"),
    ("openaiLiveKey", "live", "key"),
    ("tregApiKey", "treg", "key"),
    ("postizApiKey", "postiz", "key"),
];

/// The change to the server's settings that makes `secret` the key saved as `name`; None for a name that is not a key.
pub fn settings_patch(name: &str, secret: &str, options: &Value) -> Option<Value> {
    let (_, section, field) = PATCHES.iter().find(|(known, _, _)| *known == name)?;
    let mut entry = Map::new();
    entry.insert((*field).to_owned(), json!(secret));
    if name == "anthropicApiKey" && options["everyClaudeBot"] == false {
        entry.insert("everyClaudeBot".to_owned(), json!(false));
    }
    if name == "openaiCompatApiKey" {
        for extra in ["url", "model"] {
            if let Some(text) = options[extra].as_str() {
                entry.insert(extra.to_owned(), json!(text));
            }
        }
    }
    Some(json!({ *section: entry }))
}

const PHONES_KEYS: [(&str, &str); 13] = [
    ("openai", "openaiApiKey"),
    ("anthropic", "anthropicApiKey"),
    ("openrouter", "openrouterApiKey"),
    ("mistral", "mistralApiKey"),
    ("cerebras", "cerebrasApiKey"),
    ("groq", "groqApiKey"),
    ("greenference", "greenferenceApiKey"),
    ("modelgo", "modelgoApiKey"),
    ("meta", "metaApiKey"),
    ("xai", "xaiApiKey"),
    ("deepseek", "deepseekApiKey"),
    ("opencodeGo", "opencodeGoApiKey"),
    ("openaiCompat", "openaiCompatApiKey"),
];

/// https only, so this computer reaches no plain service on its own network on a phone's word.
fn is_phones_address(address: &str) -> bool {
    address.len() <= 2048
        && address
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        && !address[8..].is_empty()
        && !address[8..].starts_with('/')
        && !address.contains(|odd: char| odd.is_whitespace() || matches!(odd, '?' | '#'))
        && !address[8..]
            .split('/')
            .next()
            .unwrap_or_default()
            .contains('@')
}

/// A phone's settings change as the one key it saves, with its options; None for anything but one provider's key, as
/// electron/credential-patch.mjs reads it. An address comes only with the key that goes there.
pub fn phones_key(patch: &Value) -> Option<(&'static str, String, Value)> {
    let patch = patch.as_object().filter(|patch| patch.len() == 1)?;
    let (provider, entry) = patch.iter().next()?;
    let (_, name) = PHONES_KEYS.iter().find(|(known, _)| known == provider)?;
    let mut options = entry.as_object()?.clone();
    let key_field = if provider == "opencodeGo" {
        "apiKey"
    } else {
        "key"
    };
    let key = options.remove(key_field)?.as_str()?.to_owned();
    let allowed = options
        .iter()
        .all(|(field, value)| match (provider.as_str(), field.as_str()) {
            ("anthropic", "everyClaudeBot") => value.is_boolean(),
            ("openaiCompat", "model") => value.is_string(),
            ("openaiCompat", "url") => {
                !key.trim().is_empty() && value.as_str().is_some_and(is_phones_address)
            }
            _ => false,
        });
    allowed.then_some((*name, key, Value::Object(options)))
}

pub enum Store {
    Empty,
    Read(Map<String, Value>),
    Unreadable(String),
}

/// The store as it was before a change, to put back when the server refuses the key.
pub struct Before {
    file: Option<Vec<u8>>,
    store: Store,
}

/// The saved keys and the file they are kept in, which a change is written to.
pub struct Keys {
    file: PathBuf,
    password: Option<Vec<u8>>,
    pub store: Store,
    /// The store may hold MCP sign-ins' key but could not be given one: the server keeps no sign-in on disk this run.
    pub sign_ins_locked: bool,
}

/// Kept under another name, never deleted: a keychain that comes back may still open it.
pub fn set_aside(user_data: &Path) -> io::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    fs::rename(
        user_data.join(FILE),
        user_data.join(format!("{FILE}.unreadable-{}", now.as_secs())),
    )
}

fn sound_sign_in_key(key: &str) -> bool {
    STANDARD.decode(key).is_ok_and(|key| key.len() == 32)
}

impl Keys {
    pub fn open(user_data: &Path, password: impl FnOnce() -> Result<Vec<u8>, String>) -> Self {
        let file = user_data.join(FILE);
        let stored = match fs::read(&file) {
            Ok(stored) => stored,
            Err(error) => {
                let store = match error.kind() {
                    io::ErrorKind::NotFound => Store::Empty,
                    _ => Store::Unreadable(error.to_string()),
                };
                return Self {
                    file,
                    password: None,
                    store,
                    sign_ins_locked: false,
                };
            }
        };
        let password = password();
        let opened = password
            .clone()
            .and_then(|password| safe_storage::decrypt(&password, &stored).map_err(str::to_owned));
        let store = match opened.map(|text| serde_json::from_str(&text)) {
            Ok(Ok(Value::Object(saved))) => Store::Read(saved),
            Ok(_) => Store::Unreadable("the store is not a list of saved keys".to_owned()),
            Err(why) => Store::Unreadable(why),
        };
        Self {
            file,
            password: password.ok(),
            store,
            sign_ins_locked: false,
        }
    }

    /// A store that was read and holds no key for MCP sign-ins gets `new_key()`, as the desktop app gives it one before
    /// its server first starts, so the server seals sign-ins and never keeps them in the plain file beside a store that
    /// is there. A store that is absent is not made for it.
    pub fn ensure_sign_in_key(&mut self, new_key: impl FnOnce() -> String) {
        if !matches!(self.store, Store::Read(_))
            || self
                .store
                .saved("mcpSignInKey")
                .is_some_and(sound_sign_in_key)
        {
            return;
        }
        let kept = self.change("mcpSignInKey", &new_key(), || {
            Err("the store's key is not held".to_owned())
        });
        if let Err(why) = kept {
            eprintln!("omb-shell: MCP sign-in key not saved: {why}");
            self.sign_ins_locked = true;
        }
    }

    /// Keeps the cloud computer sign-in the server hands over, or forgets it for None.
    pub fn keep_boat_sign_in(
        &mut self,
        value: Option<&str>,
        password: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        self.change("boatSignIn", value.unwrap_or_default(), password)
            .map(drop)
    }

    /// Saves `secret` as `name`, or removes `name` for an empty one.
    pub fn change(
        &mut self,
        name: &str,
        secret: &str,
        password: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Before, String> {
        let secret = Some(secret).filter(|secret| !secret.is_empty());
        self.change_all(
            &Map::from_iter([(name.to_owned(), json!(secret))]),
            password,
        )
    }

    /// Saves each of `changed`, or removes it for a null. A store that could not be read is never written: that would
    /// replace every key in it with these.
    pub fn change_all(
        &mut self,
        changed: &Map<String, Value>,
        password: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Before, String> {
        let mut saved = match &self.store {
            Store::Unreadable(_) => {
                return Err("The credential store could not be read on this launch, so credentials cannot be saved".to_owned());
            }
            Store::Empty => Map::new(),
            Store::Read(saved) => saved.clone(),
        };
        if self.password.is_none() {
            self.password = Some(password()?);
        }
        for (name, value) in changed {
            if value.is_null() {
                saved.remove(name);
            } else {
                saved.insert(name.clone(), value.clone());
            }
        }
        let before = Before {
            file: fs::read(&self.file).ok(),
            store: std::mem::replace(&mut self.store, Store::Read(saved)),
        };
        match self.write() {
            Ok(()) => Ok(before),
            Err(error) => {
                self.store = before.store;
                Err(format!("The saved keys could not be written: {error}"))
            }
        }
    }

    pub fn put_back(&mut self, before: Before) -> io::Result<()> {
        self.store = before.store;
        match before.file {
            Some(stored) => self.replace(&stored),
            None => fs::remove_file(&self.file),
        }
    }

    fn write(&self) -> io::Result<()> {
        let (Store::Read(saved), Some(password)) = (&self.store, &self.password) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        self.replace(&safe_storage::encrypt(
            password,
            &Value::Object(saved.clone()).to_string(),
        ))
    }

    fn replace(&self, stored: &[u8]) -> io::Result<()> {
        if let Some(folder) = self.file.parent() {
            fs::create_dir_all(folder)?;
        }
        let temporary = self
            .file
            .with_extension(format!("bin.{}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        let written = options
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| io::Write::write_all(&mut file, stored))
            .and_then(|()| fs::rename(&temporary, &self.file));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }
}

impl Store {
    #[cfg(test)]
    pub fn open(user_data: &Path, password: impl FnOnce() -> Result<Vec<u8>, String>) -> Self {
        Keys::open(user_data, password).store
    }

    pub fn part(&self, wanted: impl Fn(&str) -> bool) -> Map<String, Value> {
        let Self::Read(saved) = self else {
            return Map::new();
        };
        let part = saved.iter().filter(|(name, _)| wanted(name));
        part.map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    pub fn saved(&self, name: &str) -> Option<&str> {
        let Self::Read(saved) = self else { return None };
        saved.get(name)?.as_str().filter(|value| !value.is_empty())
    }

    /// Where the server finds the managed connected-apps service, and the token the desktop app registered there.
    /// `asked` is the address in the shell's own environment; `switch` is OMB_COMPOSIO_BROKER. Nothing is registered
    /// here: without a token from the desktop app the server gets the address alone.
    pub fn managed_apps_env(
        &self,
        asked: Option<&str>,
        switch: Option<&str>,
    ) -> Vec<(&'static str, String)> {
        let off = switch.is_some_and(|switch| {
            ["off", "0", "false", "no"].contains(&switch.trim().to_ascii_lowercase().as_str())
        });
        let asked = asked.map(str::trim).filter(|asked| !asked.is_empty());
        let Some(address) =
            managed_apps_address(asked.unwrap_or(MANAGED_APPS_SERVICE)).filter(|_| !off)
        else {
            return Vec::new();
        };
        let token = self.saved("composioBrokerToken").filter(|token| {
            token.len() == 64
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        });
        let mut env = vec![(MANAGED_APPS_URL, address)];
        env.extend(token.map(|token| (MANAGED_APPS_TOKEN, token.to_owned())));
        env
    }

    /// The private half of the key paired phones seal secrets to, as the desktop app hands it to its server over the
    /// private channel. None when the store holds none; the server checks the key itself before it trusts it.
    pub fn phone_secret_key(&self) -> Option<Value> {
        let Self::Read(saved) = self else { return None };
        let held = saved.get("phoneSecretHpke")?;
        let private = &held["privateKey"];
        let sound = held["version"] == 1
            && held["keyId"].is_string()
            && private["kty"] == "EC"
            && private["crv"] == "P-256"
            && ["x", "y", "d"]
                .iter()
                .all(|part| is_32_bytes(private.get(*part)));
        sound.then(|| {
            json!({
                "type": "openmausbot:phone-secret-key",
                "version": 1,
                "keyId": held["keyId"],
                "privateKey": { "kty": "EC", "crv": "P-256", "x": private["x"], "y": private["y"], "d": private["d"] },
            })
        })
    }

    /// The public half of that key, for a phone to seal to.
    pub fn phone_secret_public_key(&self) -> Option<String> {
        let key = self.phone_secret_key()?;
        let part = |name: &str| {
            URL_SAFE_NO_PAD
                .decode(key["privateKey"][name].as_str()?)
                .ok()
        };
        Some(URL_SAFE_NO_PAD.encode([vec![4], part("x")?, part("y")?].concat()))
    }

    /// What the server asks the push relay with, to wake a phone whose app is closed, as electron/phone-push-access.mjs
    /// hands it over: null without a sign-in, or while one is being taken back.
    pub fn phone_push_access(&self, service: &str) -> Value {
        let leaving = matches!(self, Self::Read(saved) if saved.get("companionAccountCleanupPending") == Some(&json!(true)));
        let access = self
            .saved("companionInstallationCredential")
            .filter(|credential| !leaving && relay_token::is_installation_credential(credential))
            .map(|credential| json!({ "controlPlane": service, "credential": credential }));
        json!({ "type": "openmausbot:phone-push-access", "access": access })
    }

    /// The account service took back this computer's own address, which older phone apps came in by.
    pub fn older_phones_lost_their_way(&self) -> bool {
        matches!(self, Self::Read(saved) if saved.get("companionTunnelRetired") == Some(&json!(true)))
            && self.saved("companionAccountEmail").is_some()
            && self.saved("managedCompanionEndpointUrl").is_none()
    }

    /// The private scalar of this computer's key for the encrypted phone connection, which the desktop app made.
    pub fn connection_key(&self) -> Option<&str> {
        let Self::Read(saved) = self else { return None };
        let held = &saved.get("e2eTransportKey")?;
        (held["version"] == 1 && is_32_bytes(held.get("privateKey")))
            .then(|| held["privateKey"].as_str())?
    }

    pub fn boat_sign_in(&self) -> Option<String> {
        self.saved("boatSignIn").map(str::to_owned)
    }

    pub fn server_env(&self, sign_ins_locked: bool) -> Vec<(&'static str, String)> {
        let state = match self {
            Self::Unreadable(_) => "unavailable",
            Self::Empty | Self::Read(_) => "ok",
        };
        let mut env = vec![
            ("OMB_CREDENTIAL_STORE", state.to_owned()),
            (BOAT_SIGN_IN, self.boat_sign_in().unwrap_or_default()),
        ];
        let named = WORKSPACE_KEYS
            .iter()
            .chain(&[("composioApiKey", "COMPOSIO_API_KEY")]);
        for (name, variable) in named {
            if let Some(value) = self.saved(name) {
                env.push((variable, value.to_owned()));
            }
        }
        let seal = self
            .saved("mcpSignInKey")
            .filter(|key| sound_sign_in_key(key));
        match (self, seal) {
            (_, Some(key)) => env.push((MCP_SIGN_IN_KEY, key.to_owned())),
            (Self::Unreadable(_), None) => env.push((MCP_SIGN_IN_KEY, String::new())),
            (_, None) if sign_ins_locked => env.push((MCP_SIGN_IN_KEY, String::new())),
            _ => {}
        }
        env
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::{Store, WORKSPACE_KEYS};

    const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/electron-43");
    const PASSWORD: &[u8] = include_bytes!("../tests/vectors/electron-43/password");

    fn value(env: &[(&'static str, String)], name: &str) -> Option<String> {
        env.iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| value.clone())
    }

    #[test]
    fn a_phone_changes_one_providers_key_and_nothing_else() {
        use super::phones_key;
        assert_eq!(
            phones_key(&json!({ "opencodeGo": { "apiKey": "k" } })),
            Some(("opencodeGoApiKey", "k".into(), json!({})))
        );
        let compatible =
            json!({ "openaiCompat": { "key": "k", "url": "https://a.test/v1", "model": "m" } });
        assert_eq!(
            phones_key(&compatible),
            Some((
                "openaiCompatApiKey",
                "k".into(),
                json!({ "url": "https://a.test/v1", "model": "m" })
            ))
        );
        assert!(
            phones_key(&json!({ "anthropic": { "key": "k", "everyClaudeBot": false } })).is_some()
        );
        for odd in [
            json!({}),
            json!(null),
            json!({ "openai": { "key": "k" }, "groq": { "key": "k" } }),
            json!({ "openai": { "key": 5 } }),
            json!({ "openai": { "apiKey": "k" } }),
            json!({ "openai": { "key": "k", "url": "https://a.test" } }),
            json!({ "decider": { "key": "k" } }),
            json!({ "anthropic": { "key": "k", "everyClaudeBot": "no" } }),
            json!({ "openaiCompat": { "key": " ", "url": "https://a.test" } }),
            json!({ "openaiCompat": { "key": "k", "url": "http://a.test" } }),
            json!({ "openaiCompat": { "key": "k", "url": "https://u@a.test/" } }),
            json!({ "openaiCompat": { "key": "k", "url": "https:///x" } }),
            json!({ "openaiCompat": { "key": "k", "url": "https://a.test/?q" } }),
        ] {
            assert_eq!(phones_key(&odd), None, "{odd}");
        }
    }

    #[test]
    fn names_every_key_the_desktop_app_hands_its_server() {
        let listed: Vec<(&str, &str)> = include_str!("../../../electron/workspace-credentials.mjs")
            .lines()
            .filter_map(|line| {
                let after = |label: &str| line.split_once(label)?.1.split('"').next();
                Some((after("name: \"")?, after("env: \"")?))
            })
            .collect();
        assert_eq!(listed, WORKSPACE_KEYS);
    }

    #[test]
    fn puts_every_key_where_the_desktop_app_puts_it() {
        let lines: Vec<&str> = include_str!("../../../electron/credential-patch.mjs")
            .lines()
            .take_while(|line| *line != "};")
            .collect();
        let listed: Vec<(&str, &str, &str)> = lines
            .iter()
            .enumerate()
            .filter_map(|(at, line)| {
                let (name, rest) = line.strip_prefix("  ")?.split_once(": (value")?;
                let (section, rest) = rest.split_once("({ ")?.1.split_once(": {")?;
                let first = if rest.trim().is_empty() {
                    lines[at + 1]
                } else {
                    rest
                };
                Some((name, section, first.trim().split(':').next()?))
            })
            .collect();
        assert_eq!(listed, super::PATCHES);
        assert_eq!(
            super::settings_patch("anthropicApiKey", "k", &json!({ "everyClaudeBot": false })),
            Some(json!({ "anthropic": { "key": "k", "everyClaudeBot": false } }))
        );
        assert_eq!(
            super::settings_patch("anthropicApiKey", "k", &json!({ "everyClaudeBot": true })),
            Some(json!({ "anthropic": { "key": "k" } }))
        );
        assert_eq!(
            super::settings_patch(
                "openaiCompatApiKey",
                "k",
                &json!({ "url": "http://x", "model": 5 })
            ),
            Some(json!({ "openaiCompat": { "key": "k", "url": "http://x" } }))
        );
        assert_eq!(
            super::settings_patch("mcpSignInKey", "k", &json!(null)),
            None
        );
    }

    #[test]
    fn keeps_the_keys_it_does_not_name_when_one_changes() {
        let folder = std::env::temp_dir().join(format!("omb-shell-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(
            Path::new(VECTORS).join("credentials.bin"),
            folder.join("credentials.bin"),
        )
        .unwrap();
        let mut keys = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        let before: serde_json::Value =
            serde_json::from_str(include_str!("../tests/vectors/electron-43/plain.json")).unwrap();
        keys.change("mistralApiKey", "m-key", || panic!("the key is held"))
            .ok()
            .unwrap();
        let Store::Read(saved) = super::Keys::open(&folder, || Ok(PASSWORD.to_vec())).store else {
            panic!("the store no longer opens");
        };
        let mut expected = before.as_object().unwrap().clone();
        expected.insert("mistralApiKey".to_owned(), json!("m-key"));
        assert_eq!(saved, expected);
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(folder.join("credentials.bin"))
                .unwrap()
                .permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    fn holding(saved: serde_json::Value) -> Store {
        Store::Read(saved.as_object().unwrap().clone())
    }

    #[test]
    fn hands_the_server_the_managed_connected_apps_service_and_the_apps_own_token() {
        let token = "0123456789abcdef".repeat(4);
        let registered = holding(json!({ "composioBrokerToken": token }));
        let service = "https://mcp.mausbot.com".to_owned();
        assert_eq!(
            registered.managed_apps_env(None, None),
            [
                ("OMB_COMPOSIO_BROKER_URL", service.clone()),
                ("OMB_COMPOSIO_BROKER_TOKEN", token.clone())
            ]
        );
        assert_eq!(
            registered.managed_apps_env(Some(" http://127.0.0.1:8787/base/ "), Some("on")),
            [
                (
                    "OMB_COMPOSIO_BROKER_URL",
                    "http://127.0.0.1:8787/base".to_owned()
                ),
                ("OMB_COMPOSIO_BROKER_TOKEN", token)
            ]
        );
        // without a token from the desktop app the server gets the address alone: nothing is registered here
        for store in [
            Store::Empty,
            holding(json!({ "composioBrokerToken": "short" })),
            holding(json!({ "composioBrokerToken": "G".repeat(64) })),
        ] {
            assert_eq!(
                store.managed_apps_env(Some(""), None),
                [("OMB_COMPOSIO_BROKER_URL", service.clone())]
            );
        }
        for switch in ["off", "0", "false", " NO "] {
            assert!(
                registered.managed_apps_env(None, Some(switch)).is_empty(),
                "{switch}"
            );
        }
        for refused in [
            "http://example.com",
            "https://user:pw@example.com",
            "https://example.com/?q=1",
            "https://example.com/#f",
            "ftp://example.com",
            "not a url",
        ] {
            assert!(
                registered.managed_apps_env(Some(refused), None).is_empty(),
                "{refused}"
            );
        }
    }

    #[test]
    fn hands_the_server_the_phone_secret_key_the_desktop_app_made() {
        let part = "A".repeat(43);
        let held = json!({ "version": 1, "keyId": "kid", "publicKey": "pub", "privateKey": { "kty": "EC", "crv": "P-256", "x": part, "y": part, "d": part, "ext": true } });
        assert_eq!(
            holding(json!({ "phoneSecretHpke": held })).phone_secret_key(),
            Some(
                json!({ "type": "openmausbot:phone-secret-key", "version": 1, "keyId": "kid", "privateKey": { "kty": "EC", "crv": "P-256", "x": part, "y": part, "d": part } })
            )
        );
        let mut older = held.clone();
        older["version"] = json!(2);
        let mut curve = held.clone();
        curve["privateKey"]["crv"] = json!("P-384");
        let mut cut = held.clone();
        cut["privateKey"]["d"] = json!("AAAA");
        let mut unnamed = held.clone();
        unnamed["keyId"] = json!(null);
        for broken in [older, curve, cut, unnamed, json!("text")] {
            assert_eq!(
                holding(json!({ "phoneSecretHpke": broken })).phone_secret_key(),
                None
            );
        }
        assert_eq!(Store::Empty.phone_secret_key(), None);
        assert_eq!(Store::Unreadable("why".to_owned()).phone_secret_key(), None);
    }

    /// A folder holding a copy of the store Electron 43 wrote, which has no MCP sign-in key and no cloud computer sign-in.
    fn copied_store(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("omb-shell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(
            Path::new(VECTORS).join("credentials.bin"),
            folder.join("credentials.bin"),
        )
        .unwrap();
        folder
    }

    #[test]
    fn gives_a_store_that_has_none_a_key_for_mcp_sign_ins_once() {
        let folder = copied_store("sign-in-key");
        let key = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU="; // 32 bytes
        let mut keys = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        keys.ensure_sign_in_key(|| key.to_owned());
        assert!(!keys.sign_ins_locked);
        assert_eq!(
            value(&keys.store.server_env(false), "OMB_MCP_SIGN_IN_KEY").as_deref(),
            Some(key)
        );
        // the next start finds it and makes no other
        let mut again = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        again.ensure_sign_in_key(|| panic!("a second key was made"));
        assert_eq!(
            value(&again.store.server_env(false), "OMB_MCP_SIGN_IN_KEY").as_deref(),
            Some(key)
        );
        assert!(value(&again.store.server_env(false), "OMB_OPENAI_API_KEY").is_some());
    }

    #[test]
    fn makes_no_store_and_no_key_where_there_is_no_store_or_it_cannot_be_read() {
        let folder =
            std::env::temp_dir().join(format!("omb-shell-no-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut absent = super::Keys::open(&folder, || panic!("asked for the key"));
        absent.ensure_sign_in_key(|| panic!("a key was made"));
        assert!(!folder.join("credentials.bin").exists());
        assert_eq!(
            value(
                &absent.store.server_env(absent.sign_ins_locked),
                "OMB_MCP_SIGN_IN_KEY"
            ),
            None
        );

        let locked = copied_store("unreadable");
        let stored = std::fs::read(locked.join("credentials.bin")).unwrap();
        let mut unreadable = super::Keys::open(&locked, || Err("refused".to_owned()));
        unreadable.ensure_sign_in_key(|| panic!("a key was made"));
        assert_eq!(
            std::fs::read(locked.join("credentials.bin")).unwrap(),
            stored
        );
        assert_eq!(
            value(
                &unreadable.store.server_env(unreadable.sign_ins_locked),
                "OMB_MCP_SIGN_IN_KEY"
            )
            .as_deref(),
            Some("")
        );
    }

    #[test]
    fn a_store_that_could_not_take_the_sign_in_key_keeps_sign_ins_off_disk() {
        let folder = copied_store("unwritable");
        let mut keys = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        // the store's file cannot be replaced: a folder stands where its temporary file goes
        std::fs::create_dir(folder.join(format!("credentials.bin.{}.tmp", std::process::id())))
            .unwrap();
        keys.ensure_sign_in_key(|| "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU=".to_owned());
        assert!(keys.sign_ins_locked);
        assert_eq!(
            value(
                &keys.store.server_env(keys.sign_ins_locked),
                "OMB_MCP_SIGN_IN_KEY"
            )
            .as_deref(),
            Some("")
        );
    }

    #[test]
    fn keeps_and_forgets_the_cloud_computer_sign_in() {
        let folder = copied_store("boat");
        let mut keys = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        assert_eq!(keys.store.boat_sign_in(), None);
        keys.keep_boat_sign_in(Some("{\"refresh\":\"r\"}"), || panic!("the key is held"))
            .unwrap();
        assert_eq!(
            keys.store.boat_sign_in().as_deref(),
            Some("{\"refresh\":\"r\"}")
        );
        let reopened = super::Keys::open(&folder, || Ok(PASSWORD.to_vec()));
        assert_eq!(
            reopened.store.boat_sign_in().as_deref(),
            Some("{\"refresh\":\"r\"}")
        );
        assert!(value(&reopened.store.server_env(false), "OMB_OPENAI_API_KEY").is_some());
        keys.keep_boat_sign_in(None, || panic!("the key is held"))
            .unwrap();
        assert_eq!(
            super::Keys::open(&folder, || Ok(PASSWORD.to_vec()))
                .store
                .boat_sign_in(),
            None
        );

        let mut unreadable = super::Keys::open(&copied_store("boat-unreadable"), || {
            Err("refused".to_owned())
        });
        assert!(
            unreadable
                .keep_boat_sign_in(Some("x"), || panic!("not asked"))
                .is_err()
        );
    }

    #[test]
    fn the_server_can_wake_phones_only_while_signed_in() {
        let credential = format!("omb_install_{}.{}", "a".repeat(22), "b".repeat(43));
        let access = |saved: serde_json::Value| {
            holding(saved).phone_push_access("https://accounts.test")["access"].clone()
        };
        assert_eq!(
            access(
                json!({ "companionInstallationCredential": credential, "companionAccountToken": "x" })
            ),
            json!({ "controlPlane": "https://accounts.test", "credential": credential })
        );
        for none in [
            json!({}),
            json!({ "companionInstallationCredential": "omb_install_short" }),
            json!({ "companionInstallationCredential": credential, "companionAccountCleanupPending": true }),
        ] {
            assert_eq!(access(none), json!(null));
        }
    }

    #[test]
    fn older_phones_are_told_of_only_once_the_address_is_gone() {
        let gone = json!({ "companionTunnelRetired": true, "companionAccountEmail": "a@b.test" });
        assert!(holding(gone.clone()).older_phones_lost_their_way());
        for (field, value) in [
            ("companionTunnelRetired", json!(false)),
            ("companionAccountEmail", json!("")),
            ("managedCompanionEndpointUrl", json!("https://a.test")),
        ] {
            let mut saved = gone.clone();
            saved[field] = value;
            assert!(!holding(saved).older_phones_lost_their_way(), "{field}");
        }
    }

    #[test]
    fn hands_the_server_what_the_store_holds() {
        let store = Store::open(Path::new(VECTORS), || Ok(PASSWORD.to_vec()));
        let env = store.server_env(false);
        assert_eq!(value(&env, "OMB_CREDENTIAL_STORE").as_deref(), Some("ok"));
        assert_eq!(
            value(&env, "COMPOSIO_API_KEY").as_deref(),
            Some("probe-composio")
        );
        assert!(value(&env, "OMB_OPENAI_API_KEY").is_some_and(|key| !key.is_empty()));
        assert_eq!(value(&env, "OMB_MISTRAL_API_KEY"), None);
        assert_eq!(value(&env, "OMB_BOAT_SIGN_IN").as_deref(), Some(""));
        assert_eq!(value(&env, "OMB_MCP_SIGN_IN_KEY"), None);
    }

    #[test]
    fn a_store_it_cannot_open_is_not_an_empty_one() {
        let refused = Store::open(Path::new(VECTORS), || Err("refused".to_owned()));
        let env = refused.server_env(false);
        assert_eq!(
            value(&env, "OMB_CREDENTIAL_STORE").as_deref(),
            Some("unavailable")
        );
        assert_eq!(value(&env, "OMB_MCP_SIGN_IN_KEY").as_deref(), Some(""));
        assert_eq!(value(&env, "OMB_OPENAI_API_KEY"), None);

        let wrong = Store::open(Path::new(VECTORS), || Ok(b"another key".to_vec()));
        assert!(matches!(wrong, Store::Unreadable(_)));

        let absent = Store::open(Path::new("/nonexistent"), || panic!("asked for the key"));
        let env = absent.server_env(false);
        assert_eq!(value(&env, "OMB_CREDENTIAL_STORE").as_deref(), Some("ok"));
        assert_eq!(value(&env, "OMB_MCP_SIGN_IN_KEY"), None);
    }
}
