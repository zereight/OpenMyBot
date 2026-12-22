//! When a routine runs (server/routine-schedules.ts, server/routine-intervals.ts and
//! packages/phone-protocol/src/routine-schedule.ts), read in this computer's local time. A cron rule names its own zone.

use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, Zoned};
use serde_json::{Value, json};

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
const MAX_DATE: f64 = 8.64e15;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
/// A weekly window can fall wholly in the hour a clock change skips, so the search goes past one such week.
const SEARCH: i64 = 16 * DAY;
const CRON_LAST_YEAR: i16 = 3_000;

pub enum Schedule {
    Once(i64),
    Daily { at: (i8, i8), days: Vec<i64> },
    Interval(Interval),
    Cron(Box<Cron>, TimeZone),
}

pub struct Interval {
    every: i64,
    anchor: i64,
    days: Option<Vec<i64>>,
    /// From the first minute of the day up to the second.
    window: Option<(i64, i64)>,
    ends: Option<i64>,
}

fn at(ms: i64, zone: &TimeZone) -> Option<Zoned> {
    let at = Timestamp::from_millisecond(ms).ok()?;
    Some(at.to_zoned(zone.clone()))
}

fn day_of(date: Date) -> i64 {
    date.weekday().to_sunday_zero_offset().into()
}

fn clock(text: &str) -> Option<(i8, i8)> {
    let (hour, minute) = text.split_once(':')?;
    let two = |part: &str| (part.len() == 2).then(|| part.parse::<i8>().ok()).flatten();
    let (hour, minute) = (two(hour)?, two(minute)?);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

fn whole(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE).then_some(number as i64)
}

fn listed_days(value: &Value) -> Vec<i64> {
    let days = value.as_array().into_iter().flatten().filter_map(whole);
    let mut days: Vec<i64> = days.filter(|day| (0..=6).contains(day)).collect();
    days.sort_unstable();
    days.dedup();
    if days.is_empty() {
        days = (0..=6).collect();
    }
    days
}

impl Schedule {
    /// The schedule as it is stored and what it means, or why it is refused in the Node server's words.
    pub fn read(value: &Value, after: i64) -> Result<(Value, Self), String> {
        let no = |why: &str| Err(why.to_owned());
        match value["type"].as_str() {
            Some("once") => {
                let Some(at) = value["at"].as_f64().filter(|at| at.abs() <= MAX_DATE) else {
                    return no("Choose a valid date and time");
                };
                Ok((
                    json!({ "type": "once", "at": value["at"] }),
                    Self::Once(at as i64),
                ))
            }
            Some("daily") => {
                let time = value["time"].as_str().unwrap_or_default();
                let Some(at) = clock(time) else {
                    return no("Time must use HH:MM");
                };
                let days = listed_days(&value["weekdays"]);
                let kept = json!({ "type": "daily", "time": time, "weekdays": days });
                Ok((kept, Self::Daily { at, days }))
            }
            Some("interval") => {
                let (kept, interval) = Interval::read(value)?;
                Ok((kept, Self::Interval(interval)))
            }
            Some("cron") => {
                let (kept, cron, zone) = Cron::read(value)?;
                if cron.next(after, &zone).is_none() {
                    return no("This cron expression has no future runs. Choose dates that exist.");
                }
                Ok((kept, Self::Cron(Box::new(cron), zone)))
            }
            Some("limit_reset") => {
                no("an automation that waits for a usage limit is not ported to omb-server")
            }
            _ => no("Choose a supported schedule"),
        }
    }

    pub fn is_once(&self) -> bool {
        matches!(self, Self::Once(_))
    }

