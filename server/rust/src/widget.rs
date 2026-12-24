//! A widget a bot shows in the chat, a tree of cards, fields, charts and buttons (packages/phone-protocol/src/widget.ts,
//! widget-input.ts, widget-text.ts and widget-button-style.ts). A model's input is made canonical here once; the window
//! draws canonical trees only. server/widget-vectors.test.ts writes what the Node server makes of the same input.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use omb_gate::json::{cut_at, is_js_space, stringified_len, utf16_len};
use regress::Regex;
use serde_json::{Map, Value, json};
use url::Url;

use crate::routes::number;

const BYTES: usize = 32_000;
const NODES: usize = 250;
const DEPTH: usize = 10;
const LIST_ITEMS: usize = 40;
const OPTIONS: usize = 40;
const FIELDS: usize = 20;
const TABLE_ROWS: usize = 60;
const TABLE_COLS: usize = 8;
const CHART_ROWS: usize = 100;
const CHART_SERIES: usize = 4;
const CHART_MAX: f64 = 1e12;
const IMAGES: usize = 6;
const TEXT: usize = 2_000;
const MARKDOWN: usize = 6_000;
const TITLE: usize = 120;
const CAPTION: usize = 240;
const LABEL: usize = 80;
const PAYLOAD: usize = 2_000;
const FIELD_VALUE: usize = 2_000;
pub const FALLBACK: usize = 1_500;

const ICONS: [&str; 75] = [
    "info",
    "agent",
    "analytics",
    "atom",
    "batch",
    "bolt",
    "book-open",
    "book-closed",
    "book-clock",
    "bug",
    "calendar",
    "chart",
    "check",
    "check-circle",
    "check-circle-filled",
    "chevron-left",
    "chevron-right",
    "circle-question",
    "compass",
    "confetti",
    "cube",
    "desktop",
    "document",
    "dot",
    "dots-horizontal",
    "dots-vertical",
    "empty-circle",
    "external-link",
    "globe",
    "keys",
    "lab",
    "images",
    "lifesaver",
    "lightbulb",
    "mail",
    "map-pin",
    "maps",
    "mobile",
    "name",
    "notebook",
    "notebook-pencil",
    "page-blank",
    "phone",
    "play",
    "plus",
    "profile",
    "profile-card",
    "reload",
    "star",
    "star-filled",
    "search",
    "sparkle",
    "sparkle-double",
    "square-code",
    "square-image",
    "square-text",
    "suitcase",
    "settings-slider",
    "user",
    "wreath",
    "write",
    "write-alt",
    "write-alt2",
    "pull-request",
    "upload",
    "download",
    "clock",
    "lock",
    "link",
    "file",
    "folder",
    "bell",
    "warning",
    "close",
    "arrow-right",
];
const TYPES: [&str; 32] = [
    "Card",
    "ListView",
    "ListViewItem",
    "Box",
    "Row",
    "Col",
    "Form",
    "Spacer",
    "Divider",
    "Table",
    "Table.Row",
    "Table.Cell",
    "Text",
    "Title",
    "Caption",
    "Label",
    "Markdown",
    "Image",
    "Icon",
    "Chart",
    "Badge",
    "Progress",
    "Button",
    "Select",
    "DatePicker",
    "TimePicker",
    "DayPicker",
    "Checkbox",
    "RadioGroup",
    "Input",
    "Textarea",
    "Transition",
];
const FIELD_TYPES: [&str; 8] = [
    "Select",
    "DatePicker",
    "TimePicker",
    "DayPicker",
    "Checkbox",
    "RadioGroup",
    "Input",
    "Textarea",
];
const WEEK: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const UNSAFE: [&str; 3] = ["__proto__", "constructor", "prototype"];

pub type Node = Map<String, Value>;
type Read<T = Value> = Result<Option<T>, String>;

