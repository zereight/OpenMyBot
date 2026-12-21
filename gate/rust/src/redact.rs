use std::ops::Range;
use std::sync::LazyLock;

use regress::{Match, Regex};

use crate::json::utf16_len;

const KEY_PREFIXES: [&str; 22] = [
    r"\bom[dg]_[A-Za-z0-9_-]{43}(?![A-Za-z0-9_-])",
    r"\bsk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_-]{16,}",
    r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
    r"\bxai-[A-Za-z0-9_-]{20,}",
    r"\bgsk_[A-Za-z0-9]{40,}",
    r"\bcsk-[A-Za-z0-9]{32,}",
    r"\bLLM\|\d{6,}\|[A-Za-z0-9_-]{16,}",
    r"\bhf_[A-Za-z0-9]{30,}",
    r"\bpypi-AgE[A-Za-z0-9_-]{82,}",
    r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}",
    r"\bgithub_pat_[A-Za-z0-9_]{20,}",
    r"\bgl(?:pat|dt|rtr?)-[A-Za-z0-9_-]{20,}(?:\.[A-Za-z0-9_-]+)*",
    r"\bxox[abposr]-[A-Za-z0-9-]{20,}",
    r"\bxapp-\d-[A-Za-z0-9-]{20,}",
    r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
    r"\bAIza[0-9A-Za-z_-]{30,}",
    r"\bnpm_[A-Za-z0-9]{20,}",
    r"\bntn_[A-Za-z0-9]{46}(?![A-Za-z0-9_-])",
    r"\bpplx-[A-Za-z0-9]{48}(?![A-Za-z0-9_-])",
    r"\bwhsec_[A-Za-z0-9_-]{20,}",
    r"\bSG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}(?![A-Za-z0-9_-])",
    r"\bbak_[A-Za-z0-9_-]{20,}",
];

struct Patterns {
    key_prefixes: Vec<Regex>,
    pem_begin: Regex,
    pem_end: Regex,
    bearer: Regex,
    basic_auth: Regex,
    key_value: Regex,
    key_suffix_assignment: Regex,
    secret_flag: Regex,
    url_userinfo: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let plain = |source: &str| Regex::new(source).expect("a redaction pattern compiles");
    let any_case = |source: &str| plain(&ascii_any_case(source));
    Patterns {
        key_prefixes: KEY_PREFIXES.iter().map(|source| plain(source)).collect(),
        pem_begin: plain("-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        pem_end: plain("-----END [A-Z ]*PRIVATE KEY-----"),
        bearer: plain(r"(\bBearer\s+)([A-Za-z0-9._~+/=-]{12,})"),
        basic_auth: any_case(
            r#"(\bAuthorization["']?\s*[:=]\s*["']?Basic\s+)([A-Za-z0-9+/]{4,}={0,2})(?![A-Za-z0-9._~+/=-])"#,
        ),
        key_value: any_case(
            r#"(?<![A-Za-z0-9])((?:api[_-]?key|apikey|secret|token|password|passwd|authorization|auth[_-]?token|access[_-]?key|private[_-]?key)s?)(["']?\s*[=:]\s*)(["']?)([A-Za-z0-9._~+/=-]{8,})\3"#,
        ),
        key_suffix_assignment: any_case(
            r#"(?<=[A-Za-z0-9_-])([_-]key)s?(=)(["']?)([A-Za-z0-9._~+/=-]+)\3"#,
        ),
        secret_flag: any_case(
            r#"(--(?:token|password|passwd|api-key|apikey|secret|access-key|auth-token)(?:=|\s+))(["']?)(?!-)([A-Za-z0-9._~+/=-]+)\2"#,
        ),
        url_userinfo: any_case(
            r#"([A-Za-z][A-Za-z0-9+.-]{0,31}:\/\/[^\s/:@'"]+:)([^\s/@'"«»]+)(@)"#,
        ),
    }
});

fn ascii_any_case(source: &str) -> String {
    let mut out = String::new();
    let mut in_class = false;
    let mut escaped = false;
    for ch in source.chars() {
        if !escaped && !in_class && ch.is_ascii_alphabetic() {
            out.extend(['[', ch.to_ascii_lowercase(), ch.to_ascii_uppercase(), ']']);
            continue;
        }
        in_class = match ch {
            '[' if !escaped => true,
            ']' if !escaped => false,
            _ => in_class,
        };
        escaped = !escaped && ch == '\\';
        out.push(ch);
    }
    out
}

fn piece(text: &str, range: Range<usize>) -> &str {
    text.get(range).unwrap_or_default()
}

