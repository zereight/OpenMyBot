use serde_json::Value;

use crate::json::{cut_at, grouped, stringified_len, stringify, utf16_len};

pub const DEFAULT_RESULT_BUDGET: usize = 8_000;
pub const QUERY_TOOL_NAME: &str = "query_result";
pub const TRUNCATION_MARK: &str = "⚠️ TRUNCATED by OpenMyBot";
const MIN_BUDGET: usize = 512;

pub fn normalize_result_budget(value: f64) -> usize {
    if !value.is_finite() || value < 0.0 {
        return DEFAULT_RESULT_BUDGET;
    }
    if value == 0.0 {
        0
    } else {
        (value.floor() as usize).max(1)
    }
}

pub struct HeldResult {
    pub handle: String,
    pub shape: String,
    pub example: String,
    pub queried: bool,
}

pub struct Dropped {
    pub key: String,
    pub kept: usize,
    pub total: usize,
}

pub struct Trimmed {
    pub text: String,
    pub value: Option<Value>,
}

pub struct TrimInput<'a> {
    pub text: &'a str,
    pub budget: f64,
    pub spill_path: Option<&'a str>,
    pub spill_hint: bool,
    pub held: Option<&'a HeldResult>,
    pub parsed: Option<Value>,
}

struct Banner<'a> {
    original_chars: usize,
    kept_chars: usize,
    dropped: &'a [Dropped],
    spill_path: Option<&'a str>,
    spill_hint: bool,
    structural: bool,
    short: bool,
    held: Option<&'a HeldResult>,
    footer: bool,
}