    /// The first occurrence after `after`.
    pub fn next(&self, after: i64) -> Option<i64> {
        match self {
            Self::Once(at) => Some(*at).filter(|at| *at > after),
            Self::Daily {
                at: (hour, minute),
                days,
            } => {
                let zone = TimeZone::system();
                let today = at(after, &zone)?.date();
                (0..=8).find_map(|offset| {
                    let date = today.checked_add(offset.days()).ok()?;
                    let due = date.at(*hour, *minute, 0, 0).to_zoned(zone.clone()).ok()?;
                    let due = due.timestamp().as_millisecond();
                    (due > after && days.contains(&day_of(date))).then_some(due)
                })
            }
            Self::Interval(interval) => interval.next(after),
            Self::Cron(cron, zone) => cron.next(after, zone),
        }
    }

    /// From the occurrence at `first`, the newest at or before `now`, how many there are up to it, and the one before it.
    pub fn passed(&self, first: i64, now: i64) -> (i64, u64, i64) {
        const WALKED: u64 = 2_000;
        if let Self::Interval(interval) = self
            && !interval.restricted()
            && now > first
        {
            let steps = (now - first) / interval.every;
            let latest = first + steps * interval.every;
            return (latest, steps as u64 + 1, latest - interval.every);
        }
        let (mut latest, mut before, mut count) = (first, first, 1);
        while let Some(next) = self.next(latest).filter(|next| *next <= now) {
            if self.is_once() {
                break;
            }
            // Past this many the older ones are only counted, so the walk may start again nearer to now.
            if count == WALKED {
                let spacing = ((latest - first) / (count as i64 - 1)).max(MINUTE);
                let near = now - 4 * spacing.max(DAY);
                if let Some(near) = self.next(near.max(latest)).filter(|near| *near <= now) {
                    count += (((near - latest) / spacing).max(1)) as u64;
                    (before, latest) = (latest, near);
                    continue;
                }
            }
            (before, latest) = (latest, next);
            count += 1;
        }
        (latest, count, before)
    }

    /// An interval's newest occurrence at or before `now`, and whether a run of it may start then.
    pub fn may_start(&self, now: i64) -> Option<(Option<i64>, bool)> {
        let Self::Interval(interval) = self else {
            return None;
        };
        let latest = interval.latest(now);
        let same_day = |latest: i64| {
            let zone = TimeZone::system();
            at(latest, &zone).map(|at| at.date()) == at(now, &zone).map(|at| at.date())
        };
        let today = interval.days.is_none() && interval.window.is_none();
        let may = interval.allows(now) && (today || latest.is_some_and(same_day));
        Some((latest, may))
    }
}

impl Interval {
    fn read(value: &Value) -> Result<(Value, Self), String> {
        let no = |why: &str| why.to_owned();
        let every = whole(&value["everyMinutes"]).filter(|every| (5..=1_440).contains(every));
        let every = every.ok_or(no("Interval must be a whole number from 5 to 1440 minutes"))?;
        let time = |value: &Value| whole(value).filter(|at| *at >= 0 && *at as f64 <= MAX_DATE);
        let anchor = time(&value["anchorAt"]).ok_or(no("Choose a valid interval start time"))?;
        let mut kept = json!({ "type": "interval", "everyMinutes": every, "anchorAt": anchor });
        let days = match &value["weekdays"] {
            Value::Null => None,
            asked => {
                let asked = asked
                    .as_array()
                    .filter(|days| (1..=7).contains(&days.len()));
                let asked = asked.ok_or(no("Choose at least one valid interval day"))?;
                let days: Option<Vec<i64>> = asked
                    .iter()
                    .map(|day| whole(day).filter(|day| (0..=6).contains(day)))
                    .collect();
                let days = days.ok_or(no("Interval days must be whole numbers from 0 to 6"))?;
                let sorted = listed_days(&json!(days));
                if sorted.len() != days.len() {
                    return Err(no("Choose each interval day only once"));
                }
                Some(sorted).filter(|days| days.len() < 7)
            }
        };
        if let Some(days) = &days {
            kept["weekdays"] = json!(days);
        }
        let window = match &value["window"] {
            Value::Null => None,
            asked if !asked.is_object() => {
                return Err(no("Choose a valid interval time window"));
            }
            asked => {
                let minutes = |name: &str| {
                    let (hour, minute) = clock(asked[name].as_str()?)?;
                    Some(i64::from(hour) * 60 + i64::from(minute))
                };
                let (Some(start), Some(end)) = (minutes("start"), minutes("end")) else {
                    return Err(no("Interval window times must use HH:MM"));
                };
                if start >= end {
                    let why = "Interval window must start before it ends on the same day";
                    return Err(no(why));
                }
                if end - start < every {
                    let why = "Interval window must be at least as long as the interval";
                    return Err(no(why));
                }
                kept["window"] = json!({ "start": asked["start"], "end": asked["end"] });
                Some((start, end))
            }
        };
        let ends = match &value["endsAt"] {
            Value::Null => None,
            asked => {
                let ends = time(asked).filter(|ends| *ends >= anchor);
                let why = "Choose a valid interval end time after its start";
                kept["endsAt"] = asked.clone();
                Some(ends.ok_or(no(why))?)
            }
        };
        let every = every * MINUTE;
        let read = Self {
            every,
            anchor,
            days,
            window,
            ends,
        };
        Ok((kept, read))
    }

