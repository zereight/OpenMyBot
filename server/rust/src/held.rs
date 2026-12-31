//! The values the Node server masks by value: every saved login and secret in the Vault (`secretValuesFor` and
//! `secretForms` in server/vault-store.ts). Security: all of them are masked whoever they are kept to, and a Vault
//! this server cannot read whole runs no turn. The Vault is only read.

use std::path::Path;

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use omb_gate::json::utf16_len;
use omb_gate::redact::redact_secrets_in_text;
use serde::Deserialize;
use serde::de::IgnoredAny;
use sha2::{Digest, Sha256};

const LOGINS: &str = "logins.json.enc";
const KEY: &str = "logins-key";
const MASK: &str = "••••••";
const SHORTEST: usize = 4;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Vault {
    #[serde(rename = "version")]
    _version: u8,
    logins: Vec<Login>,
    #[serde(default)]
    secrets: Vec<Secret>,
    one_password: Option<Token>,
    bitwarden: Option<Bitwarden>,
    bitwarden_secrets: Option<AccessToken>,
    #[serde(default)]
    github: std::collections::HashMap<String, Token>,
    #[serde(rename = "onePasswordGrants")]
    _one_password_grants: Option<IgnoredAny>,
    #[serde(rename = "onePasswordItemGrants")]
    _one_password_item_grants: Option<IgnoredAny>,
    #[serde(rename = "mcpKeys")]
    _mcp_keys: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Login {
    password: String,
    totp: Option<Totp>,
}

#[derive(Deserialize)]
struct Totp {
    secret: String,
}

#[derive(Deserialize)]
struct Secret {
    value: String,
}

#[derive(Deserialize)]
struct Token {
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bitwarden {
    client_secret: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessToken {
    access_token: String,
}

/// Longest first, so a value that contains another is masked whole.
#[derive(Clone, Default)]
pub struct Held(Vec<String>);

fn percent(value: &str, kept: &str, space: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || kept.as_bytes().contains(&byte) {
            out.push(byte.into());
        } else if byte == b' ' {
            out.push_str(space);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `encodeURIComponent`.
pub fn uri_component(value: &str) -> String {
    percent(value, "-_.!~*'()", "%20")
}

fn forms(value: &str) -> [String; 6] {
    let quoted = serde_json::Value::from(value).to_string();
    let html = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    [
        value.to_owned(),
        quoted[1..quoted.len() - 1].to_owned(),
        html,
        uri_component(value),
        percent(value, "-_.!~*'()", "+"),
        percent(value, "*-._", "+"),
    ]
}

fn open(data: &Path) -> Result<Option<Vault>, String> {
    let why = |what: &str| format!("{LOGINS} {what}, so its secrets cannot be masked");
    let sealed = match std::fs::read(data.join(LOGINS)) {
        Ok(sealed) => sealed,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(why("cannot be read")),
    };
    let key = std::fs::read_to_string(data.join(KEY)).map_err(|_| why("has no key"))?;
    let key = Sha256::digest(key.trim().as_bytes());
    let key = UnboundKey::new(&AES_256_GCM, &key).map_err(|_| why("has no key"))?;
    let (nonce, body) = sealed.split_at_checked(12).ok_or(why("is cut short"))?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| why("is cut short"))?;
    let mut body = body.to_vec();
    let text = LessSafeKey::new(key)
        .open_in_place(nonce, Aad::empty(), &mut body)
        .map_err(|_| why("does not open with its key"))?;
    // The parser's own message can quote a value.
    serde_json::from_slice(text)
        .map(Some)
        .map_err(|_| why("has a shape omb-server does not know"))
}

impl Held {
    pub fn read(data: &Path) -> Result<Self, String> {
        let Some(vault) = open(data)? else {
            return Ok(Self::default());
        };
        let mut values = Vec::new();
        for login in vault.logins {
            values.push(login.password);
            values.extend(login.totp.map(|totp| totp.secret));
        }
        values.extend(vault.secrets.into_iter().map(|secret| secret.value));
        values.extend(vault.github.into_values().map(|saved| saved.token));
        values.extend(vault.one_password.map(|saved| saved.token));
        if let Some(saved) = vault.bitwarden {
            values.extend([saved.client_secret, saved.password]);
        }
        values.extend(vault.bitwarden_secrets.map(|saved| saved.access_token));
        let mut held: Vec<String> = values.iter().flat_map(|value| forms(value)).collect();
        held.retain(|form| utf16_len(form) >= SHORTEST);
        held.sort_by(|a, b| utf16_len(b).cmp(&utf16_len(a)).then_with(|| a.cmp(b)));
        held.dedup();
        Ok(Self(held))
    }

    /// Held values by value, then anything shaped like a credential.
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for form in &self.0 {
            if out.contains(form.as_str()) {
                out = out.replace(form.as_str(), MASK);
            }
        }
        redact_secrets_in_text(&out)
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::Value;

    use super::*;

    fn folder(vectors: &Value) -> std::path::PathBuf {
        let data = std::env::temp_dir().join(format!("omb-vault-{}", crate::engine::uuid()));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(KEY), vectors["key"].as_str().unwrap()).unwrap();
        let sealed = STANDARD
            .decode(vectors["sealed"].as_str().unwrap())
            .unwrap();
        std::fs::write(data.join(LOGINS), sealed).unwrap();
        data
    }

    fn vectors() -> Value {
        serde_json::from_str(include_str!("held.vectors.json")).expect("the vectors are JSON")
    }

    #[test]
    fn masks_what_the_node_server_saved() {
        let vectors = vectors();
        let data = folder(&vectors);
        let held = Held::read(&data).unwrap();
        for case in vectors["texts"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(
                held.redact(input),
                case["redacted"].as_str().unwrap(),
                "{input}"
            );
        }
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_vault_it_cannot_read_is_an_error() {
        let data = folder(&vectors());
        std::fs::write(data.join(KEY), "0".repeat(64)).unwrap();
        assert!(Held::read(&data).is_err());
        std::fs::remove_file(data.join(KEY)).unwrap();
        assert!(Held::read(&data).is_err());
        std::fs::remove_file(data.join(LOGINS)).unwrap();
        assert!(Held::read(&data).unwrap().0.is_empty());
        std::fs::remove_dir_all(data).unwrap();
    }
}
