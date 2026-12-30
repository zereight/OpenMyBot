//! The data folder's JSON files, spelled as JSON.stringify spells them, whatever wrote them: a file edited by hand or by
//! a script is answered as the Node server, which parses and writes it again, would answer it.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::messages::Error;

/// The file's text, or `None` when there is no such file.
pub fn read(data: &Path, name: &str) -> Result<Option<String>, Error> {
    match fs::read_to_string(data.join(name)) {
        Ok(text) => canonical(&text).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::File(error)),
    }
}

/// A file the folder cannot do without, read once at start.
pub fn required<T: DeserializeOwned>(data: &Path, name: &str) -> Result<T, String> {
    let text = read(data, name)
        .map_err(|error| format!("{name}: {error}"))?
        .ok_or_else(|| format!("{name} is not in {}", data.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{name}: {error}"))
}

/// The whole new file or the whole old one, whatever stops this (server/atomic.ts).
pub fn write(data: &Path, name: &str, text: &str) -> Result<(), Error> {
    let file = data.join(name);
    let draft = data.join(format!("{name}.{}.tmp", std::process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&draft)
        .and_then(|mut to| to.write_all(text.as_bytes()).and_then(|()| to.sync_all()))
        .and_then(|()| fs::rename(&draft, &file));
    written.map_err(|error| {
        let _ = fs::remove_file(&draft);
        Error::File(error)
    })
}

/// The one layout this server reads: conversations listed in bots.json and groups.json (server/data-format.ts).
pub const FORMAT: u32 = 2;

pub fn check_format(data: &Path) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Marker {
        format: u32,
    }
    let marker: Marker = required(data, "data-format.json")?;
    if marker.format != FORMAT {
        return Err(format!(
            "the data folder is in format {}, and omb-server knows only format {FORMAT}; nothing was changed",
            marker.format
        ));
    }
    Ok(())
}

fn canonical(text: &str) -> Result<String, Error> {
    serde_json::from_str::<serde::de::IgnoredAny>(text)?;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let token = match first {
            '"' => string_end(rest),
            '-' | '0'..='9' => {
                let more = |c: char| matches!(c, '0'..='9' | '.' | 'e' | 'E' | '+' | '-');
                rest.find(|c| !more(c)).unwrap_or(rest.len())
            }
            _ => first.len_utf8(),
        };
        let (token, after) = rest.split_at(token);
        match first {
            '"' => {
                out.push('"');
                spell(&token[1..token.len() - 1], &mut out)?;
                out.push('"');
            }
            '-' | '0'..='9' => {
                let number: f64 = serde_json::from_str(token)?;
                out.push_str(ryu_js::Buffer::new().format(number));
            }
            ' ' | '\n' | '\r' | '\t' => {}
            _ => out.push(first),
        }
        rest = after;
    }
    Ok(out)
}

/// Text somebody wrote. JavaScript cuts text between the halves of an emoji and stores the half that is left, which no
/// Rust string holds: it reads as U+FFFD here, so one such title never makes a whole file unreadable.
#[derive(Debug, Default, PartialEq)]
pub struct Text(pub String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let json = Box::<RawValue>::deserialize(from)?;
        lossy(json.get()).map(Self).map_err(D::Error::custom)
    }
}

/// `JSON.parse`, with each half of an emoji that stands alone read as U+FFFD.
pub fn lossy<T: serde::de::DeserializeOwned>(json: &str) -> serde_json::Result<T> {
    let mut json = json.to_owned();
    for at in lone_surrogates(&json) {
        json.replace_range(at..at + 6, "\\ufffd");
    }
    serde_json::from_str(&json)
}

/// Where in a JSON string's spelling each escaped surrogate without its other half is.
fn lone_surrogates(json: &str) -> Vec<usize> {
    let unit = |at: usize| {
        let digits = json.get(at..at + 6)?.strip_prefix("\\u")?;
        u16::from_str_radix(digits, 16).ok()
    };
    let (mut lone, mut at) = (Vec::new(), 0);
    while let Some(found) = json[at..].find('\\') {
        at += found;
        at += match unit(at) {
            Some(0xd800..0xdc00) if matches!(unit(at + 6), Some(0xdc00..0xe000)) => 12,
            Some(0xd800..0xe000) => {
                lone.push(at);
                6
            }
            Some(_) => 6,
            None => 2,
        };
    }
    lone
}

/// The inside of a JSON string with only the escapes JSON.stringify makes, a surrogate that stands alone among them.
fn spell(inside: &str, out: &mut String) -> Result<(), Error> {
    let whole = |part: &str, out: &mut String| -> Result<(), Error> {
        let part: String = serde_json::from_str(&format!("\"{part}\""))?;
        let part = serde_json::to_string(&part)?;
        out.push_str(&part[1..part.len() - 1]);
        Ok(())
    };
    let mut plain = 0;
    for at in lone_surrogates(inside) {
        whole(&inside[plain..at], out)?;
        out.push_str(&inside[at..at + 6].to_ascii_lowercase());
        plain = at + 6;
    }
    whole(&inside[plain..], out)
}

/// Where the JSON string that `text` starts with ends. The text was checked to be JSON.
fn string_end(text: &str) -> usize {
    let mut escaped = false;
    let closes = |byte: &u8| {
        let closes = *byte == b'"' && !escaped;
        escaped = *byte == b'\\' && !escaped;
        closes
    };
    let inside = text.as_bytes()[1..].iter().position(closes);
    inside.expect("a JSON string is closed") + 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_reads_as_javascript_would_write_it() {
        for (text, written) in [
            (
                r#"{ "a" : [1, 2.0, -0, 1e3],"b":"\uc8fc \/ \ud83d\ude00" }"#,
                r#"{"a":[1,2,0,1000],"b":"주 / 😀"}"#,
            ),
            (
                r#"["\\", "\"", " x ", "\u0001", "\ud83d"]"#,
                r#"["\\","\""," x ","\u0001","\ud83d"]"#,
            ),
            (
                "[1e21, 1E-7, 0.1, 1797916465419]\n",
                "[1e+21,1e-7,0.1,1797916465419]",
            ),
            ("[true, null]", "[true,null]"),
        ] {
            assert_eq!(canonical(text).unwrap(), written);
        }
        assert!(canonical("{").is_err());
    }

    #[test]
    fn half_an_emoji_does_not_make_text_unreadable() {
        let read = |json| serde_json::from_str::<Text>(json).unwrap().0;
        assert_eq!(read(r#""a\ud83d\ude00\ud83d""#), "a😀\u{fffd}");
        assert_eq!(read(r#""\\ud83d\ude00""#), "\\ud83d\u{fffd}");
        assert!(serde_json::from_str::<Text>("1").is_err());
        let row: serde_json::Value = lossy(r#"{"text":"cut \ud83d"}"#).unwrap();
        assert_eq!(row["text"], "cut \u{fffd}");
    }
}