    fn restricted(&self) -> bool {
        self.days.is_some() || self.window.is_some() || self.ends.is_some()
    }

    fn allows(&self, ms: i64) -> bool {
        if self.ends.is_some_and(|ends| ms > ends) {
            return false;
        }
        let Some(local) = at(ms, &TimeZone::system()) else {
            return false;
        };
        let minute = i64::from(local.hour()) * 60 + i64::from(local.minute());
        self.days
            .as_ref()
            .is_none_or(|days| days.contains(&day_of(local.date())))
            && self
                .window
                .is_none_or(|(start, end)| (start..end).contains(&minute))
    }

    fn next(&self, after: i64) -> Option<i64> {
        let mut due = if self.anchor > after {
            self.anchor
        } else {
            self.anchor + ((after - self.anchor) / self.every + 1) * self.every
        };
        for _ in 0..SEARCH / self.every + 3 {
            if self.ends.is_some_and(|ends| due > ends) {
                return None;
            }
            if self.allows(due) {
                return Some(due);
            }
            due += self.every;
        }
        None
    }

    fn latest(&self, now: i64) -> Option<i64> {
        let ceiling = self.ends.map_or(now, |ends| ends.min(now));
        if self.anchor > ceiling {
            return None;
        }
        let mut due = self.anchor + (ceiling - self.anchor) / self.every * self.every;
        for _ in 0..SEARCH / self.every + 3 {
            if self.allows(due) {
                return Some(due);
            }
            due -= self.every;
            if due < self.anchor {
                return None;
            }
        }
        None
    }
}

/// Five fields as the croner package reads them.
pub struct Cron {
    minutes: Vec<bool>,
    hours: Vec<bool>,
    days: Vec<bool>,
    months: Vec<bool>,
    weekdays: Vec<bool>,
    last_day: bool,
    /// The working day nearest to each of these days.
    near: Vec<i8>,
    /// A weekday in one week of the month: its first is 1, its last is 0.
    nth: Vec<(i64, i8)>,
    any_day: bool,
    any_weekday: bool,
    /// Both the day of the month and the weekday have to fit.
    both: bool,
}

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

fn field(text: &str, from: usize, to: usize) -> Option<Vec<bool>> {
    let mut on = vec![false; to + 1];
    let number = |text: &str| {
        let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        let number = digits.then(|| text.parse::<usize>().ok()).flatten()?;
        (from..=to).contains(&number).then_some(number)
    };
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, Some(step)),
            None => (part, None),
        };
        let step = match step {
            None => 1,
            Some(step) => step
                .parse::<usize>()
                .ok()
                .filter(|step| (1..=to).contains(step))?,
        };
        let (first, last) = if range == "*" {
            (from, to)
        } else if let Some((first, last)) = range.split_once('-') {
            (number(first)?, number(last)?)
        } else if part.contains('/') {
            return None;
        } else {
            (number(range)?, number(range)?)
        };
        if first > last {
            return None;
        }
        (first..=last).step_by(step).for_each(|at| on[at] = true);
    }
    Some(on)
}