fn fail<T>(path: &str, why: impl std::fmt::Display) -> Result<T, String> {
    Err(format!("{path}: {why}"))
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// Each run of white space as one space.
fn flat(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars() {
        if !is_js_space(c) {
            out.push(c);
        } else if !gap {
            out.push(' ');
        }
        gap = is_js_space(c);
    }
    out
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// A number as JavaScript writes it.
fn amount(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() < 9e15 {
        (number as i64).into()
    } else {
        number.into()
    }
}

fn round(number: f64) -> f64 {
    (number + 0.5).floor()
}

fn finite(raw: &Value) -> Option<f64> {
    raw.as_f64().filter(|number| number.is_finite())
}

/// A number, or a text that is one.
fn loose(raw: &Value) -> Option<f64> {
    match raw {
        Value::String(text) if !trimmed(text).is_empty() => number(text),
        raw => finite(raw),
    }
}

fn plain_decimal(text: &str) -> Option<f64> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let sound = match text.split_once('.') {
        Some((whole, rest)) => digits(whole) && digits(rest),
        None => digits(text),
    };
    sound.then(|| text.parse().ok())?
}

fn px(raw: &Value) -> Option<f64> {
    plain_decimal(trimmed(raw.as_str()?).strip_suffix("px")?)
}

#[derive(Clone, Copy, PartialEq)]
enum Need {
    Optional,
    Required,
    NonEmpty,
}
use Need::{NonEmpty, Optional, Required};

fn words(raw: &Value, path: &str, most: usize, need: Need) -> Read<String> {
    let text = match raw {
        Value::Null if need == Optional => return Ok(None),
        Value::Null => return fail(path, "is required"),
        Value::String(text) => text.clone(),
        Value::Number(number) => ryu_js::Buffer::new()
            .format(number.as_f64().unwrap_or_default())
            .to_owned(),
        _ => return fail(path, "must be a string"),
    };
    let text = trimmed(&text);
    if utf16_len(text) > most {
        return fail(path, format!("must be at most {most} characters"));
    }
    match need {
        NonEmpty if text.is_empty() => fail(path, "must not be blank"),
        Optional if text.is_empty() => Ok(None),
        _ => Ok(Some(text.to_owned())),
    }
}

/// Text on one line, so nothing a bot writes into a label adds a line to the message a press becomes.
fn line(raw: &Value, path: &str, most: usize, need: Need) -> Read<String> {
    match raw {
        Value::String(text) => words(&flat(text).into(), path, most, need),
        raw => words(raw, path, most, need),
    }
}

/// How one property of a node is read. A value that means nothing drops the property; only one whose loss would show a
/// broken or misleading card is refused.
#[derive(Clone, Copy)]
enum Kind {
    Words(usize, Need),
    Line(usize, Need),
    OneOf(&'static [&'static str]),
    Wrap,
    On,
    Off,
    Space,
    Length(f64),
    Whole(f64, f64),
    Padding,
    Radius,
    Aspect,
    Background,
    Ink,
    Border,
    Icon(Option<&'static str>),
    Share,
    Date,
    Time,
    Days,
    Progress,
    Action,
    Button,
    Status,
    Options,
    FieldName,
    ListName,
    InputType,
    Image,
    Data,
    Series,
    Axis,
}

const ALIGN: Kind = Kind::OneOf(&["start", "center", "end", "baseline", "stretch"]);
const TEXT_ALIGN: Kind = Kind::OneOf(&["start", "center", "end"]);
const DIRECTION: Kind = Kind::OneOf(&["row", "col"]);
const WIDE: Kind = Kind::Length(2_000.0);
const LAYOUT: [(&str, Kind); 16] = [
    ("gap", Kind::Space),
    ("padding", Kind::Padding),
    ("align", ALIGN),
    (
        "justify",
        Kind::OneOf(&[
            "start", "center", "end", "between", "around", "evenly", "stretch",
        ]),
    ),
    ("wrap", Kind::Wrap),
    ("flex", Kind::Share),
    ("width", WIDE),
    ("height", WIDE),
    ("minWidth", WIDE),
    ("maxWidth", WIDE),
    ("minHeight", WIDE),
    ("maxHeight", WIDE),
    ("aspectRatio", Kind::Aspect),
    ("background", Kind::Background),
    ("border", Kind::Border),
    ("radius", Kind::Radius),
];
const STYLE: [(&str, Kind); 6] = [
    (
        "weight",
        Kind::OneOf(&["normal", "medium", "semibold", "bold"]),
    ),
    ("color", Kind::Ink),
    ("textAlign", TEXT_ALIGN),
    ("truncate", Kind::On),
    ("maxLines", Kind::Whole(1.0, 20.0)),
    ("width", WIDE),
];
const ROOT: [(&str, Kind); 6] = [
    ("title", Kind::Line(TITLE, Optional)),
    ("caption", Kind::Line(CAPTION, Optional)),
    ("meta", Kind::Line(LABEL, Optional)),
    ("status", Kind::Status),
    ("confirm", Kind::Button),
    ("cancel", Kind::Button),
];
const FIELD: [(&str, Kind); 4] = [
    ("name", Kind::FieldName),
    ("label", Kind::Line(TITLE, Optional)),
    ("disabled", Kind::On),
    ("required", Kind::On),
];
const HINT: (&str, Kind) = ("placeholder", Kind::Line(TITLE, Optional));
const CLEARABLE: (&str, Kind) = ("clearable", Kind::On);
const BLOCK: (&str, Kind) = ("block", Kind::On);

fn properties(kind: &str) -> Vec<(&'static str, Kind)> {
    let sizes = |names: &'static [&'static str]| ("size", Kind::OneOf(names));
    let value = ("value", Kind::Words(TEXT, Required));
    match kind {
        "Card" => [
            &ROOT[..],
            &[
                sizes(&["sm", "md", "lg", "full"]),
                ("padding", Kind::Padding),
            ],
        ]
        .concat(),
        "ListView" => [
            &ROOT[..],
            &[
                ("limit", Kind::Whole(1.0, LIST_ITEMS as f64)),
                ("name", Kind::ListName),
                ("defaultValue", Kind::Line(200, Optional)),
            ],
        ]
        .concat(),
        "ListViewItem" => vec![
            ("gap", Kind::Space),
            ("align", ALIGN),
            ("onClickAction", Kind::Action),
            ("value", Kind::Line(200, Optional)),
        ],
        "Box" => [&LAYOUT[..], &[("direction", DIRECTION)]].concat(),
        "Row" | "Col" => LAYOUT.to_vec(),
        "Form" => [
            &LAYOUT[..],
            &[("direction", DIRECTION), ("onSubmitAction", Kind::Action)],
        ]
        .concat(),
        "Spacer" => vec![("minSize", Kind::Length(400.0))],
        "Divider" => vec![("spacing", Kind::Space), ("flush", Kind::On)],
        "Table.Row" => vec![("header", Kind::On)],
        "Table.Cell" => vec![
            ("align", TEXT_ALIGN),
            ("vAlign", TEXT_ALIGN),
            ("colSpan", Kind::Whole(1.0, TABLE_COLS as f64)),
            ("rowSpan", Kind::Whole(1.0, 20.0)),
            ("width", WIDE),
            ("colSize", Kind::OneOf(&["xs", "sm", "md", "lg", "xl"])),
            ("padding", Kind::Padding),
        ],
        "Text" => [
            &[value, sizes(&["xs", "sm", "md", "lg", "xl"])][..],
            &STYLE,
            &[
                ("italic", Kind::On),
                ("lineThrough", Kind::On),
                ("minLines", Kind::Whole(1.0, 20.0)),
            ],
        ]
        .concat(),
        "Title" => [
            &[
                value,
                sizes(&["sm", "md", "lg", "xl", "2xl", "3xl", "4xl", "5xl"]),
            ][..],
            &STYLE,
        ]
        .concat(),
        "Caption" => [&[value, sizes(&["sm", "md", "lg"])][..], &STYLE].concat(),
        "Label" => vec![
            ("value", Kind::Line(TITLE, NonEmpty)),
            ("fieldName", Kind::Words(64, Optional)),
            sizes(&["xs", "sm", "md", "lg", "xl"]),
            STYLE[0],
            STYLE[1],
            STYLE[2],
            ("width", WIDE),
        ],
        "Markdown" => vec![("value", Kind::Words(MARKDOWN, Required))],
        "Image" => vec![
            ("src", Kind::Image),
            ("alt", Kind::Line(CAPTION, Optional)),
            (
                "fit",
                Kind::OneOf(&["none", "fill", "cover", "contain", "scale-down"]),
            ),
            (
                "position",
                Kind::OneOf(&[
                    "center",
                    "top",
                    "bottom",
                    "left",
                    "right",
                    "top left",
                    "top right",
                    "bottom left",
                    "bottom right",
                ]),
            ),
            ("frame", Kind::On),
            ("flush", Kind::On),
            ("width", WIDE),
            ("height", WIDE),
            ("minWidth", WIDE),
            ("maxWidth", WIDE),
            ("minHeight", WIDE),
            ("maxHeight", WIDE),
            ("aspectRatio", Kind::Aspect),
            ("radius", Kind::Radius),
        ],
        "Icon" => vec![
            ("name", Kind::Icon(Some("dot"))),
            ("color", Kind::Ink),
            sizes(&["xs", "sm", "md", "lg", "xl", "2xl", "3xl"]),
        ],
        "Chart" => vec![
            ("data", Kind::Data),
            ("series", Kind::Series),
            ("xAxis", Kind::Axis),
            ("showYAxis", Kind::On),
            ("showLegend", Kind::Off),
            ("showGrid", Kind::Off),
            ("height", Kind::Length(400.0)),
            ("aspectRatio", Kind::Aspect),
            ("flex", Kind::Share),
            ("width", WIDE),
        ],
        "Badge" => vec![
            ("label", Kind::Line(LABEL, NonEmpty)),
            (
                "color",
                Kind::OneOf(&[
                    "secondary",
                    "success",
                    "danger",
                    "warning",
                    "info",
                    "discovery",
                ]),
            ),
            ("variant", Kind::OneOf(&["soft", "solid", "outline", "dot"])),
            sizes(&["sm", "md", "lg"]),
            ("pill", Kind::Off),
        ],
        "Progress" => vec![
            ("value", Kind::Progress),
            ("label", Kind::Line(CAPTION, Optional)),
        ],
        "Button" => vec![
            ("label", Kind::Line(LABEL, Optional)),
            ("iconStart", Kind::Icon(None)),
            ("iconEnd", Kind::Icon(None)),
            BLOCK,
            ("disabled", Kind::On),
            ("submit", Kind::On),
            ("onClickAction", Kind::Action),
        ],
        "Select" => [
            &FIELD[..],
            &[
                ("options", Kind::Options),
                HINT,
                ("defaultValue", Kind::Words(200, Optional)),
                CLEARABLE,
                BLOCK,
            ],
        ]
        .concat(),
        "DatePicker" => [
            &FIELD[..],
            &[
                HINT,
                ("defaultValue", Kind::Date),
                ("min", Kind::Date),
                ("max", Kind::Date),
                CLEARABLE,
                BLOCK,
            ],
        ]
        .concat(),
        "TimePicker" => [
            &FIELD[..],
            &[
                HINT,
                ("defaultValue", Kind::Time),
                ("min", Kind::Time),
                ("max", Kind::Time),
                ("step", Kind::Whole(1.0, 60.0)),
                CLEARABLE,
                BLOCK,
            ],
        ]
        .concat(),
        "DayPicker" => [&FIELD[..], &[("defaultValue", Kind::Days)]].concat(),
        "Checkbox" => [&FIELD[..], &[("defaultChecked", Kind::On)]].concat(),
        "RadioGroup" => [
            &FIELD[..],
            &[
                ("options", Kind::Options),
                ("defaultValue", Kind::Words(200, Optional)),
                ("direction", DIRECTION),
                ("ariaLabel", Kind::Line(TITLE, Optional)),
            ],
        ]
        .concat(),
        "Input" => [
            &FIELD[..],
            &[
                ("inputType", Kind::InputType),
                HINT,
                ("defaultValue", Kind::Words(FIELD_VALUE, Optional)),
                ("pattern", Kind::Words(200, Optional)),
            ],
        ]
        .concat(),
        "Textarea" => [
            &FIELD[..],
            &[
                HINT,
                ("defaultValue", Kind::Words(FIELD_VALUE, Optional)),
                ("rows", Kind::Whole(1.0, 12.0)),
                ("maxRows", Kind::Whole(1.0, 20.0)),
                ("autoResize", Kind::On),
            ],
        ]
        .concat(),
        _ => Vec::new(),
    }
}

