use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Ask {
    name: Option<String>,
}

/// The note another bot's words arrive under, as src/lib/peer-message.ts reads it.
static NOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\[(?:From @([^·\]]+?) \(bot\) · (?:message|assignment) · |(?:Message from|Delegated by|Thread opened by) @([^,\]]+), another bot in this OpenMyBot workspace)[^\]]*\]",
    )
    .expect("the pattern is fixed")
});

/// Whether a user-role line holds another bot's words rather than the person's.
pub fn wrote(ask: Option<&Ask>, text: &str) -> bool {
    match ask.and_then(|ask| ask.name.as_deref()) {
        Some(name) => !name.is_empty(),
        None => NOTE.captures(text).is_some_and(|note| {
            note.get(1)
                .or(note.get(2))
                .is_some_and(|name| !name.as_str().trim().is_empty())
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bots_note_is_not_the_persons_words() {
        for note in [
            "[From @Bot A (bot) · message · on their behalf]\nhi",
            "[From @Bot (bot) · assignment · x] hi",
            "[Message from @Bot, another bot in this OpenMyBot workspace] hi",
        ] {
            assert!(wrote(None, note), "{note}");
        }
        for own in [
            "hi",
            "",
            "x [From @Bot (bot) · message · x]",
            "[From @Bot (bot) · note · x]",
            "[From @ (bot) · message · x",
        ] {
            assert!(!wrote(None, own), "{own}");
        }
        assert!(wrote(
            Some(&Ask {
                name: Some("Bot".into())
            }),
            "hi"
        ));
        assert!(!wrote(Some(&Ask { name: None }), "hi"));
    }
}
