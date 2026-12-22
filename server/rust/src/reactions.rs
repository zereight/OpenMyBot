//! Which reaction a person meant (packages/phone-protocol/src/reactions.ts).

use std::sync::LazyLock;

use regress::Regex;

const REACTIONS: [&str; 6] = ["👍", "👎", "❤️", "😂", "🎉", "👀"];
/// The one a bot takes as the person's answer, and the one that answers only an open card.
pub const YES: &str = REACTIONS[0];
pub const NO: &str = REACTIONS[1];

pub fn all() -> String {
    REACTIONS.join(" ")
}

/// The emoji in any skin tone or presentation, or Slack's name for it.
pub fn meant(raw: &str) -> Option<&'static str> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^:?([a-z0-9_+-]+)(?:::skin-tone-[2-6])?:?$").expect("the pattern is fixed")
    });
    if raw.encode_utf16().count() > 64 {
        return None;
    }
    let value = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let lower = value.to_lowercase();
    if let Some(name) = NAME.find(&lower).and_then(|found| found.group(1)) {
        let at = match &lower[name] {
            "+1" | "thumbsup" => 0,
            "-1" | "thumbsdown" => 1,
            "heart" => 2,
            "joy" => 3,
            "tada" => 4,
            "eyes" => 5,
            _ => return None,
        };
        return Some(REACTIONS[at]);
    }
    let bare = |text: &str| -> String {
        let variant = |c: &char| matches!(c, '\u{1f3fb}'..='\u{1f3ff}' | '\u{fe0f}');
        text.chars().filter(|c| !variant(c)).collect()
    };
    let value = bare(value);
    REACTIONS
        .into_iter()
        .find(|reaction| bare(reaction) == value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_emoji_is_known_in_every_form_it_comes_in() {
        for (raw, reaction) in [
            ("👍🏽", Some("👍")),
            (" ❤ ", Some("❤️")),
            (":+1:", Some("👍")),
            (":thumbsdown::skin-tone-3:", Some("👎")),
            ("Tada", Some("🎉")),
            (":skull:", None),
            ("🔥", None),
            ("", None),
            ("👍👍", None),
        ] {
            assert_eq!(meant(raw), reaction, "{raw}");
        }
        assert_eq!(meant(&format!("{}👀", " ".repeat(63))), None);
    }
}
