//! The indexed form of text with CJK in it (server/cjk-search.ts): a mark the tokenizer splits on, between each CJK
//! character and the letter or digit beside it.

use std::sync::LazyLock;

use regress::Regex;

const CJK: &str = r"\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\u30fc\uff70\uff9e\uff9f";
const MARK: char = '\u{200b}';

pub fn search_text(text: &str) -> Option<String> {
    static ANY: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("[{CJK}]")));
    static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
        pattern(&format!(
            r"(?<=[{CJK}])(?=[\p{{L}}\p{{N}}])|(?<=[\p{{L}}\p{{N}}])(?=[{CJK}])"
        ))
    });
    ANY.find(text)?;
    let mut marked = String::with_capacity(text.len() * 2);
    let mut from = 0;
    for found in BOUNDARY.find_iter(text) {
        marked.push_str(&text[from..found.start()]);
        marked.push(MARK);
        from = found.start();
    }
    marked.push_str(&text[from..]);
    Some(marked)
}

/// One word as a search takes it.
pub fn phrase(word: &str) -> String {
    format!("\"{}\"", search_text(word).as_deref().unwrap_or(word))
}

fn pattern(source: &str) -> Regex {
    Regex::with_flags(source, "u").expect("the pattern is fixed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cjk_character_is_marked_off_as_node_marks_it() {
        assert_eq!(search_text("plain words"), None);
        assert_eq!(
            search_text("가a").as_deref(),
            None,
            "Hangul is indexed as written"
        );
        assert_eq!(
            search_text("a漢字1 ok").as_deref(),
            Some("a\u{200b}漢\u{200b}字\u{200b}1 ok")
        );
    }
}
