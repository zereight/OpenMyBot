use std::{
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::json;

use crate::{
    guardrails::{LogTarget, Verdict},
    json::{cut_at, stringify, utf16_len},
    redact::redact_secrets_in_text,
};

const EXCERPT_RADIUS: usize = 80;
const MATCH_MARK: char = '\0';

fn units(text: &str, from: usize, to: usize) -> &str {
    let end = cut_at(text, to);
    let kept = cut_at(end, from);
    let start = if utf16_len(kept) < from {
        kept.len()
            + end
                .get(kept.len()..)
                .and_then(|rest| rest.chars().next())
                .map_or(0, char::len_utf8)
    } else {
        kept.len()
    };
    end.get(start..).unwrap_or_default()
}

/// The text around a rule's first match, masked whole before it is cut, so a secret the window's edge splits still
/// loses the name that marks it.
pub fn observation_excerpt(text: &str, index: usize) -> String {
    let before = cut_at(text, index);
    let after = text.get(before.len()..).unwrap_or_default();
    let masked = redact_secrets_in_text(&format!("{before}{MATCH_MARK}{after}"));
    let centre = masked
        .find(MATCH_MARK)
        .map_or(0, |at| utf16_len(masked.get(..at).unwrap_or_default()));
    let shown = masked.replacen(MATCH_MARK, "", 1);
    units(
        &shown,
        centre.saturating_sub(EXCERPT_RADIUS),
        centre + EXCERPT_RADIUS,
    )
    .to_owned()
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// A time as `Date.prototype.toISOString` writes it, for years 0 to 9999.
pub fn iso_time(unix_ms: u64) -> String {
    let ms = i64::try_from(unix_ms).unwrap_or(i64::MAX);
    let (year, month, day) = civil(ms.div_euclid(86_400_000));
    let of_day = ms.rem_euclid(86_400_000);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    )
}

/// One NDJSON line per log-mode rule the verdict observed, as `server/tool-guardrail-log.ts` writes them.
pub fn observation_rows(
    target: &LogTarget,
    server: &str,
    name: &str,
    verdict: &Verdict,
    at: &str,
) -> String {
    verdict
        .observed
        .iter()
        .map(|observation| {
            let row = json!({
                "at": at,
                "botId": target.bot_id,
                "ruleId": observation.rule_id,
                "tool": format!("mcp:{server}:{name}"),
                "blockedBy": verdict.blocking.map(|rule| rule.id.as_str()),
                "excerpt": observation_excerpt(&observation.text, observation.index),
            });
            format!("{}\n", stringify(&row))
        })
        .collect()
}

/// Appends the rows to the month's file. A write that fails is dropped: a log-mode rule never turns into a block.
pub fn record_observations(
    target: Option<&LogTarget>,
    server: &str,
    name: &str,
    verdict: &Verdict,
) {
    let Some(target) = target else { return };
    if verdict.observed.is_empty() {
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    let at = iso_time(now);
    let rows = observation_rows(target, server, name, verdict, &at);
    let _ = DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&target.dir);
    let file = Path::new(&target.dir).join(format!("{}.ndjson", at.get(..7).unwrap_or_default()));
    if let Ok(mut file) = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(file)
    {
        let _ = file.write_all(rows.as_bytes());
    }
}