fn space(raw: &Value) -> Option<f64> {
    let px = finite(raw).map(|units| units * 4.0).or_else(|| px(raw));
    px.map(|px| round(px).clamp(0.0, 64.0))
}

fn length(raw: &Value, most: f64) -> Option<Value> {
    if raw == "100%" || raw == "full" {
        return Some("full".into());
    }
    let px = finite(raw).or_else(|| px(raw)).filter(|px| *px >= 1.0);
    px.map(|px| amount(round(px).clamp(1.0, most)))
}

fn padding(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        let all = amount(space(raw)?);
        return Some(json!([all, all, all, all]));
    }
    let side = |own: &str, axis: &str| {
        space(&raw[own])
            .or_else(|| space(&raw[axis]))
            .unwrap_or(0.0)
    };
    let sides = [
        side("top", "y"),
        side("right", "x"),
        side("bottom", "y"),
        side("left", "x"),
    ];
    let any = sides.iter().any(|side| *side != 0.0);
    any.then(|| sides.into_iter().map(amount).collect())
}

fn radius(raw: &Value) -> Option<Value> {
    if let Some(px) = finite(raw) {
        return Some(amount(round(px).clamp(0.0, 999.0)));
    }
    let px = match raw.as_str()? {
        "none" => 0,
        "2xs" => 2,
        "xs" => 4,
        "sm" => 6,
        "md" => 8,
        "lg" => 12,
        "xl" => 16,
        "2xl" => 20,
        "3xl" => 24,
        "4xl" => 28,
        "full" | "100%" => 999,
        _ => return None,
    };
    Some(px.into())
}

fn aspect(raw: &Value) -> Option<Value> {
    let parts = raw.as_str().and_then(|text| {
        let (wide, high) = trimmed(text).split_once('/')?;
        let part = |text: &str| plain_decimal(trimmed(text));
        Some(part(wide)? / part(high)?)
    });
    let ratio = parts.or_else(|| match raw {
        Value::String(text) => number(text),
        raw => finite(raw),
    });
    let ratio = ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0);
    ratio.map(|ratio| amount(ratio.clamp(0.1, 10.0)))
}

fn date(raw: &str) -> bool {
    let shape = raw.len() == 10
        && raw.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    let part = |range: std::ops::Range<usize>| raw[range].parse::<u32>().unwrap_or(0);
    shape
        && (1900..=2200).contains(&part(0..4))
        && (1..=12).contains(&part(5..7))
        && (1..=31).contains(&part(8..10))
}

/// A time as "HH:MM": "9:05" and "09:05:00" are 09:05.
fn time(raw: &str) -> Option<String> {
    let parts: Vec<&str> = trimmed(raw).split(':').collect();
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let (hour, minute) = match parts[..] {
        [hour, minute] => (hour, minute),
        [hour, minute, second] if second.len() == 2 && digits(second) => (hour, minute),
        _ => return None,
    };
    let sound =
        (1..=2).contains(&hour.len()) && minute.len() == 2 && digits(hour) && digits(minute);
    let (hour, minute): (u32, u32) =
        sound.then(|| Some((hour.parse().ok()?, minute.parse().ok()?)))??;
    (hour < 24 && minute < 60).then(|| format!("{hour:02}:{minute:02}"))
}

fn weekdays<'a>(names: impl Iterator<Item = &'a str>) -> Option<String> {
    let picked: HashSet<String> = names
        .map(|name| cut_at(&trimmed(name).to_lowercase(), 3).to_owned())
        .collect();
    let days: Vec<&str> = WEEK
        .into_iter()
        .filter(|day| picked.contains(*day))
        .collect();
    (!days.is_empty()).then(|| days.join(","))
}

fn progress(raw: &Value) -> Option<f64> {
    let percent = raw.as_str().and_then(|text| {
        let text = trimmed(text).strip_suffix('%')?;
        plain_decimal(text.trim_end_matches(is_js_space))
    });
    let value = percent
        .map(|percent| percent / 100.0)
        .or_else(|| loose(raw));
    let value = value.filter(|value| *value >= 0.0)?;
    let value = if value > 1.0 && value <= 100.0 {
        value / 100.0
    } else {
        value
    };
    Some(value.clamp(0.0, 1.0))
}

fn is_word(text: &str, more: &str) -> bool {
    let kept = |byte: u8| byte.is_ascii_alphanumeric() || more.as_bytes().contains(&byte);
    (1..=64).contains(&text.len()) && text.bytes().all(kept)
}

fn is_web(raw: &Value, schemes: &[&str]) -> bool {
    let url = raw.as_str().filter(|url| utf16_len(url) <= 2_000);
    let url = url.and_then(|url| Url::parse(url).ok());
    url.is_some_and(|url| schemes.contains(&url.scheme()))
}

fn names_thread(action: &Value) -> bool {
    let id = |raw: &Value| {
        raw.as_str().is_some_and(|id| {
            let kept = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
            (1..=128).contains(&id.len()) && id.bytes().all(kept)
        })
    };
    let payload = &action["payload"];
    let (bot, group) = (payload.get("botId"), payload.get("groupId"));
    let one = bot.is_some_and(id) && group.is_none() || group.is_some_and(id) && bot.is_none();
    action["type"] == "open_thread" && id(&payload["threadId"]) && one
}

/// Handled where the widget is shown, and never sent.
fn stays_there(action: &Value) -> bool {
    let kind = action["type"].as_str().unwrap_or_default();
    ["open_url", "open_thread", "open_phone_pairing"].contains(&kind)
}

fn action(raw: &Value, path: &str) -> Read {
    if raw.is_null() {
        return Ok(None);
    }
    let kind = raw["type"].as_str().filter(|kind| is_word(kind, "_.:-"));
    let Some(kind) = kind else {
        return fail(
            path,
            "must be {type, payload?} with a type of letters, digits and \"_.:-\"",
        );
    };
    let mut out = json!({ "type": kind });
    if let Some(payload) = raw.get("payload") {
        if stringified_len(payload) > PAYLOAD {
            let why = format!("must be at most {PAYLOAD} characters of JSON");
            return fail(&format!("{path}.payload"), why);
        }
        out["payload"] = payload.clone();
    }
    if kind == "open_url" && !is_web(&out["payload"]["url"], &["http", "https"]) {
        return fail(
            &format!("{path}.payload.url"),
            "open_url needs an http or https url",
        );
    }
    if kind == "open_thread" && !names_thread(&out) {
        let why = "open_thread needs {botId, threadId} or {groupId, threadId}";
        return fail(&format!("{path}.payload"), why);
    }
    Ok(Some(out))
}

fn button(raw: &Value, path: &str) -> Read {
    if raw.is_null() {
        return Ok(None);
    }
    if !raw.is_object() {
        return fail(path, "must be {label, action}");
    }
    let label = line(&raw["label"], &format!("{path}.label"), LABEL, NonEmpty)?;
    let at = format!("{path}.action");
    match action(&raw["action"], &at)? {
        Some(action) => Ok(Some(json!({ "label": label, "action": action }))),
        None => fail(&at, "is required"),
    }
}

fn status(raw: &Value, path: &str) -> Read {
    if raw.is_null() {
        return Ok(None);
    }
    let own = raw.is_object();
    let text = if own { &raw["text"] } else { raw };
    let text = line(text, &format!("{path}.text"), CAPTION, NonEmpty)?;
    let mut out = json!({ "text": text });
    if let Some(icon) = icon(&raw["icon"], None).filter(|_| own) {
        out["icon"] = icon;
    }
    Ok(Some(out))
}

fn icon(raw: &Value, other: Option<&str>) -> Option<Value> {
    match raw {
        Value::Null => None,
        Value::String(name) if ICONS.contains(&&**name) => Some(raw.clone()),
        _ => other.map(Value::from),
    }
}

fn options(raw: &Value, path: &str) -> Read {
    let list = raw
        .as_array()
        .filter(|list| (1..=OPTIONS).contains(&list.len()));
    let Some(list) = list else {
        return fail(path, format!("needs 1 to {OPTIONS} items"));
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (index, item) in list.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let value = if item.is_object() {
            &item["value"]
        } else {
            item
        };
        let value = match value {
            Value::Bool(on) => on.to_string().into(),
            value => value.clone(),
        };
        let value = line(&value, &format!("{at}.value"), 200, NonEmpty)?.unwrap_or_default();
        if !seen.insert(value.clone()) {
            return fail(&at, format!("repeats the value {}", quoted(&value)));
        }
        let label = match item.is_object() {
            true => line(&item["label"], &format!("{at}.label"), LABEL, Optional)?,
            false => None,
        };
        out.push(json!({ "label": label.as_ref().unwrap_or(&value), "value": value }));
    }
    Ok(Some(out.into()))
}