fn counts(dropped: &[Dropped]) -> String {
    dropped
        .iter()
        .filter(|one| one.kept < one.total)
        .map(|one| {
            format!(
                "{} {} of {}",
                if one.key.is_empty() {
                    "items"
                } else {
                    &one.key
                },
                grouped(one.kept),
                grouped(one.total)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn truncation_banner(input: &Banner) -> String {
    let size = format!(
        "{} of {} chars",
        grouped(input.kept_chars),
        grouped(input.original_chars)
    );
    if let Some(held) = input.held {
        return held_banner(input, held, &size);
    }
    if input.short {
        return format!(
            "{TRUNCATION_MARK}: kept {size}; the rest was NOT shown. Narrow the call or page."
        );
    }
    let counts = counts(input.dropped);
    let what = if input.structural && !counts.is_empty() {
        format!("kept {counts} ({size}).")
    } else if input.structural {
        format!("kept {size}.")
    } else {
        format!("kept the first {size}; the text is cut mid-way, so it may be incomplete JSON.")
    };
    let next = "If the tool supports paging (offset/limit/page) or a narrower query or filter, call it again for the remaining items; never assume you saw everything.";
    let place = match input.spill_path {
        Some(path) if input.spill_hint => {
            format!(
                " The whole result is at {}; reading it costs as much as not trimming, so narrow the call first.",
                stringify(path)
            )
        }
        _ => String::new(),
    };
    format!("{TRUNCATION_MARK}: {what} The rest was NOT shown. {next}{place}")
}

fn held_banner(input: &Banner, held: &HeldResult, size: &str) -> String {
    let counts = counts(input.dropped);
    let kept = if input.structural && !counts.is_empty() {
        format!("kept {counts} ({size})")
    } else {
        format!("kept {size}")
    };
    let handle = &held.handle;
    let call = format!("{QUERY_TOOL_NAME} {{\"result\":\"{handle}\",\"query\":\"<JMESPath>\"}}");
    if held.queried {
        if input.footer {
            return format!(
                "{TRUNCATION_MARK}: {kept} of your query on \"{handle}\"; narrow it (see above)."
            );
        }
        if input.short {
            return format!(
                "{TRUNCATION_MARK}: {kept} of your query on \"{handle}\"; the rest was NOT shown. Narrow the query."
            );
        }
        return format!(
            "{TRUNCATION_MARK}: your query on \"{handle}\" returned {} chars; {kept}. The rest was NOT shown. Narrow the query: pick fewer fields with {{a: a, b: b}}, slice with [0:20], or filter with [?cond]. The result is {}.",
            grouped(input.original_chars),
            held.shape
        );
    }
    if input.footer {
        return format!(
            "⚠️ SHAPED by OpenMyBot: {kept}; the rest is held as \"{handle}\" for {QUERY_TOOL_NAME} (see the note above)."
        );
    }
    if input.short {
        return format!(
            "⚠️ SHAPED by OpenMyBot: {kept}; the rest is held as \"{handle}\": call {call} for exactly what you need."
        );
    }
    let example = if held.example.is_empty() {
        String::new()
    } else {
        format!(" e.g. {} or length(@).", held.example)
    };
    format!(
        "⚠️ SHAPED by OpenMyBot: result was {} chars; {kept}. The whole result is held as \"{handle}\" ({}). For the rest call {call} and select only the fields and rows you need,{example} Big answers are cut too; never ask for the whole thing.",
        grouped(input.original_chars),
        held.shape
    )
}

fn wrap(body: &str, banner: &str, footer: &str) -> String {
    format!("{banner}\n\n{body}\n\n{footer}")
}

struct Field {
    key: String,
    total: usize,
}

fn array_fields(value: &Value) -> Vec<Field> {
    match value {
        Value::Array(items) => vec![Field {
            key: String::new(),
            total: items.len(),
        }],
        Value::Object(map) => map
            .iter()
            .filter_map(|(key, value)| {
                value.as_array().map(|items| Field {
                    key: key.clone(),
                    total: items.len(),
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn items_of<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    match value {
        Value::Array(items) => items,
        _ => value
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    }
}

fn skeleton_len(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            let entries: usize = map
                .iter()
                .map(|(key, value)| {
                    stringified_len(key)
                        + 1
                        + if value.is_array() {
                            2
                        } else {
                            stringified_len(value)
                        }
                })
                .sum();
            2 + entries + map.len().saturating_sub(1)
        }
        _ => 2,
    }
}

struct Fit {
    kept: usize,
    used: usize,
}

fn fit_array(items: &[Value], budget: usize) -> Fit {
    let mut fit = Fit { kept: 0, used: 2 };
    for item in items {
        let cost = stringified_len(item) + usize::from(fit.kept > 0);
        if fit.kept > 0 && fit.used + cost > budget {
            break;
        }
        fit.kept += 1;
        fit.used += cost;
    }
    fit
}

struct Cut {
    dropped: Vec<Dropped>,
    len: usize,
}

fn plan_cut(value: &Value, fields: &[Field], room: usize) -> Option<Cut> {
    let skeleton = skeleton_len(value);
    if room <= skeleton {
        return None;
    }
    let share = (room - skeleton) / fields.len();
    if share == 0 {
        return None;
    }
    let mut len = if value.is_array() { 0 } else { skeleton };
    let mut dropped = Vec::with_capacity(fields.len());
    for field in fields {
        let fit = fit_array(items_of(value, &field.key), share);
        len += if value.is_array() {
            fit.used
        } else {
            fit.used - 2
        };
        dropped.push(Dropped {
            key: field.key.clone(),
            kept: fit.kept,
            total: field.total,
        });
    }
    Some(Cut { dropped, len })
}

fn apply_cut(value: &mut Value, dropped: &[Dropped]) {
    match value {
        Value::Array(items) => items.truncate(dropped[0].kept),
        Value::Object(map) => {
            for one in dropped {
                if let Some(Value::Array(items)) = map.get_mut(&one.key) {
                    items.truncate(one.kept);
                }
            }
        }
        _ => {}
    }
}

pub fn trim_structured(value: &mut Value, budget: usize) -> bool {
    let room = budget.max(MIN_BUDGET);
    if stringified_len(value) <= room {
        return false;
    }
    let fields = array_fields(value);
    if fields.is_empty() {
        return false;
    }
    let Some(cut) = plan_cut(value, &fields, room) else {
        return false;
    };
    if !cut.dropped.iter().any(|one| one.kept < one.total) || cut.len > room {
        return false;
    }
    apply_cut(value, &cut.dropped);
    true
}

pub fn trim_result_text(input: TrimInput) -> Option<Trimmed> {
    let text = input.text;
    let original_chars = utf16_len(text);
    let budget = normalize_result_budget(input.budget);
    if budget == 0 || original_chars <= budget {
        return None;
    }
    let mut parsed = input
        .parsed
        .or_else(|| serde_json::from_str::<Value>(text).ok());
    let fields = parsed.as_ref().map(array_fields).unwrap_or_default();
    let held = input.held;
    let banner =
        |dropped: &[Dropped], structural: bool, short: bool, footer: bool, kept_chars: usize| {
            truncation_banner(&Banner {
                original_chars,
                kept_chars,
                dropped,
                spill_path: input.spill_path,
                spill_hint: input.spill_hint,
                structural,
                short,
                held,
                footer,
            })
        };
    let widest_of = |short: bool| {
        let all: Vec<Dropped> = fields
            .iter()
            .map(|field| Dropped {
                key: field.key.clone(),
                kept: field.total.saturating_sub(1),
                total: field.total,
            })
            .collect();
        [(all.as_slice(), true), (&[][..], false)]
            .into_iter()
            .map(|(dropped, structural)| {
                utf16_len(&banner(dropped, structural, short, false, original_chars))
                    + utf16_len(&banner(
                        dropped,
                        structural,
                        short,
                        held.is_some(),
                        original_chars,
                    ))
            })
            .max()
            .unwrap_or(0)
    };
    let full_room = budget as i64 - (widest_of(false) as i64 + 4);
    let short = (full_room as f64) < budget as f64 / 2.0;
    let room = if short {
        budget as i64 - (widest_of(true) as i64 + 4)
    } else {
        full_room
    }
    .max(0) as usize;

    if !fields.is_empty()
        && let Some(value) = parsed.as_mut()
        && let Some(cut) = plan_cut(value, &fields, room)
        && cut.len <= room
    {
        apply_cut(value, &cut.dropped);
        let json = stringify(value);
        let head = banner(&cut.dropped, true, short, false, cut.len);
        let foot = banner(&cut.dropped, true, short, held.is_some(), cut.len);
        return Some(Trimmed {
            text: wrap(&json, &head, &foot),
            value: parsed,
        });
    }

    let cut = cut_at(text, room);
    let kept = utf16_len(cut);
    let wrapped = wrap(
        cut,
        &banner(&[], false, short, false, kept),
        &banner(&[], false, short, held.is_some(), kept),
    );
    let text = if utf16_len(&wrapped) <= budget {
        wrapped
    } else {
        format!("{}…", cut_at(text, budget - 1))
    };
    Some(Trimmed { text, value: None })
}