fn named(text: &str, names: &[&str], first: usize) -> String {
    let mut text = text.to_ascii_uppercase();
    for (at, name) in names.iter().enumerate() {
        text = text.replace(name, &(at + first).to_string());
    }
    text
}

impl Cron {
    fn read(value: &Value) -> Result<(Value, Self, TimeZone), String> {
        let asked = value
            .as_object()
            .filter(|_| value["expression"].is_string());
        let asked = asked.ok_or("Choose a valid cron schedule")?;
        let known = ["type", "expression", "timeZone"];
        if asked.keys().any(|key| !known.contains(&key.as_str())) {
            return Err("Cron schedules accept only type, expression and timeZone; start/end dates and other restrictions are not supported".into());
        }
        let expression = value["expression"].as_str().unwrap_or_default();
        let parts: Vec<&str> = expression.split_whitespace().collect();
        let expression = parts.join(" ");
        if expression.len() > 256 || parts.len() != 5 || expression.contains('@') {
            return Err("Cron must have five fields: minute hour day-of-month month weekday (no seconds, year, or macros)".into());
        }
        let zone = value["timeZone"].as_str().unwrap_or_default().trim();
        if zone != "UTC" && (!zone.contains('/') || zone.len() > 128) {
            let why = "Choose an IANA timezone such as America/New_York, Asia/Kolkata, or UTC";
            return Err(why.into());
        }
        let found = TimeZone::get(zone).map_err(
            |_| "Choose a valid IANA timezone such as America/New_York, Asia/Kolkata, or UTC",
        )?;
        let cron = Self::of(&parts).ok_or_else(|| {
            format!("Invalid cron expression: “{expression}” is not one OpenMyBot can read")
        })?;
        let kept = json!({ "type": "cron", "expression": expression, "timeZone": zone });
        Ok((kept, cron, found))
    }

    fn of(parts: &[&str]) -> Option<Self> {
        let both = parts[4].starts_with('+');
        let weekday = parts[4].trim_start_matches('+');
        let (any_day, any_weekday) = (parts[2] == "*", weekday == "*");
        let (mut last_day, mut near, mut plain) = (false, Vec::new(), Vec::new());
        for part in parts[2].replace('?', "*").split(',').map(str::to_uppercase) {
            if part == "L" {
                last_day = true;
            } else if let Some(day) = part.strip_suffix('W') {
                near.push(day.parse().ok().filter(|day| (1..=31).contains(day))?);
            } else {
                plain.push(part);
            }
        }
        let days = if plain.is_empty() {
            vec![false; 32]
        } else {
            field(&plain.join(","), 1, 31)?
        };
        let (mut nth, mut plain) = (Vec::new(), Vec::new());
        for part in named(&weekday.replace('?', "*"), &WEEKDAYS, 0).split(',') {
            let day = |text: &str| Some(text.parse::<i64>().ok().filter(|day| *day <= 7)? % 7);
            if let Some((weekday, week)) = part.split_once('#') {
                let week = if week == "L" {
                    0
                } else {
                    week.parse().ok().filter(|week| (1..=5).contains(week))?
                };
                nth.push((day(weekday)?, week));
            } else if let Some(weekday) = part.strip_suffix('L') {
                nth.push((day(weekday)?, 0));
            } else {
                plain.push(part.to_owned());
            }
        }
        let mut weekdays = if plain.is_empty() {
            vec![false; 8]
        } else {
            field(&plain.join(","), 0, 7)?
        };
        weekdays[0] |= weekdays[7];
        Some(Self {
            minutes: field(&parts[0].replace('?', "*"), 0, 59)?,
            hours: field(&parts[1].replace('?', "*"), 0, 23)?,
            days,
            months: field(&named(&parts[3].replace('?', "*"), &MONTHS, 1), 1, 12)?,
            weekdays,
            last_day,
            near,
            nth,
            any_day,
            any_weekday,
            both,
        })
    }

