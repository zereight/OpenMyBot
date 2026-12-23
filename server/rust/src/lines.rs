//! The lines this server writes for a person to read, in the language of the app on this computer
//! (server/server-lines.ts and server/host/person-languages.ts). The words are copied from src/locales by
//! server/lines-vectors.test.ts.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use serde_json::Value;

use crate::stored;

static PACKS: LazyLock<HashMap<String, HashMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("lines.json")).expect("the file is part of this program")
});

/// The language of a computer's one person; English while none is known.
pub fn language(data: &Path) -> String {
    let read = |name| {
        let text = stored::read(data, name).ok().flatten()?;
        stored::lossy::<Value>(&text).ok()
    };
    let known = |value: &Value| value.as_str().map(str::to_owned);
    read("person-languages.json")
        .and_then(|kept| known(&kept["people"]["this-computer"]["language"]))
        .or_else(|| read("config.json").and_then(|config| known(&config["language"])))
        .unwrap_or_else(|| "en".to_owned())
}

/// The line in `language`, with each `{name}` filled.
pub fn line(language: &str, key: &str, filled: &[(&str, &str)]) -> String {
    let mut wanted = language.trim().to_lowercase();
    let pack = loop {
        let named = match &*wanted {
            "pt" => "pt-br",
            "zh-hant" | "zh-hk" | "zh-mo" => "zh-tw",
            other => other,
        };
        if let Some(pack) = PACKS.get(named) {
            break pack;
        }
        match wanted.rfind('-') {
            Some(at) => wanted.truncate(at),
            None => break &PACKS["en"],
        }
    };
    let words = pack.get(key).or_else(|| PACKS["en"].get(key));
    let filled = |name: &str| {
        let (_, value) = filled.iter().find(|(filled, _)| *filled == name)?;
        Some((*value).to_owned())
    };
    fill(words.expect("every line is in the English pack"), filled)
}

/// `template` with each `{name}` that `filled` knows.
pub fn fill(template: &str, filled: impl Fn(&str) -> Option<String>) -> String {
    let (mut rest, mut said) = (template, String::new());
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}').unwrap_or((after, ""));
        said.push_str(before);
        said.push_str(&filled(name).unwrap_or_else(|| format!("{{{name}}}")));
        rest = after;
    }
    said + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reads_in_the_nearest_language_there_is() {
        let done = |language| line(language, "server.notify.done", &[("who", "{who} Ada")]);
        assert_eq!(done("en-GB"), "{who} Ada finished");
        assert_eq!(done("ko"), "{who} Ada이(가) 작업을 마쳤어요");
        assert_eq!(done("tlh"), done("en"));
    }
}