fn mask(value: &str) -> String {
    let already_masked = value
        .strip_prefix("«redacted ")
        .and_then(|rest| rest.strip_suffix(" chars»"))
        .is_some_and(|count| !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()));
    if already_masked {
        value.to_owned()
    } else {
        format!("«redacted {} chars»", utf16_len(value))
    }
}

fn replace_each(text: &str, regex: &Regex, rewritten: impl Fn(&Match) -> String) -> String {
    let mut out = String::new();
    let mut last = 0;
    for found in regex.find_iter(text) {
        out.push_str(piece(text, last..found.start()));
        out.push_str(&rewritten(&found));
        last = found.end();
    }
    if last == 0 {
        return text.to_owned();
    }
    out.push_str(piece(text, last..text.len()));
    out
}

fn groups<'a>(text: &'a str, found: &'a Match) -> impl Fn(usize) -> &'a str {
    move |index| piece(text, found.group(index).unwrap_or_default())
}

fn is_jwt_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn run_end(bytes: &[u8], from: usize) -> usize {
    from + bytes
        .get(from..)
        .unwrap_or_default()
        .iter()
        .take_while(|byte| is_jwt_byte(**byte))
        .count()
}

fn jwt_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(offset) = piece(text, from..text.len()).find("eyJ") {
        let at = from + offset;
        let after_word = at > 0
            && bytes
                .get(at - 1)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
        if after_word {
            from = at + 1;
            continue;
        }
        let first = run_end(bytes, at);
        if first - at - 3 < 8 || bytes.get(first) != Some(&b'.') {
            from = first.max(at + 1);
            continue;
        }
        let second = run_end(bytes, first + 1);
        if second - first - 1 < 8 || bytes.get(second) != Some(&b'.') {
            from = first;
            continue;
        }
        let mut third = run_end(bytes, second + 1);
        while third > second + 1 && bytes.get(third - 1) == Some(&b'-') {
            third -= 1;
        }
        if third - second - 1 < 8 {
            from = first;
            continue;
        }
        spans.push(at..third);
        from = third;
    }
    spans
}

fn mask_spans(text: &str, spans: Vec<Range<usize>>) -> String {
    let mut out = String::new();
    let mut last = 0;
    for span in spans {
        out.push_str(piece(text, last..span.start));
        out.push_str(&mask(piece(text, span.clone())));
        last = span.end;
    }
    if last == 0 {
        return text.to_owned();
    }
    out.push_str(piece(text, last..text.len()));
    out
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn mask_pem_blocks(text: &str, patterns: &Patterns) -> String {
    let mut out = String::new();
    let mut last = 0;
    while let Some(begin) = patterns.pem_begin.find_from(text, last).next() {
        let Some(end) = patterns.pem_end.find_from(text, begin.end()).next() else {
            break;
        };
        out.push_str(piece(text, last..begin.end()));
        out.push('\n');
        out.push_str(&mask(
            piece(text, begin.end()..end.start()).trim_matches(is_js_space),
        ));
        out.push('\n');
        out.push_str(piece(text, end.range()));
        last = end.end();
    }
    if last == 0 {
        return text.to_owned();
    }
    out.push_str(piece(text, last..text.len()));
    out
}

pub fn redact_secrets_in_text(text: &str) -> String {
    if utf16_len(text) < 8 {
        return text.to_owned();
    }
    let patterns = &*PATTERNS;
    let mut out = mask_pem_blocks(text, patterns);
    for regex in &patterns.key_prefixes {
        out = replace_each(&out, regex, |found| mask(piece(&out, found.range())));
    }
    out = mask_spans(&out, jwt_spans(&out));
    out = replace_each(&out, &patterns.bearer, |found| {
        let part = groups(&out, found);
        format!("{}{}", part(1), mask(part(2)))
    });
    out = replace_each(&out, &patterns.basic_auth, |found| {
        let part = groups(&out, found);
        format!("{}{}", part(1), mask(part(2)))
    });
    let assignment = |text: &str, found: &Match| {
        let part = groups(text, found);
        format!(
            "{}{}{}{}{}",
            part(1),
            part(2),
            part(3),
            mask(part(4)),
            part(3)
        )
    };
    out = replace_each(&out, &patterns.key_value, |found| assignment(&out, found));
    out = replace_each(&out, &patterns.key_suffix_assignment, |found| {
        assignment(&out, found)
    });
    out = replace_each(&out, &patterns.secret_flag, |found| {
        let part = groups(&out, found);
        format!("{}{}{}{}", part(1), part(2), mask(part(3)), part(2))
    });
    replace_each(&out, &patterns.url_userinfo, |found| {
        let part = groups(&out, found);
        format!("{}{}{}", part(1), mask(part(2)), part(3))
    })
}
