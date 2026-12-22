use std::{fs, io, path::PathBuf};

use serde_json::{Map, Value, json};

/// `desktop-prefs.json` in the desktop app's own folder: what the person chose for this computer's app rather than a
/// page of it. Fields this shell does not know are kept.
#[derive(Clone)]
pub struct Prefs(PathBuf);

impl Prefs {
    pub fn of(user_data: &std::path::Path) -> Self {
        Self(user_data.join("desktop-prefs.json"))
    }

    fn read(&self) -> Map<String, Value> {
        match fs::read(&self.0).map(|saved| serde_json::from_slice(&saved)) {
            Ok(Ok(Value::Object(saved))) => saved,
            _ => Map::new(),
        }
    }

    fn write(&self, saved: Map<String, Value>) -> io::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let temporary = self.0.with_extension(format!("{}.tmp", std::process::id()));
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| file.write_all(Value::Object(saved).to_string().as_bytes()))
            .and_then(|()| fs::rename(&temporary, &self.0))
    }

    /// What the page reads before it draws: the usage-data choice and its id, and the language; null where none is saved.
    pub fn for_the_page(&self) -> Value {
        let saved = self.read();
        let field = |name: &str, sound: fn(&Value) -> bool| {
            saved.get(name).filter(|value| sound(value)).cloned()
        };
        let analytics = field("analytics", Value::is_boolean);
        let id = field("analyticsId", Value::is_string).filter(|_| analytics != Some(json!(false)));
        json!({
            "analytics": analytics, "analyticsId": id,
            "language": field("language", |language| language.as_str().is_some_and(is_language)),
        })
    }

    pub fn usage_data_refused(&self) -> bool {
        self.read().get("analytics") == Some(&json!(false))
    }

    /// Turning usage data off forgets the id it was sent under.
    pub fn choose_usage_data(&self, on: bool) -> io::Result<()> {
        let mut saved = self.read();
        saved.insert("analytics".to_owned(), json!(on));
        if !on {
            saved.remove("analyticsId");
        }
        self.write(saved)
    }

    /// False for what is not a language.
    pub fn choose_language(&self, language: &str) -> io::Result<bool> {
        if !is_language(language) {
            return Ok(false);
        }
        let mut saved = self.read();
        saved.insert("language".to_owned(), json!(language));
        self.write(saved).map(|()| true)
    }

    pub fn notices(&self) -> Value {
        json!({ "seen": self.read().get("seen").filter(|seen| seen.is_array()).cloned().unwrap_or(json!([])), "cloud": false })
    }

    pub fn notice_seen(&self, id: &str) -> io::Result<()> {
        let sound = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':'));
        let mut saved = self.read();
        let seen = saved.entry("seen").or_insert_with(|| json!([]));
        let Some(seen) = seen.as_array_mut().filter(|_| sound) else {
            return Ok(());
        };
        if seen.iter().any(|known| known == id) {
            return Ok(());
        }
        seen.push(json!(id));
        self.write(saved)
    }
}

/// "" is a choice too: follow the system.
fn is_language(language: &str) -> bool {
    let mut parts = language.split('-');
    let first = parts.next().unwrap_or_default();
    language.is_empty()
        || (language.len() <= 24
            && (2..=3).contains(&first.len())
            && first.bytes().all(|byte| byte.is_ascii_alphabetic())
            && language.split('-').count() <= 3
            && parts.all(|part| {
                (2..=8).contains(&part.len())
                    && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
            }))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Prefs, is_language};

    #[test]
    fn keeps_a_refusal_to_share_usage_data_and_what_it_does_not_know() {
        let folder = std::env::temp_dir().join(format!("omb-shell-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("desktop-prefs.json");
        let _ = std::fs::remove_file(&file);
        let prefs = Prefs::of(&folder);
        assert_eq!(
            prefs.for_the_page(),
            json!({ "analytics": null, "analyticsId": null, "language": null })
        );
        assert!(!prefs.usage_data_refused());
        std::fs::write(
            &file,
            r#"{"analytics":true,"analyticsId":"i","quickAsks":{"a":1},"seen":["x"]}"#,
        )
        .unwrap();
        assert_eq!(prefs.for_the_page()["analyticsId"], "i");
        prefs.choose_usage_data(false).unwrap();
        assert!(prefs.usage_data_refused());
        assert!(prefs.choose_language("pt-br").unwrap());
        assert!(!prefs.choose_language("../en").unwrap());
        prefs.notice_seen("whats-new-2026-12").unwrap();
        prefs.notice_seen("x").unwrap();
        prefs.notice_seen("no spaces").unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({ "analytics": false, "quickAsks": { "a": 1 }, "seen": ["x", "whats-new-2026-12"], "language": "pt-br" })
        );
    }

    #[test]
    fn knows_a_language_tag() {
        for tag in ["", "ko", "pt-br", "zh-Hant-TW"] {
            assert!(is_language(tag), "{tag}");
        }
        for odd in ["k", "korean", "ko-", "ko-x", "a/b", "zh-hant-tw-more"] {
            assert!(!is_language(odd), "{odd}");
        }
    }
}
