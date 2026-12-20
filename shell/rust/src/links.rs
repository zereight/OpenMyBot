use url::Url;

pub fn external_web_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let web = matches!(url.scheme(), "http" | "https");
    let bare = url.username().is_empty() && url.password().is_none();
    (web && bare && url.host().is_some()).then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::external_web_url;

    #[test]
    fn web_addresses_open() {
        assert_eq!(
            external_web_url("https://example.com/a?b=1#c").as_deref(),
            Some("https://example.com/a?b=1#c")
        );
        assert_eq!(
            external_web_url("http://127.0.0.1:8799/pair").as_deref(),
            Some("http://127.0.0.1:8799/pair")
        );
    }

    #[test]
    fn everything_else_is_refused() {
        for raw in [
            "javascript:alert(1)",
            "data:text/html,<p>x</p>",
            "file:///etc/passwd",
            "mailto:a@example.com",
            "obsidian://open?vault=x",
            "https://user:secret@example.com/",
            "https://user@example.com/",
            "-a Calculator",
            "/relative/path",
            "",
        ] {
            assert_eq!(external_web_url(raw), None, "{raw}");
        }
    }
}