fn field_name(raw: &Value, path: &str) -> Read {
    let name = raw.as_str().filter(|name| is_word(name, "_.-"));
    let name = name.filter(|name| !name.split('.').any(|part| UNSAFE.contains(&part)));
    match name {
        Some(name) => Ok(Some(name.into())),
        None => fail(path, "is required: letters, digits and \"_.-\", at most 64"),
    }
}

fn data(raw: &Value, path: &str) -> Read {
    let rows = raw
        .as_array()
        .filter(|rows| (1..=CHART_ROWS).contains(&rows.len()));
    let Some(rows) = rows else {
        return fail(path, format!("needs 1 to {CHART_ROWS} rows"));
    };
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(row) = row.as_object() else {
            return fail(&format!("{path}[{index}]"), "must be an object");
        };
        let mut kept = Map::new();
        for (key, value) in row.iter().take(12) {
            let value = match value {
                Value::Null => Value::Null,
                Value::String(text) => cut_at(text, 120).into(),
                Value::Number(number) => amount(
                    number
                        .as_f64()
                        .unwrap_or_default()
                        .clamp(-CHART_MAX, CHART_MAX),
                ),
                _ => continue,
            };
            if !UNSAFE.contains(&&**key) {
                kept.insert(cut_at(key, 64).to_owned(), value);
            }
        }
        out.push(kept);
    }
    Ok(Some(json!(out)))
}

fn series(raw: &Value, path: &str) -> Read {
    let list = raw
        .as_array()
        .filter(|list| (1..=CHART_SERIES).contains(&list.len()));
    let Some(list) = list else {
        return fail(path, format!("needs 1 to {CHART_SERIES} series"));
    };
    let mut out = Vec::new();
    for (index, item) in list.iter().enumerate() {
        let at = format!("{path}[{index}]");
        if !item.is_object() {
            return fail(&at, "must be {type, dataKey}");
        }
        let kind = item["type"]
            .as_str()
            .filter(|kind| ["bar", "line", "area"].contains(kind));
        let key = words(&item["dataKey"], &format!("{at}.dataKey"), 64, NonEmpty)?;
        let mut one = json!({ "type": kind.unwrap_or("bar"), "dataKey": key });
        if let Some(label) = line(&item["label"], &format!("{at}.label"), LABEL, Optional)? {
            one["label"] = label.into();
        }
        if let Some(stack) = words(&item["stack"], &format!("{at}.stack"), 32, Optional)? {
            one["stack"] = stack.into();
        }
        out.push(one);
    }
    Ok(Some(out.into()))
}

