use std::time::{Duration, Instant};

use omb_gate::redact::redact_secrets_in_text;

const MB: usize = 1_048_576;

fn base64url(len: usize) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            alphabet[(state >> 58) as usize] as char
        })
        .collect()
}

#[test]
fn takes_time_in_proportion_to_the_text() {
    let shapes = [
        ("base64url", base64url(2 * MB)),
        ("hyphenated words", "ab-".repeat(MB / 3)),
        ("names ending in -key", "a-key".repeat(MB / 5)),
        (
            "JWT-like starts",
            format!("-eyJ{}", "a".repeat(30)).repeat(MB / 34),
        ),
        (
            "private key BEGIN lines with no END",
            "fixtures/key.pem:-----BEGIN RSA PRIVATE KEY-----\n".repeat(2 * MB / 50),
        ),
        ("a long scheme-like run", format!("{}://", "a".repeat(MB))),
    ];
    for (name, text) in shapes {
        let started = Instant::now();
        let redacted = redact_secrets_in_text(&text);
        let took = started.elapsed();
        println!("{name}: {took:?}");
        assert!(took < Duration::from_secs(10), "{name} took {took:?}");
        assert!(!redacted.is_empty());
    }
}
