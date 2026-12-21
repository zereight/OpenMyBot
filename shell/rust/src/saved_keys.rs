use std::{io, path::Path};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value};

use crate::safe_storage;

const FILE: &str = "credentials.bin";
const MCP_SIGN_IN_KEY: &str = "OMB_MCP_SIGN_IN_KEY";
const BOAT_SIGN_IN: &str = "OMB_BOAT_SIGN_IN";

pub const NEVER_INHERITED: [&str; 3] = [MCP_SIGN_IN_KEY, BOAT_SIGN_IN, "OMB_COMPOSIO_BROKER_TOKEN"];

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

pub enum Store {
    Empty,
    Read(Map<String, Value>),
    Unreadable(String),
}

impl Store {
    pub fn open(user_data: &Path, password: impl FnOnce() -> Result<Vec<u8>, String>) -> Self {
        let stored = match std::fs::read(user_data.join(FILE)) {
            Ok(stored) => stored,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::Empty,
            Err(error) => return Self::Unreadable(error.to_string()),
        };
        let opened = password()
            .and_then(|password| safe_storage::decrypt(&password, &stored).map_err(str::to_owned));
        match opened.map(|text| serde_json::from_str(&text)) {
            Ok(Ok(Value::Object(saved))) => Self::Read(saved),
            Ok(_) => Self::Unreadable("the store is not a list of saved keys".to_owned()),
            Err(why) => Self::Unreadable(why),
        }
    }

    fn saved(&self, name: &str) -> Option<&str> {
        let Self::Read(saved) = self else { return None };
        saved.get(name)?.as_str().filter(|value| !value.is_empty())
    }

    pub fn boat_sign_in(&self) -> Option<String> {
        self.saved("boatSignIn").map(str::to_owned)
    }

    pub fn server_env(&self) -> Vec<(&'static str, String)> {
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
            .filter(|key| STANDARD.decode(key).is_ok_and(|key| key.len() == 32));
        match (self, seal) {
            (_, Some(key)) => env.push((MCP_SIGN_IN_KEY, key.to_owned())),
            (Self::Unreadable(_), None) => env.push((MCP_SIGN_IN_KEY, String::new())),
            _ => {}
        }
        env
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Store, WORKSPACE_KEYS};

    const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/electron-43");
    const PASSWORD: &[u8] = include_bytes!("../tests/vectors/electron-43/password");

    fn value(env: &[(&'static str, String)], name: &str) -> Option<String> {
        env.iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| value.clone())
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
    fn hands_the_server_what_the_store_holds() {
        let store = Store::open(Path::new(VECTORS), || Ok(PASSWORD.to_vec()));
        let env = store.server_env();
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
        let env = refused.server_env();
        assert_eq!(
            value(&env, "OMB_CREDENTIAL_STORE").as_deref(),
            Some("unavailable")
        );
        assert_eq!(value(&env, "OMB_MCP_SIGN_IN_KEY").as_deref(), Some(""));
        assert_eq!(value(&env, "OMB_OPENAI_API_KEY"), None);

        let wrong = Store::open(Path::new(VECTORS), || Ok(b"another key".to_vec()));
        assert!(matches!(wrong, Store::Unreadable(_)));

        let absent = Store::open(Path::new("/nonexistent"), || panic!("asked for the key"));
        let env = absent.server_env();
        assert_eq!(value(&env, "OMB_CREDENTIAL_STORE").as_deref(), Some("ok"));
        assert_eq!(value(&env, "OMB_MCP_SIGN_IN_KEY"), None);
    }
}