fn mapped(raw: &Value, names: &[(&str, &'static str)]) -> Option<Value> {
    let raw = raw.as_str()?;
    let found = names.iter().find(|(name, _)| *name == raw);
    found.map(|(_, means)| (*means).into())
}

fn read(kind: Kind, raw: &Value, path: &str) -> Read {
    Ok(match kind {
        Kind::Words(most, need) => words(raw, path, most, need)?.map(Value::from),
        Kind::Line(most, need) => line(raw, path, most, need)?.map(Value::from),
        Kind::OneOf(names) => raw
            .as_str()
            .filter(|raw| names.contains(raw))
            .map(Value::from),
        Kind::Wrap => (*raw == true || raw == "wrap").then_some(true.into()),
        Kind::On => (*raw == true).then_some(true.into()),
        Kind::Off => (*raw == false).then_some(false.into()),
        Kind::Space => space(raw).map(amount),
        Kind::Length(most) => length(raw, most),
        Kind::Whole(least, most) => loose(raw).map(|value| amount(round(value).clamp(least, most))),
        Kind::Padding => padding(raw),
        Kind::Radius => radius(raw),
        Kind::Aspect => aspect(raw),
        Kind::Background => mapped(
            raw,
            &[
                ("surface", "surface"),
                ("secondary", "secondary"),
                ("tertiary", "tertiary"),
                ("elevated", "elevated"),
                ("surface-secondary", "secondary"),
                ("surface-tertiary", "tertiary"),
                ("surface-elevated", "elevated"),
                ("surface-elevated-secondary", "elevated"),
            ],
        ),
        Kind::Ink => mapped(
            raw,
            &[
                ("prose", "primary"),
                ("primary", "primary"),
                ("emphasis", "primary"),
                ("secondary", "secondary"),
                ("tertiary", "tertiary"),
                ("success", "success"),
                ("warning", "warning"),
                ("danger", "danger"),
            ],
        ),
        Kind::Border => {
            let size = if raw.is_object() { &raw["size"] } else { raw };
            let size = finite(size).filter(|size| *size > 0.0);
            size.map(|size| amount(round(size).clamp(1.0, 2.0)))
        }
        Kind::Icon(other) => icon(raw, other),
        Kind::Share => {
            let share =
                loose(raw).map_or(0.0, |share| round(share.clamp(0.0, 12.0) * 100.0) / 100.0);
            (share > 0.0).then(|| amount(share))
        }
        Kind::Date => raw.as_str().filter(|raw| date(raw)).map(Value::from),
        Kind::Time => raw.as_str().and_then(time).map(Value::from),
        Kind::Days => match raw {
            Value::Array(days) => weekdays(days.iter().filter_map(Value::as_str)),
            Value::String(days) => weekdays(days.split(',')),
            _ => None,
        }
        .map(Value::from),
        Kind::Progress => progress(raw).map(amount),
        Kind::Action => action(raw, path)?,
        Kind::Button => button(raw, path)?,
        Kind::Status => status(raw, path)?,
        Kind::Options => options(raw, path)?,
        Kind::FieldName => field_name(raw, path)?,
        Kind::ListName if raw.is_null() => None,
        Kind::ListName => field_name(raw, path)?,
        Kind::InputType if raw == "password" => {
            let why =
                "password fields are not allowed in a widget; use request_credential for secrets";
            return fail(path, why);
        }
        Kind::InputType => {
            let known = ["text", "number", "email", "tel", "url"];
            raw.as_str()
                .filter(|raw| known.contains(raw))
                .map(Value::from)
        }
        Kind::Image if is_web(raw, &["https"]) => Some(raw.clone()),
        Kind::Image => return fail(path, "must be an https url"),
        Kind::Data => data(raw, path)?,
        Kind::Series => series(raw, path)?,
        Kind::Axis => {
            let key = if raw.is_object() {
                &raw["dataKey"]
            } else {
                raw
            };
            let key = words(key, &format!("{path}.dataKey"), 64, NonEmpty)?;
            Some(json!({ "dataKey": key }))
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Root,
    Any,
    Items,
    Rows,
    Cells,
}

#[derive(Default)]
struct Seen {
    nodes: usize,
    images: usize,
    fields: HashSet<String>,
}

impl Seen {
    fn field(&mut self, name: &str, path: &str) -> Result<(), String> {
        if !self.fields.insert(name.to_owned()) {
            let why = format!("repeats the field name {}", quoted(name));
            return fail(&format!("{path}.name"), why);
        }
        if self.fields.len() > FIELDS {
            return fail(path, format!("the widget has more than {FIELDS} fields"));
        }
        Ok(())
    }
}

fn type_of(raw: &Value) -> &str {
    match raw["type"].as_str().unwrap_or_default() {
        "TableRow" => "Table.Row",
        "TableCell" => "Table.Cell",
        kind => kind,
    }
}

/// The children a model names, as a list, one alone, or an object that holds either.
fn children(raw: &Value) -> Vec<Value> {
    match &raw["children"] {
        Value::Null => Vec::new(),
        Value::Array(children) => children.clone(),
        Value::Object(only) if only.len() == 1 => match only.values().next() {
            Some(Value::Array(children)) => children.clone(),
            Some(child @ Value::Object(_)) => vec![child.clone()],
            _ => vec![raw["children"].clone()],
        },
        child => vec![child.clone()],
    }
}

fn button_style(raw: &Value) -> &'static str {
    let is = |member: &str, value: &str| raw[member] == value;
    if is("color", "danger") || is("style", "danger") {
        "danger"
    } else if is("variant", "ghost") || is("style", "quiet") {
        "quiet"
    } else if is("style", "secondary")
        || is("variant", "outline")
        || is("variant", "soft")
        || is("color", "secondary")
    {
        "secondary"
    } else if is("style", "primary")
        || is("color", "primary")
        || is("variant", "solid")
        || raw["submit"] == true
    {
        "primary"
    } else {
        "secondary"
    }
}

fn text<'a>(node: &'a Node, member: &str) -> Option<&'a str> {
    node.get(member)?.as_str()
}

fn canonical(
    input: Value,
    path: &str,
    depth: usize,
    slot: Slot,
    seen: &mut Seen,
) -> Result<Node, String> {
    if !input.is_object() {
        return fail(path, "must be an object with a type");
    }
    let mut raw = input;
    let mut kind = type_of(&raw).to_owned();
    if !TYPES.contains(&&*kind) {
        let known = TYPES.join(", ");
        return match raw.get("type") {
            None => fail(path, format!("has no type; use one of {known}")),
            Some(kind) => fail(path, format!("unknown type {kind}; use one of {known}")),
        };
    }
    let wrapped = match slot {
        Slot::Items if kind != "ListViewItem" => Some("ListViewItem"),
        Slot::Cells if kind != "Table.Cell" => Some("Table.Cell"),
        _ => None,
    };
    if let Some(wrapper) = wrapped {
        raw = json!({ "type": wrapper, "children": [raw] });
        kind = wrapper.to_owned();
    }
    let kind = &*kind;
    if slot == Slot::Rows && kind != "Table.Row" {
        return fail(path, "a Table takes Table.Row children");
    }
    if slot != Slot::Root && ["Card", "ListView"].contains(&kind) {
        return fail(path, format!("{kind} is a root and cannot be nested"));
    }
    if slot == Slot::Any && ["Table.Row", "Table.Cell"].contains(&kind) {
        return fail(path, format!("{kind} belongs inside a Table"));
    }
    if depth > DEPTH {
        return fail(path, format!("is nested deeper than {DEPTH} levels"));
    }
    seen.nodes += 1;
    if seen.nodes > NODES {
        return fail(path, format!("the widget has more than {NODES} nodes"));
    }
    let mut node = Map::new();
    node.insert("type".into(), kind.into());
    node.insert("id".into(), format!("n{}", seen.nodes).into());

    let mut source = raw.clone();
    for (both, sides) in [
        ("size", ["width", "height"]),
        ("minSize", ["minWidth", "minHeight"]),
        ("maxSize", ["maxWidth", "maxHeight"]),
    ] {
        let size = source[both].clone();
        let is_size = size.is_number() || size == "100%" || px(&size).is_some();
        if ["Card", "Spacer"].contains(&kind) || !is_size {
            continue;
        }
        for side in sides {
            if source[side].is_null() {
                source[side] = size.clone();
            }
        }
    }
    for (name, how) in properties(kind) {
        if let Some(value) = read(how, &source[name], &format!("{path}.{name}"))? {
            node.insert(name.into(), value);
        }
    }
    match kind {
        "Button" => drop(node.insert("style".into(), button_style(&raw).into())),
        "Icon" if !node.contains_key("name") => drop(node.insert("name".into(), "dot".into())),
        "Progress" => {
            let most = finite(&raw["max"]).filter(|most| *most > 0.0);
            if let (Some(most), Some(given)) = (most, finite(&raw["value"])) {
                node.insert("value".into(), amount((given / most).clamp(0.0, 1.0)));
            }
            if !node.contains_key("value") {
                return fail(
                    &format!("{path}.value"),
                    "is required: a number from 0 to 1",
                );
            }
        }
        "Image" => {
            seen.images += 1;
            if seen.images > IMAGES {
                return fail(path, format!("the widget has more than {IMAGES} images"));
            }
        }
        _ => {}
    }
    if FIELD_TYPES.contains(&kind) {
        seen.field(text(&node, "name").unwrap_or_default(), path)?;
        settle_default(&mut node, kind, &raw);
    }

    let inside = match kind {
        "Card" | "ListViewItem" | "Box" | "Row" | "Col" | "Form" | "Table.Cell" | "Transition" => {
            Some(Slot::Any)
        }
        "ListView" => Some(Slot::Items),
        "Table" => Some(Slot::Rows),
        "Table.Row" => Some(Slot::Cells),
        _ => None,
    };
    if let Some(inside) = inside {
        let mut list = children(&raw);
        if kind == "Transition" {
            list.truncate(1);
        }
        let (most, what) = match kind {
            "ListView" => (LIST_ITEMS, "a list takes at most 40 items"),
            "Table" => (TABLE_ROWS, "a table takes at most 60 rows"),
            "Table.Row" => (TABLE_COLS, "a row takes at most 8 cells"),
            _ => (usize::MAX, ""),
        };
        if list.len() > most {
            return fail(&format!("{path}.children"), what);
        }
        let mut kept = Vec::new();
        for (index, child) in list.into_iter().enumerate() {
            let at = format!("{path}.children[{index}]");
            kept.push(Value::from(canonical(child, &at, depth + 1, inside, seen)?));
        }
        node.insert("children".into(), kept.into());
    }
    if kind == "ListView" {
        if node.contains_key("name") {
            selectable(&mut node, &raw, path, seen)?;
        } else {
            node.shift_remove("defaultValue");
            for row in node
                .get_mut("children")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                row.as_object_mut().map(|row| row.shift_remove("value"));
            }
        }
    }
    if kind == "ListViewItem" && slot != Slot::Items {
        node.shift_remove("value");
    }
    if let Some(words) = raw.get("i18n").and_then(named_words) {
        node.insert("i18n".into(), words);
    }
    Ok(node)
}

/// Drops a default the field does not offer.
fn settle_default(node: &mut Node, kind: &str, raw: &Value) {
    let given = |node: &Node, member: &str| text(node, member).map(str::to_owned);
    if ["TimePicker", "DatePicker"].contains(&kind) {
        let least = given(node, "min");
        if least > given(node, "max") && node.contains_key("max") {
            node.shift_remove("max");
        }
        let most = given(node, "max");
        if let Some(picked) = given(node, "defaultValue") {
            let early = least.is_some_and(|least| picked < least);
            if early || most.is_some_and(|most| picked > most) {
                node.shift_remove("defaultValue");
            }
        }
    }
    if ["Select", "RadioGroup"].contains(&kind) {
        let offered = |chosen: &Value| {
            let options = node["options"].as_array().into_iter().flatten();
            options.into_iter().any(|option| option["value"] == *chosen)
        };
        if node
            .get("defaultValue")
            .is_some_and(|chosen| !offered(chosen))
        {
            node.shift_remove("defaultValue");
        }
        node.insert("allowOther".into(), (raw["allowOther"] != false).into());
    }
}

/// A list with a name: each row gets a value of its own, and `confirm` sends the chosen one.
fn selectable(list: &mut Node, raw: &Value, path: &str, seen: &mut Seen) -> Result<(), String> {
    seen.field(text(list, "name").unwrap_or_default(), path)?;
    if !list.contains_key("confirm") {
        let why = "a list with a name lets the person choose a row; it needs confirm: {label, action} to send the choice";
        return fail(&format!("{path}.confirm"), why);
    }
    let rows = list.get_mut("children").and_then(Value::as_array_mut);
    let rows = rows.expect("a list has children");
    if rows.len() < 2 {
        let why = "a list with a name needs at least two rows to choose from";
        return fail(&format!("{path}.children"), why);
    }
    let mut values = HashSet::new();
    for (index, row) in rows.iter_mut().enumerate() {
        let at = format!("{path}.children[{index}]");
        let row = row.as_object_mut().expect("a child is a node");
        if row.contains_key("onClickAction") {
            let why = "the rows of a list with a name are selected, not pressed; remove onClickAction from the rows, or remove name from the list";
            return fail(&format!("{at}.onClickAction"), why);
        }
        let own = text(row, "value").map(str::to_owned);
        let value = own.unwrap_or_else(|| {
            let named = first_text(row);
            if named.is_empty() {
                (index + 1).to_string()
            } else {
                named
            }
        });
        if !values.insert(value.clone()) {
            let why = format!(
                "repeats the value {}; give each row its own value",
                quoted(&value)
            );
            return fail(&format!("{at}.value"), why);
        }
        row.insert("value".into(), value.into());
    }
    if raw["required"] != false {
        list.insert("required".into(), true.into());
    }
    list.insert("allowOther".into(), (raw["allowOther"] != false).into());
    if text(list, "defaultValue").is_some_and(|chosen| !values.contains(chosen)) {
        list.shift_remove("defaultValue");
    }
    Ok(())
}

/// A card's words in the app's own catalog (`readWidgetText`); anything else is dropped.
fn named_words(raw: &Value) -> Option<Value> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:brief|chat\.notice|server\.meetings)\.[\w.]{1,80}$")
            .expect("a fixed pattern compiles")
    });
    fn named(raw: &Value, depth: usize) -> Option<Value> {
        let key = raw["key"]
            .as_str()
            .filter(|key| depth <= 3 && KEY.find(key).is_some())?;
        let Some(given) = raw.get("params") else {
            return Some(json!({ "key": key }));
        };
        let mut params = Map::new();
        for (name, value) in given.as_object()?.iter().take(8) {
            let sound = (1..=32).contains(&name.len()) && is_word(name, "_");
            let value = match value {
                Value::String(text) => cut_at(text, 400).into(),
                Value::Number(_) => value.clone(),
                Value::Object(_) => {
                    let style = value["style"].as_str().unwrap_or_default();
                    let styles = ["clock", "bareClock", "longDate", "shortDate"];
                    if value["at"].is_number() && styles.contains(&style) {
                        let mut moment = json!({ "at": value["at"], "style": style });
                        if value["zone"]
                            .as_str()
                            .is_some_and(|zone| utf16_len(zone) <= 64)
                        {
                            moment["zone"] = value["zone"].clone();
                        }
                        moment
                    } else {
                        named(value, depth + 1)?
                    }
                }
                _ => return None,
            };
            params.insert(name.clone(), sound.then_some(value)?);
        }
        Some(json!({ "key": key, "params": params }))
    }
    let mut out = Map::new();
    for field in ["value", "label", "title", "caption"] {
        if let Some(words) = named(&raw[field], 0) {
            out.insert(field.into(), words);
        }
    }
    (!out.is_empty()).then(|| out.into())
}