    fn on(&self, date: Date) -> bool {
        let (day, last) = (date.day(), date.days_in_month());
        let nearest = |wanted: i8| {
            let Ok(wanted) = Date::new(date.year(), date.month(), wanted) else {
                return false;
            };
            let moved = match wanted.weekday() {
                Weekday::Saturday if wanted.day() > 1 => wanted.day() - 1,
                Weekday::Saturday => wanted.day() + 2,
                Weekday::Sunday if wanted.day() < last => wanted.day() + 1,
                Weekday::Sunday => wanted.day() - 2,
                _ => wanted.day(),
            };
            day == moved
        };
        let by_day = self.days[day as usize]
            || (self.last_day && day == last)
            || self.near.iter().any(|day| nearest(*day));
        let weekday = day_of(date);
        let by_weekday = self.weekdays[weekday as usize]
            || self.nth.iter().any(|(wanted, week)| {
                *wanted == weekday
                    && if *week == 0 {
                        day > last - 7
                    } else {
                        (day - 1) / 7 + 1 == *week
                    }
            });
        if self.any_day || self.any_weekday || self.both {
            by_day && by_weekday
        } else {
            by_day || by_weekday
        }
    }

    /// A clock time the zone skips moves past the gap; one it repeats counts the first time only.
    fn next(&self, after: i64, zone: &TimeZone) -> Option<i64> {
        let mut date = at(after, zone)?.date();
        while date.year() < CRON_LAST_YEAR {
            if !self.months[date.month() as usize] {
                date = date.last_of_month().tomorrow().ok()?;
                continue;
            }
            if self.on(date) {
                for hour in (0..24).filter(|hour| self.hours[*hour as usize]) {
                    for minute in (0..60).filter(|minute| self.minutes[*minute as usize]) {
                        let due = date.at(hour, minute, 0, 0).to_zoned(zone.clone()).ok()?;
                        let due = due.timestamp().as_millisecond();
                        if due > after {
                            return Some(due);
                        }
                    }
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_runs_when_the_node_server_would_run_it() {
        let vectors: Value = serde_json::from_str(include_str!("schedule.vectors.json")).unwrap();
        for case in vectors["cases"].as_array().unwrap() {
            let after = case["after"].as_i64().unwrap();
            match Schedule::read(&case["schedule"], after) {
                Err(why) => {
                    let said = case["refused"].as_str();
                    let cron = said.is_some_and(|said| said.starts_with("Invalid cron"));
                    assert!(
                        said == Some(&why) || (cron && why.starts_with("Invalid cron")),
                        "{case}: {why}"
                    );
                }
                Ok((kept, schedule)) => {
                    assert_eq!(kept, case["kept"], "{case}");
                    if case["local"] == true
                        && jiff::tz::TimeZone::system().iana_name() != vectors["zone"].as_str()
                    {
                        continue;
                    }
                    let mut runs = Vec::new();
                    let mut from = after;
                    while let Some(next) = schedule.next(from).filter(|_| runs.len() < 6) {
                        runs.push(next);
                        from = next;
                    }
                    assert_eq!(json!(runs), case["runs"], "{case}");
                    if let Some((latest, _)) = schedule.may_start(case["now"].as_i64().unwrap()) {
                        assert_eq!(json!(latest), case["latest"], "{case}");
                    }
                    if let Some(first) = runs.first() {
                        let (latest, count, _) =
                            schedule.passed(*first, case["now"].as_i64().unwrap());
                        assert_eq!(json!([latest, count]), case["passed"], "{case}");
                    }
                }
            }
        }
    }
}