/// The canonical tree of untrusted input, or what is wrong with it in one sentence.
pub fn parse(given: &Value) -> Result<Node, String> {
    let read = given.as_str().map(serde_json::from_str::<Value>);
    let raw = match read {
        None => given.clone(),
        Some(Ok(raw)) => raw,
        Some(Err(_)) => return Err("widget: must be a JSON object, not text.".into()),
    };
    if !raw.is_object() {
        return Err("widget: must be an object with a type.".into());
    }
    let bytes = stringified_len(&raw);
    if bytes > BYTES {
        return Err(format!(
            "widget: is {bytes} characters of JSON; keep it under {BYTES}."
        ));
    }
    let raw = match type_of(&raw) {
        "Card" | "ListView" => raw,
        _ => json!({ "type": "Card", "children": [raw] }),
    };
    let sentence = |why| format!("{why}.");
    let root = canonical(raw, "widget", 1, Slot::Root, &mut Seen::default()).map_err(sentence)?;
    let mut seen = HashSet::new();
    for press in presses(&root, true).map_err(sentence)? {
        if press.label.is_empty() {
            return Err(format!(
                "widget: the {} at {} has an action but no label; give it a label (a list item takes its first Text or Title).",
                press.kind, press.at
            ));
        }
        if !press.stays && !seen.insert(press.label.clone()) {
            return Err(format!(
                "widget: two actions are both labelled {}; give each a distinct label.",
                quoted(&press.label)
            ));
        }
    }
    Ok(root)
}

fn below(node: &Node) -> impl Iterator<Item = &Node> {
    let children = node.get("children").and_then(Value::as_array);
    children.into_iter().flatten().filter_map(Value::as_object)
}

fn walk<'a>(
    node: &'a Node,
    above: &mut Vec<&'a Node>,
    visit: &mut impl FnMut(&'a Node, &[&'a Node]),
) {
    visit(node, above);
    above.push(node);
    for child in below(node) {
        walk(child, above, visit);
    }
    above.pop();
}

/// What a row is called: its first Title or Text that is not a column of a set width.
fn first_text(node: &Node) -> String {
    let mut found = String::new();
    walk(node, &mut Vec::new(), &mut |inner, _| {
        let words = ["Title", "Text"].contains(&text(inner, "type").unwrap_or_default());
        let fixed = inner.get("width").is_some_and(Value::is_number);
        if found.is_empty() && words && !fixed {
            let said = flat(text(inner, "value").unwrap_or_default());
            found = cut_at(trimmed(&said), LABEL).to_owned();
        }
    });
    found
}

/// Something the person can press.
pub struct Press {
    /// "confirm", "cancel", or the node's id.
    pub at: String,
    pub label: String,
    pub action: Value,
    /// Set when the press is the widget's one answer.
    pub tone: Option<&'static str>,
    pub stays: bool,
    kind: &'static str,
    row: String,
}

fn presses(root: &Node, strict: bool) -> Result<Vec<Press>, String> {
    let mut found: Vec<Press> = Vec::new();
    let mut wrong = None;
    walk(root, &mut Vec::new(), &mut |node, above| {
        let kind = text(node, "type").unwrap_or_default();
        let id = text(node, "id").unwrap_or_default().to_owned();
        let own = node
            .get("onClickAction")
            .filter(|action| action.is_object());
        let last = |kinds: &[&str]| {
            let mut above = above.iter().rev();
            above.find(|node| kinds.contains(&text(node, "type").unwrap_or_default()))
        };
        if kind == "Button" && node.get("disabled") != Some(&true.into()) {
            let submits = node.get("submit") == Some(&true.into());
            let form = last(&["Form"]).and_then(|form| form.get("onSubmitAction"));
            let Some(action) = own.or(form.filter(|_| submits)) else {
                if strict && submits && wrong.is_none() {
                    wrong = Some(format!(
                        "widget: the submit Button at {id} needs a Form with onSubmitAction around it"
                    ));
                }
                return;
            };
            found.push(Press {
                at: id,
                label: text(node, "label").unwrap_or_default().to_owned(),
                action: action.clone(),
                tone: submits.then_some("submit"),
                stays: false,
                kind: "button",
                row: last(&["ListViewItem", "Table.Row", "Row"])
                    .map_or_else(String::new, |row| first_text(row)),
            });
        } else if let Some(action) = own.filter(|_| kind == "ListViewItem") {
            found.push(Press {
                at: id,
                label: first_text(node),
                action: action.clone(),
                tone: None,
                stays: false,
                kind: "item",
                row: String::new(),
            });
        }
    });
    if let Some(wrong) = wrong {
        return Err(wrong);
    }
    for kind in ["confirm", "cancel"] {
        if let Some(spec) = root.get(kind).filter(|spec| spec["action"].is_object()) {
            found.push(Press {
                at: kind.to_owned(),
                label: spec["label"].as_str().unwrap_or_default().to_owned(),
                action: spec["action"].clone(),
                tone: Some(kind),
                stays: false,
                kind,
                row: String::new(),
            });
        }
    }
    // "View" on three rows is three presses: each takes its row's name.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for press in &found {
        *counts.entry(press.label.clone()).or_default() += 1;
    }
    for press in &mut found {
        press.stays = stays_there(&press.action);
        if !press.row.is_empty() && !press.label.is_empty() && counts[&press.label] > 1 {
            let label = format!("{}: {}", press.label, press.row);
            press.label = cut_at(&label, LABEL * 2).to_owned();
        }
    }
    Ok(found)
}

/// Every pressable thing of a stored widget, in the order it is drawn.
pub fn pressable(root: &Node) -> Vec<Press> {
    presses(root, false).unwrap_or_default()
}

/// Where a press collects its values: the Form around it, or the whole widget.
fn scope<'a>(root: &'a Node, at: &str) -> &'a Node {
    let mut found = root;
    walk(root, &mut Vec::new(), &mut |node, above| {
        if text(node, "id") == Some(at) {
            let mut above = above.iter().rev();
            let form = above.find(|node| text(node, "type") == Some("Form"));
            found = form.copied().unwrap_or(root);
        }
    });
    found
}

pub struct Field<'a> {
    pub name: &'a str,
    kind: &'a str,
    pub label: String,
    node: &'a Node,
}

pub fn fields<'a>(within: &'a Node, root: &'a Node) -> Vec<Field<'a>> {
    let mut labels = HashMap::new();
    walk(root, &mut Vec::new(), &mut |node, _| {
        if text(node, "type") == Some("Label")
            && let (Some(of), Some(label)) = (text(node, "fieldName"), text(node, "value"))
        {
            labels.insert(of, label);
        }
    });
    let mut found = Vec::new();
    walk(within, &mut Vec::new(), &mut |node, _| {
        let kind = text(node, "type").unwrap_or_default();
        let list = kind == "ListView";
        let Some(name) = text(node, "name").filter(|_| list || FIELD_TYPES.contains(&kind)) else {
            return;
        };
        let own = text(node, if list { "title" } else { "label" });
        let label = labels.get(name).copied().or(own).unwrap_or(name).to_owned();
        found.push(Field {
            name,
            kind,
            label,
            node,
        });
    });
    found
}

/// What a choice offers: each label with the value it stands for.
pub fn offered(field: &Field) -> Vec<(String, String)> {
    if field.kind == "ListView" {
        let rows = below(field.node).map(|row| {
            let value = text(row, "value").unwrap_or_default().to_owned();
            let label = first_text(row);
            (
                if label.is_empty() {
                    value.clone()
                } else {
                    label
                },
                value,
            )
        });
        return rows.collect();
    }
    let options = field.node.get("options").and_then(Value::as_array);
    let said =
        |option: &Value, member: &str| option[member].as_str().unwrap_or_default().to_owned();
    let options = options.into_iter().flatten();
    options
        .map(|option| (said(option, "label"), said(option, "value")))
        .collect()
}

/// Days as a person says them.
fn day_list(days: &str) -> String {
    let picked: Vec<&str> = days.split(',').filter(|day| !day.is_empty()).collect();
    match days {
        _ if picked.len() == 7 => "Every day".into(),
        "mon,tue,wed,thu,fri" => "Weekdays".into(),
        "sat,sun" => "Weekends".into(),
        _ => {
            let named = picked.iter().map(|day| match WEEK.contains(day) {
                true => day[..1].to_uppercase() + &day[1..],
                false => (*day).to_owned(),
            });
            named.collect::<Vec<_>>().join(", ")
        }
    }
}

/// One press checked against the stored widget: what it is recorded as.
pub struct Answer {
    pub at: String,
    pub label: String,
    pub action: Value,
    pub tone: Option<&'static str>,
    pub values: Map<String, Value>,
    pub other: Map<String, Value>,
    /// The message it becomes: the label, then a line for each filled field.
    pub text: String,
}

/// `None` for the status means what the request holds is wrong.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Wrong(String),
    Gone,
    Answered,
}

fn wrong<T>(why: String) -> Result<T, Refusal> {
    Err(Refusal::Wrong(why))
}

pub fn answer(widget: &Value, at: &str, values: &Value, other: &Value) -> Result<Answer, Refusal> {
    let root = widget["root"].as_object().ok_or(Refusal::Gone)?;
    if !widget["settled"].is_null() {
        return Err(Refusal::Answered);
    }
    let press = pressable(root).into_iter().find(|press| press.at == at);
    let press = press.ok_or(Refusal::Gone)?;
    if press.stays {
        return wrong("That action opens on the device and is not sent.".into());
    }
    let done = |values, other, lines: Vec<String>| {
        let text = std::iter::once(press.label.clone()).chain(lines);
        Answer {
            at: at.to_owned(),
            text: text.collect::<Vec<_>>().join("\n"),
            label: press.label.clone(),
            action: press.action.clone(),
            tone: press.tone,
            values,
            other,
        }
    };
    if press.tone == Some("cancel") {
        return Ok(done(Map::new(), Map::new(), Vec::new()));
    }
    let nothing = Map::new();
    let given = values.as_object().unwrap_or(&nothing);
    let typed = other.as_object().unwrap_or(&nothing);
    let fields = fields(scope(root, at), root);
    for key in given.keys().chain(typed.keys()) {
        if !fields.iter().any(|field| field.name == key) {
            return wrong(format!("There is no field named {} here.", quoted(key)));
        }
    }
    let must = press.tone.is_some();
    let (mut kept, mut own, mut lines) = (Map::new(), Map::new(), Vec::new());
    for field in &fields {
        let label = &field.label;
        let is_on = |member: &str| field.node.get(member) == Some(&true.into());
        let fixed = is_on("disabled");
        let choice = ["Select", "RadioGroup", "ListView"].contains(&field.kind);
        let words = typed.get(field.name).and_then(Value::as_str);
        if words.is_some() && (fixed || !choice || !is_on("allowOther")) {
            return wrong(format!("{label} takes only the offered options."));
        }
        let words = flat(trimmed(words.unwrap_or_default()));
        let too_long = || wrong(format!("{label} must be at most {FIELD_VALUE} characters."));
        if utf16_len(&words) > FIELD_VALUE {
            return too_long();
        }
        let drawn = match field.kind {
            "Checkbox" => is_on("defaultChecked").into(),
            _ => Value::from(text(field.node, "defaultValue").unwrap_or_default()),
        };
        let raw = given.get(field.name).filter(|_| !fixed).unwrap_or(&drawn);
        if !words.is_empty() {
            match raw.as_str() {
                None => return wrong(format!("{label} must be text.")),
                Some(raw) if !trimmed(raw).is_empty() => {
                    let why = "is one of the options or their own answer, not both.";
                    return wrong(format!("{label} {why}"));
                }
                Some(_) => {}
            }
            lines.push(format!("{label}: {words}"));
            kept.insert(field.name.to_owned(), "".into());
            own.insert(field.name.to_owned(), words.into());
            continue;
        }
        let missing = || wrong(format!("{label} is required."));
        if field.kind == "Checkbox" {
            let Some(on) = raw.as_bool() else {
                return wrong(format!("{label} must be on or off."));
            };
            if must && is_on("required") && !on {
                return missing();
            }
            if on {
                lines.push(format!("{label}: yes"));
            }
            kept.insert(field.name.to_owned(), on.into());
            continue;
        }
        let Some(raw) = raw.as_str() else {
            return wrong(format!("{label} must be text."));
        };
        let value = match field.kind {
            "Textarea" => trimmed(raw).to_owned(),
            _ => flat(trimmed(raw)),
        };
        if utf16_len(&value) > FIELD_VALUE {
            return too_long();
        }
        if value.is_empty() {
            if must && is_on("required") {
                return missing();
            }
            kept.insert(field.name.to_owned(), value.into());
            continue;
        }
        let outside = |value: &str| {
            let least = text(field.node, "min").is_some_and(|least| value < least);
            least || text(field.node, "max").is_some_and(|most| value > most)
        };
        let (value, shown) = match field.kind {
            _ if choice => {
                let options = offered(field).into_iter();
                match options.into_iter().find(|(_, one)| *one == value) {
                    Some((shown, value)) => (value, shown),
                    None => return wrong(format!("{label} must be one of the offered options.")),
                }
            }
            "TimePicker" => match time(&value) {
                None => return wrong(format!("{label} must be a time like 09:30.")),
                Some(time) if outside(&time) => {
                    return wrong(format!("{label} is outside the times offered."));
                }
                Some(time) => (time.clone(), time),
            },
            "DayPicker" => match weekdays(value.split(',')) {
                Some(days) if days.split(',').count() == value.split(',').count() => {
                    let shown = day_list(&days);
                    (days, shown)
                }
                _ => return wrong(format!("{label} must be days of the week.")),
            },
            "DatePicker" if !date(&value) => {
                return wrong(format!("{label} must be a date like 2026-10-14."));
            }
            "DatePicker" if outside(&value) => {
                return wrong(format!("{label} is outside the dates offered."));
            }
            _ => (value.clone(), value),
        };
        lines.push(format!("{label}: {shown}"));
        kept.insert(field.name.to_owned(), value.into());
    }
    Ok(done(kept, own, lines))
}

fn inline(node: &Node) -> String {
    let said = |member: &str| text(node, member).unwrap_or_default();
    let list = |member: &str| {
        node.get(member)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    match said("type") {
        "Text" | "Title" | "Caption" | "Label" => said("value").to_owned(),
        "Markdown" => flat(said("value")),
        "Badge" => said("label").to_owned(),
        "Button" if said("label").is_empty() => String::new(),
        "Button" => format!("[{}]", said("label")),
        "Image" if said("alt").is_empty() => "[image]".into(),
        "Image" => format!("[image: {}]", said("alt")),
        "Progress" => {
            let value = node.get("value").and_then(Value::as_f64).unwrap_or(0.0);
            let percent = format!("{}%", round(value * 100.0));
            let label = said("label");
            if label.is_empty() {
                percent
            } else {
                format!("{label} {percent}")
            }
        }
        "Chart" => {
            let names = list("series").map(|one| one["label"].as_str().or(one["dataKey"].as_str()));
            let names: Vec<&str> = names.map(Option::unwrap_or_default).collect();
            format!("[chart: {}]", names.join(", "))
        }
        "Checkbox" => format!("[ ] {}", text(node, "label").unwrap_or(said("name"))),
        "Select" | "RadioGroup" => {
            let labels = list("options")
                .take(6)
                .filter_map(|option| option["label"].as_str());
            format!("({})", labels.collect::<Vec<_>>().join(" / "))
        }
        "DayPicker" => format!(
            "[{}]",
            text(node, "defaultValue").map_or("days".into(), day_list)
        ),
        "Input" | "Textarea" | "DatePicker" | "TimePicker" => {
            format!("[{}]", text(node, "placeholder").unwrap_or(said("name")))
        }
        _ => {
            let parts = below(node).map(inline).filter(|part| !part.is_empty());
            parts.collect::<Vec<_>>().join(" · ")
        }
    }
}

fn block(node: &Node) -> Vec<String> {
    let kind = text(node, "type").unwrap_or_default();
    match kind {
        "ListViewItem" => vec![format!("- {}", inline(node))],
        "Table" => below(node)
            .map(|row| below(row).map(inline).collect::<Vec<_>>().join(" | "))
            .collect(),
        "Markdown" => vec![text(node, "value").unwrap_or_default().to_owned()],
        "Col" | "Form" | "Transition" => below(node).flat_map(block).collect(),
        "Box" if text(node, "direction") != Some("row") => below(node).flat_map(block).collect(),
        _ => vec![inline(node)],
    }
}

pub fn clip(text: &str) -> String {
    if utf16_len(text) <= FALLBACK {
        return text.to_owned();
    }
    let cut = cut_at(text, FALLBACK - 1);
    format!("{}…", cut.trim_end_matches(is_js_space))
}

/// The widget in words: what previews, replayed history and clients that cannot draw it read.
pub fn told(root: &Node) -> String {
    let mut lines = Vec::new();
    lines.extend(
        root.get("status")
            .and_then(|status| status["text"].as_str())
            .map(str::to_owned),
    );
    let title = text(root, "title").map(|title| format!("**{title}**"));
    let rest = ["caption", "meta"].map(|member| text(root, member).map(str::to_owned));
    let head: Vec<String> = std::iter::once(title).chain(rest).flatten().collect();
    lines.push(head.join(" · "));
    lines.extend(below(root).flat_map(block));
    let buttons = ["confirm", "cancel"].map(|kind| root.get(kind)?["label"].as_str());
    let buttons = buttons
        .into_iter()
        .flatten()
        .map(|label| format!("[{label}]"));
    lines.push(buttons.collect::<Vec<_>>().join(" "));
    let lines = lines.iter().map(|line| line.trim_end_matches(is_js_space));
    let lines: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
    clip(&lines.join("\n"))
}

/// A word to the bot about a widget that does not do what it looks like it is for (`widgetAdvice`).
pub fn advice(root: &Node) -> Option<String> {
    let regex = |source| Regex::with_flags(source, "i").expect("a fixed pattern compiles");
    let mut notes = Vec::new();
    let all = fields(root, root);
    let presses = pressable(root);
    let only_whole = !presses
        .iter()
        .any(|press| ["item", "button"].contains(&press.kind));
    let list = text(root, "type") == Some("ListView") && below(root).count() >= 2;
    if list && root.contains_key("confirm") && all.is_empty() && only_whole {
        notes.push("No row of this list can be chosen: the person can only confirm or cancel it as a whole. If they are meant to pick one row, show it again with its widget_id and give the ListView a name (and each row a value), so the rows become selectable and confirm sends the pick.".to_owned());
    }
    let sending: Vec<&Press> = presses
        .iter()
        .filter(|press| !press.stays && press.tone != Some("cancel"))
        .collect();
    if !all.is_empty() && sending.is_empty() {
        notes.push("Nothing in this widget sends what the person fills in. Show it again with its widget_id and confirm: {label, action} (and cancel if they may decline) so they can send it.".to_owned());
    } else {
        let sent = sending
            .iter()
            .flat_map(|press| fields(scope(root, &press.at), root));
        let sent: HashSet<&str> = sent.map(|field| field.name).collect();
        let unsent = all.iter().filter(|field| !sent.contains(field.name));
        let unsent: Vec<String> = unsent.map(|field| quoted(&field.label)).collect();
        if !unsent.is_empty() {
            notes.push(format!("{} sits outside the Form whose button is the only way to send, so it is never sent. Show it again with its widget_id, with it inside that Form or with confirm on the Card.", unsent.join(", ")));
        }
    }
    let not_a_time = regex(
        r"\b(each|every|this|next|first|last|any|some|one|other|same|spare|free|full|part|lead|over|down)[\s-]+times?\b|\btimes\b",
    );
    let mut seen = HashSet::new();
    for (pattern, picker) in [
        (
            r"\b(time|o'?clock|hh:mm)\b|\b\d{1,2}(:\d{2})?\s?[ap]m\b|\b\d{1,2}:\d{2}\b",
            "TimePicker",
        ),
        (
            r"\b(days|weekdays?|weekly|repeats?|repeating|(which|what) days?|days? of the week)\b",
            "DayPicker",
        ),
        (r"\b(dates?|deadline|due)\b", "DatePicker"),
    ] {
        let pattern = regex(pattern);
        let asks = all.iter().filter(|field| {
            let hint = text(field.node, "placeholder").unwrap_or_default();
            let said = format!("{} {} {hint}", field.name, field.label);
            field.kind == "Input" && pattern.find(&not_a_time.replace_all(&said, " ")).is_some()
        });
        let labels: Vec<String> = asks
            .map(|field| field.label.clone())
            .filter(|label| !seen.contains(label))
            .collect();
        if !labels.is_empty() {
            let named: Vec<String> = labels.iter().map(|label| quoted(label)).collect();
            notes.push(format!("{} asks the person to type what a {picker} lets them pick. Show it again with its widget_id and a {picker} in its place.", named.join(", ")));
        }
        seen.extend(labels);
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_widget_reads_as_the_node_server_reads_it() {
        let cases: Value = serde_json::from_str(include_str!("widget.vectors.json"))
            .expect("the vectors are JSON");
        for case in cases["trees"].as_array().unwrap() {
            let given = &case["given"];
            match parse(given) {
                Err(why) => assert_eq!(json!({ "error": why }), case["read"], "{given}"),
                Ok(root) => {
                    let read =
                        json!({ "root": root, "text": told(&root), "advice": advice(&root) });
                    assert_eq!(read, case["read"], "{given}");
                }
            }
        }
        for case in cases["presses"].as_array().unwrap() {
            let read = match answer(
                &case["widget"],
                case["ref"].as_str().unwrap(),
                &case["values"],
                &case["other"],
            ) {
                Ok(done) => json!({
                    "label": done.label, "action": done.action, "tone": done.tone, "values": done.values,
                    "other": done.other, "text": done.text,
                }),
                Err(Refusal::Wrong(why)) => json!({ "error": why, "status": 400 }),
                Err(Refusal::Gone) => json!({ "status": 404 }),
                Err(Refusal::Answered) => json!({ "status": 409 }),
            };
            assert_eq!(read, case["read"], "{case}");
        }
    }
}
