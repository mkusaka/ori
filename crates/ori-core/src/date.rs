//! Git-compatible commit dates, parsing, approximation, and display.
//!
//! The representation stores the UTC epoch second and the original numeric
//! offset (minutes east of UTC). Local display modes accept a POSIX `TZ`
//! string or a zoneinfo name; no process-global timezone state is changed.

use std::fmt;
use std::fs;

use crate::{Error, Result};

const DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Date {
    /// Seconds since 1970-01-01 00:00:00 UTC.
    pub timestamp: i64,
    /// Minutes east of UTC, as represented in Git's `±HHMM` field.
    pub offset_minutes: i32,
}

impl Date {
    pub const fn new(timestamp: i64, offset_minutes: i32) -> Self {
        Self {
            timestamp,
            offset_minutes,
        }
    }

    /// Canonical Git-style wall-clock date and numeric offset.
    pub fn to_git_string(self) -> String {
        let parts = self.parts_at_offset(self.offset_minutes);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
            parts.year,
            parts.month,
            parts.day,
            parts.hour,
            parts.minute,
            parts.second,
            offset_text(self.offset_minutes)
        )
    }

    /// Human-readable form useful in diagnostics and tests.
    pub fn relative(self, now: i64) -> String {
        relative_date(self.timestamp, now)
    }

    fn parts_at_offset(self, offset: i32) -> Parts {
        civil_parts(self.timestamp.saturating_add(i64::from(offset) * 60))
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&(*self).to_git_string())
    }
}

#[derive(Clone, Copy, Debug)]
struct Parts {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

#[derive(Clone, Debug)]
struct ZoneInfo {
    offset: i32,
    abbreviation: String,
}

/// Parse a strict Git date. The `tz` argument is used when the input omits an
/// explicit offset; it is interpreted as POSIX TZ syntax or a zoneinfo name.
pub fn parse_with_tz(input: &str, tz: &str) -> Result<Date> {
    let text = input.trim();
    if text.is_empty() {
        return Err(Error::fatal("invalid date"));
    }

    if let Some(raw) = text.strip_prefix('@') {
        let fields: Vec<&str> = raw.split_whitespace().collect();
        if let [epoch] = fields.as_slice() {
            let timestamp = epoch
                .parse::<i64>()
                .map_err(|_| Error::fatal("invalid date"))?;
            if timestamp < 0 {
                return Err(Error::fatal("invalid date"));
            }
            return Ok(Date::new(timestamp, zone_info(tz, timestamp).offset));
        }
        return parse_raw(raw, true);
    }
    if let Some(raw) = parse_raw_if_obvious(text) {
        return raw;
    }
    if let Ok(timestamp) = text.parse::<i64>()
        && timestamp >= 100_000_000
    {
        return Ok(Date::new(timestamp, zone_info(tz, timestamp).offset));
    }
    if let Some(date) = parse_iso_or_civil(text, tz)? {
        return Ok(date);
    }
    if let Some(date) = parse_rfc2822(text, tz)? {
        return Ok(date);
    }
    Err(Error::fatal("invalid date"))
}

/// Parse a date using the current `TZ` setting, defaulting to UTC.
pub fn parse(input: &str) -> Result<Date> {
    let tz = std::env::var("TZ").unwrap_or_else(|_| "UTC".to_owned());
    parse_with_tz(input, &tz)
}

fn parse_raw_if_obvious(text: &str) -> Option<Result<Date>> {
    let mut fields = text.split_whitespace();
    let epoch = fields.next()?;
    let zone = fields.next()?;
    if fields.next().is_some() || !zone.starts_with(['+', '-']) {
        return None;
    }
    let numeric = epoch.parse::<i64>().ok();
    if numeric.is_none() || numeric.is_some_and(|value| value.unsigned_abs() < 100_000_000) {
        return None;
    }
    Some(parse_raw(text, false))
}

fn parse_raw(raw: &str, forced: bool) -> Result<Date> {
    let mut fields = raw.split_whitespace();
    let epoch = fields.next().ok_or_else(|| Error::fatal("invalid date"))?;
    let zone = fields.next().ok_or_else(|| Error::fatal("invalid date"))?;
    if fields.next().is_some() {
        return Err(Error::fatal("invalid date"));
    }
    let timestamp = epoch
        .parse::<i64>()
        .map_err(|_| Error::fatal("invalid date"))?;
    let offset = parse_git_offset(zone).ok_or_else(|| Error::fatal("invalid date"))?;
    if timestamp < 0 {
        return Err(Error::fatal("invalid date"));
    }
    if !forced && timestamp.unsigned_abs() < 100_000_000 {
        return Err(Error::fatal("invalid date"));
    }
    Ok(Date::new(timestamp, offset))
}

fn parse_iso_or_civil(text: &str, tz: &str) -> Result<Option<Date>> {
    // Split a compact or delimited date from its time, retaining timezone text
    // attached directly to the time (`...T12:00:00-04:00`).
    let normalized = text.replace(['T', 't'], " ");
    let mut words = normalized.split_whitespace();
    let date_word = match words.next() {
        Some(word) => word,
        None => return Ok(None),
    };
    let time_word = words.next();
    let trailing_zone = words.next();
    if words.next().is_some() {
        return Ok(None);
    }

    let Some((year, month, day)) = parse_calendar_date(date_word) else {
        return Ok(None);
    };
    let Some(time_word) = time_word else {
        // The strict Git date parser intentionally requires a time of day.
        return Ok(None);
    };
    let (hour, minute, second, embedded_zone) = match parse_clock(time_word) {
        Some(value) => value,
        None => return Ok(None),
    };
    let zone = embedded_zone
        .or_else(|| trailing_zone.and_then(parse_git_offset))
        .or_else(|| {
            trailing_zone
                .filter(|value| value.eq_ignore_ascii_case("z"))
                .map(|_| 0)
        })
        .unwrap_or_else(|| offset_for_wall_time(year, month, day, hour, minute, second, tz));
    build_date(year, month, day, hour, minute, second, zone).map(Some)
}

fn parse_calendar_date(value: &str) -> Option<(i64, u32, u32)> {
    let parts: Vec<&str> = value.split(['-', '.']).collect();
    if parts.len() == 3 && parts[0].len() == 4 {
        let year = parts[0].parse::<i64>().ok()?;
        let month = parts[1].parse::<u32>().ok()?;
        let day = parts[2].parse::<u32>().ok()?;
        return Some((year, month, day));
    }
    if parts.len() == 3 && value.contains('.') && parts[2].len() == 4 {
        return Some((
            parts[2].parse().ok()?,
            parts[1].parse().ok()?,
            parts[0].parse().ok()?,
        ));
    }
    if let [month, day, year] = value.split('/').collect::<Vec<_>>().as_slice() {
        return Some((year.parse().ok()?, month.parse().ok()?, day.parse().ok()?));
    }
    if value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some((
            value[0..4].parse().ok()?,
            value[4..6].parse().ok()?,
            value[6..8].parse().ok()?,
        ));
    }
    None
}

fn parse_clock(value: &str) -> Option<(u32, u32, u32, Option<i32>)> {
    let mut body = value;
    let mut embedded_zone = None;
    // An ISO offset follows a time value; don't mistake the date's hyphens,
    // since this function receives only the time token.
    if let Some(index) = value
        .char_indices()
        .skip(1)
        .find_map(|(index, byte)| ((byte == '+' || byte == '-') && index >= 2).then_some(index))
    {
        let (time, zone) = value.split_at(index);
        if let Some(offset) = parse_git_offset(zone) {
            body = time;
            embedded_zone = Some(offset);
        }
    }
    let body = body.split('.').next().unwrap_or(body);
    let (hour, minute, second) = if body.contains(':') {
        let chunks: Vec<&str> = body.split(':').collect();
        match chunks.as_slice() {
            [hour] => (hour.parse().ok()?, 0, 0),
            [hour, minute] => (hour.parse().ok()?, minute.parse().ok()?, 0),
            [hour, minute, second] => (
                hour.parse().ok()?,
                minute.parse().ok()?,
                second.parse().ok()?,
            ),
            _ => return None,
        }
    } else {
        match body.len() {
            1 | 2 => (body.parse().ok()?, 0, 0),
            4 => (body[0..2].parse().ok()?, body[2..4].parse().ok()?, 0),
            6 => (
                body[0..2].parse().ok()?,
                body[2..4].parse().ok()?,
                body[4..6].parse().ok()?,
            ),
            _ => return None,
        }
    };
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second, embedded_zone))
}

fn parse_rfc2822(text: &str, tz: &str) -> Result<Option<Date>> {
    let cleaned = text.split_once(',').map_or(text, |(_, rest)| rest.trim());
    let fields: Vec<&str> = cleaned.split_whitespace().collect();
    if fields.len() < 4 {
        return Ok(None);
    }
    let (day, month, year, clock, zone) = match fields.as_slice() {
        [day, month, year, clock] => (*day, *month, *year, *clock, None),
        [day, month, year, clock, zone] => (*day, *month, *year, *clock, Some(*zone)),
        _ => return Ok(None),
    };
    let (Some(day), Some(month), Some(year)) = (
        day.parse::<u32>().ok(),
        month_number(month),
        year.parse::<i64>().ok(),
    ) else {
        return Ok(None);
    };
    let Some((hour, minute, second, embedded)) = parse_clock(clock) else {
        return Ok(None);
    };
    let offset = embedded
        .or_else(|| zone.and_then(parse_git_offset))
        .unwrap_or_else(|| offset_for_wall_time(year, month, day, hour, minute, second, tz));
    build_date(year, month, day, hour, minute, second, offset).map(Some)
}

fn offset_for_wall_time(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    tz: &str,
) -> i32 {
    let wall =
        days_from_civil(year, month, day) * DAY + i64::from(hour * 3600 + minute * 60 + second);
    offset_for_wall_seconds(wall, tz)
}

fn offset_for_wall_seconds(wall: i64, tz: &str) -> i32 {
    let initial = zone_info(tz, wall).offset;
    zone_info(tz, wall - i64::from(initial) * 60).offset
}

fn build_date(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    offset: i32,
) -> Result<Date> {
    if year < 1970
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
        || offset.abs() > 24 * 60
    {
        return Err(Error::fatal("invalid date"));
    }
    let days = days_from_civil(year, month, day);
    let wall = days
        .checked_mul(DAY)
        .and_then(|value| value.checked_add(i64::from(hour * 3600 + minute * 60 + second)))
        .ok_or_else(|| Error::fatal("invalid date"))?;
    let timestamp = wall
        .checked_sub(i64::from(offset) * 60)
        .ok_or_else(|| Error::fatal("invalid date"))?;
    if timestamp < 0 || civil_parts(timestamp).year > 2099 {
        return Err(Error::fatal("invalid date"));
    }
    Ok(Date::new(timestamp, offset))
}

fn parse_git_offset(text: &str) -> Option<i32> {
    let bytes = text.as_bytes();
    if bytes.len() < 3 || !matches!(bytes[0], b'+' | b'-') {
        return None;
    }
    let sign = if bytes[0] == b'+' { 1 } else { -1 };
    let body = &text[1..];
    let (hours, minutes) = if let Some((hours, minutes)) = body.split_once(':') {
        (hours.parse::<i32>().ok()?, minutes.parse::<i32>().ok()?)
    } else if body.len() <= 2 {
        (body.parse::<i32>().ok()?, 0)
    } else if body.len() == 4 {
        (
            body[..2].parse::<i32>().ok()?,
            body[2..].parse::<i32>().ok()?,
        )
    } else {
        return None;
    };
    if hours > 24 || minutes > 59 || (hours == 24 && minutes != 0) {
        return None;
    }
    Some(sign * (hours * 60 + minutes))
}

fn offset_text(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let magnitude = offset.unsigned_abs();
    format!("{sign}{:02}{:02}", magnitude / 60, magnitude % 60)
}

/// Parse an approximate user date against a fixed timestamp. This supports
/// Git's common relative units, calendar dates, weekdays, clocks, and special
/// terms without consulting the wall clock.
pub fn approxidate_with_tz(input: &str, now: i64, tz: &str) -> Result<Date> {
    let text = input.trim();
    if text.is_empty() {
        return Err(Error::fatal("invalid date"));
    }
    if let Some(raw) = text.strip_prefix('@') {
        return parse_raw(raw, true);
    }
    if let Ok(date) = parse_with_tz(text, tz) {
        return Ok(date);
    }

    let now_offset = zone_info(tz, now).offset;
    let now_date = Date::new(now, now_offset);
    let base = now_date.parts_at_offset(now_offset);
    let lower = text.to_ascii_lowercase();
    let normalized = lower.replace(['.', ','], " ");
    let words: Vec<&str> = normalized.split_whitespace().collect();
    if words.contains(&"never") {
        return Ok(Date::new(0, 0));
    }
    if words.contains(&"now") {
        return Ok(now_date);
    }
    if let [year, zone] = words.as_slice()
        && year.len() == 4
        && year.bytes().all(|byte| byte.is_ascii_digit())
        && let (Ok(year), Some(offset)) = (year.parse::<i64>(), parse_git_offset(zone))
    {
        return build_date(
            year,
            base.month,
            base.day,
            base.hour,
            base.minute,
            base.second,
            offset,
        );
    }

    let mut year = base.year;
    let mut month = base.month;
    let mut day = base.day;
    let mut hour = base.hour;
    let mut minute = base.minute;
    let mut second = base.second;
    let mut explicit_date = false;
    let mut month_word = None;
    let mut ordinal_day = None;
    let mut explicit_year = None;
    let mut explicit_clock = None;
    let mut weekday = None;
    let mut last_weekday = false;
    let mut today_or_yesterday = 0_i64;
    let mut relative_seconds = 0_i64;
    // Git's approximate parser treats unqualified relative quantities as past;
    // the word "in" does not turn the expression into a future date.

    // Numeric and ISO-like dates take precedence over word tokenization.
    if let Some((y, m, d)) = parse_approx_numeric_date(text, base.year) {
        (year, month, day) = (y, m, d);
        explicit_date = true;
    } else {
        for (word_index, word) in words.iter().enumerate() {
            if let Some(found) = month_number(word) {
                month_word = Some(found);
                if let Some(next) = words.get(word_index + 1) {
                    let digits: String = next.chars().take_while(char::is_ascii_digit).collect();
                    if !digits.is_empty() {
                        let parsed = digits.parse::<u32>().ok();
                        if parsed.is_some_and(|day| day <= 31) {
                            ordinal_day = parsed;
                        }
                    }
                    if next.len() == 4 && next.bytes().all(|byte| byte.is_ascii_digit()) {
                        explicit_year = next.parse::<i64>().ok();
                    }
                }
                if ordinal_day.is_none() && word_index > 0 {
                    ordinal_day = words[word_index - 1].parse::<u32>().ok();
                }
                if let Some(next) = words.get(word_index + 2)
                    && next.len() == 4
                    && next.bytes().all(|byte| byte.is_ascii_digit())
                {
                    explicit_year = next.parse::<i64>().ok();
                }
            }
            if let Some((h, m, s)) = parse_approx_clock(word) {
                explicit_clock = Some((h, m, s));
            }
            if let Some(day_of_week) = weekday_number(word) {
                weekday = Some(day_of_week);
                if word_index > 0 && words.get(word_index - 1) == Some(&"last") {
                    last_weekday = true;
                }
            }
            if *word == "yesterday" {
                today_or_yesterday = -1;
            } else if *word == "tomorrow" {
                today_or_yesterday = 1;
            } else if *word == "today" {
                today_or_yesterday = 0;
                explicit_date = true;
                (year, month, day) = (base.year, base.month, base.day);
            }
            if let Ok(number) = word.parse::<i64>()
                && let Some(unit) = words.get(word_index + 1)
                && let Some(seconds) = relative_unit_seconds(unit)
            {
                relative_seconds = relative_seconds.saturating_add(number.saturating_mul(seconds));
            }
        }
        if let Some(found_month) = month_word {
            month = found_month;
            day = ordinal_day.unwrap_or(base.day);
            year = explicit_year.unwrap_or(base.year);
            // Git's parser treats a month plus a relative day word as the
            // current day in that month; it also lets `today` reset the day.
            if today_or_yesterday != 0 || words.contains(&"today") {
                day = base.day;
            }
            explicit_date = true;
        }
    }

    if words.contains(&"noon") {
        explicit_clock = Some((12, 0, 0));
    } else if words.contains(&"midnight") {
        explicit_clock = Some((0, 0, 0));
    }
    if explicit_clock.is_none() && words.contains(&"pm") {
        explicit_clock = Some((12, 0, 0));
    }
    if let Some((h, m, s)) = explicit_clock {
        (hour, minute, second) = (h, m, s);
        if words.iter().any(|word| matches!(*word, "pm" | "p.m.")) && h < 12 {
            hour += 12;
        }
        if words.iter().any(|word| matches!(*word, "am" | "a.m.")) && h == 12 {
            hour = 0;
        }
    }
    if lower.contains("tea") {
        explicit_clock = Some((17, 0, 0));
        (hour, minute, second) = (17, 0, 0);
    }

    let mut date_days = days_from_civil(year, month, day);
    let current_day = days_from_civil(base.year, base.month, base.day);
    if words.contains(&"today") {
        date_days = if month_word.is_some() {
            days_from_civil(year, month, day)
        } else {
            current_day
        };
    } else if today_or_yesterday == -1 {
        date_days = if explicit_date && month_word.is_some() {
            days_from_civil(year, month, base.day)
        } else if explicit_date {
            date_days
        } else {
            current_day
        };
        date_days -= 1;
    } else if today_or_yesterday == 1 {
        date_days = current_day + 1;
    }

    if let Some(weekday) = weekday.filter(|_| last_weekday) {
        let current_weekday = (date_days + 4).rem_euclid(7) as u32;
        let mut days_back = (current_weekday + 7 - weekday) % 7;
        if days_back == 0 {
            days_back = 7;
        }
        date_days -= i64::from(days_back);
        explicit_date = true;
    }

    // Relative month/year quantities use calendar arithmetic; smaller units
    // use elapsed seconds. Git treats unqualified relative quantities as past.
    let mut calendar_months = 0_i64;
    for (index, word) in words.iter().enumerate() {
        if let Ok(number) = word.parse::<i64>()
            && let Some(unit) = words.get(index + 1)
        {
            if unit.starts_with("month") {
                calendar_months += number;
            }
            if unit.starts_with("year") {
                calendar_months += number * 12;
            }
        }
    }
    calendar_months = -calendar_months;
    relative_seconds = -relative_seconds;
    if calendar_months != 0 {
        let total_months =
            year.saturating_mul(12).saturating_add(i64::from(month - 1)) + calendar_months;
        year = total_months.div_euclid(12);
        month = total_months.rem_euclid(12) as u32 + 1;
        date_days = days_from_civil(year, month, day);
        explicit_date = true;
    }

    // `10am noon` is accepted by Git as a clock on the previous day.
    if lower.contains("am") && words.contains(&"noon") && !words.contains(&"today") {
        date_days -= 1;
    }

    if !explicit_date && relative_seconds != 0 {
        let timestamp = now.saturating_add(relative_seconds);
        let local = timestamp.saturating_add(i64::from(now_offset) * 60);
        let p = civil_parts(local);
        (year, month, day, hour, minute, second) =
            (p.year, p.month, p.day, p.hour, p.minute, p.second);
        if let Some((clock_hour, clock_minute, clock_second)) = explicit_clock {
            (hour, minute, second) = (clock_hour, clock_minute, clock_second);
        }
        date_days = days_from_civil(year, month, day);
    } else {
        date_days = date_days.saturating_add(relative_seconds.div_euclid(DAY));
        if relative_seconds.rem_euclid(DAY) != 0 {
            let clock_seconds =
                i64::from(hour * 3600 + minute * 60 + second) + relative_seconds.rem_euclid(DAY);
            date_days = date_days.saturating_add(clock_seconds.div_euclid(DAY));
            let daytime = clock_seconds.rem_euclid(DAY) as u32;
            hour = daytime / 3600;
            minute = daytime % 3600 / 60;
            second = daytime % 60;
        }
    }

    // `yesterday` keeps the current wall-clock time unless a clock was given.
    if (today_or_yesterday != 0 || words.contains(&"today")) && explicit_clock.is_none() {
        hour = base.hour;
        minute = base.minute;
        second = base.second;
    }
    if words.contains(&"today") && explicit_clock.is_none() {
        hour = 0;
        minute = 0;
        second = 0;
    }

    let target_wall = date_days
        .saturating_mul(DAY)
        .saturating_add(i64::from(hour * 3600 + minute * 60 + second));
    let target_offset = offset_for_wall_seconds(target_wall, tz);
    let target = Date::new(
        target_wall.saturating_sub(i64::from(target_offset) * 60),
        target_offset,
    );
    Ok(target)
}

pub fn approxidate(input: &str, now: i64) -> Result<Date> {
    let tz = std::env::var("TZ").unwrap_or_else(|_| "UTC".to_owned());
    approxidate_with_tz(input, now, &tz)
}

fn parse_approx_numeric_date(text: &str, current_year: i64) -> Option<(i64, u32, u32)> {
    let slash: Vec<&str> = text.split('/').collect();
    if let [month_or_day, day_or_month] = slash.as_slice() {
        let first = month_or_day.parse::<u32>().ok()?;
        let second = day_or_month.parse::<u32>().ok()?;
        return if first > 12 {
            Some((current_year, second, first))
        } else {
            Some((current_year, first, second))
        };
    }
    if let [month, day, year] = slash.as_slice() {
        let year = parse_approx_year(year)?;
        return Some((year, month.parse().ok()?, day.parse().ok()?));
    }
    let dot: Vec<&str> = text.split('.').collect();
    if let [day, month] = dot.as_slice() {
        return Some((current_year, month.parse().ok()?, day.parse().ok()?));
    }
    if let [day, month, year] = dot.as_slice() {
        return Some((
            parse_approx_year(year)?,
            month.parse().ok()?,
            day.parse().ok()?,
        ));
    }
    parse_calendar_date(text)
}

fn parse_approx_year(value: &str) -> Option<i64> {
    let year = value.parse::<i64>().ok()?;
    Some(if value.len() == 2 { year + 2000 } else { year })
}

fn parse_approx_clock(word: &str) -> Option<(u32, u32, u32)> {
    let lower = word.to_ascii_lowercase();
    let (body, suffix) = if let Some(body) = lower.strip_suffix("am") {
        (body, Some("am"))
    } else if let Some(body) = lower.strip_suffix("pm") {
        (body, Some("pm"))
    } else if lower.contains(':') {
        (lower.as_str(), None)
    } else {
        return None;
    };
    let chunks: Vec<&str> = body.split(':').collect();
    let (mut hour, minute, second) = match chunks.as_slice() {
        [hour] => (hour.parse::<u32>().ok()?, 0, 0),
        [hour, minute] => (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?, 0),
        [hour, minute, second] => (
            hour.parse::<u32>().ok()?,
            minute.parse::<u32>().ok()?,
            second.parse::<u32>().ok()?,
        ),
        _ => return None,
    };
    if minute > 59 || second > 59 {
        return None;
    }
    if suffix == Some("pm") && hour < 12 {
        hour += 12;
    }
    if suffix == Some("am") && hour == 12 {
        hour = 0;
    }
    if hour > 23 {
        return None;
    }
    Some((hour, minute, second))
}

fn relative_unit_seconds(unit: &str) -> Option<i64> {
    if unit.starts_with("second") || unit == "sec" || unit == "secs" {
        Some(1)
    } else if unit.starts_with("minute") || unit == "min" || unit == "mins" {
        Some(60)
    } else if unit.starts_with("hour") || unit == "hr" || unit == "hrs" {
        Some(3_600)
    } else if unit.starts_with("day") {
        Some(DAY)
    } else if unit.starts_with("week") {
        Some(7 * DAY)
    } else {
        None
    }
}

fn relative_date(timestamp: i64, now: i64) -> String {
    let difference = now.saturating_sub(timestamp);
    if difference < 0 {
        return "in the future".to_owned();
    }
    let elapsed = difference as u64;
    if elapsed < 60 {
        format!("{elapsed} seconds ago")
    } else if elapsed < 3_600 {
        format!("{} minutes ago", elapsed / 60)
    } else if elapsed < DAY as u64 {
        format!("{} hours ago", elapsed / 3_600)
    } else if elapsed < 14 * DAY as u64 {
        format!("{} days ago", elapsed / DAY as u64)
    } else if elapsed < 30 * DAY as u64 {
        format!(
            "{} weeks ago",
            (elapsed + 3 * DAY as u64) / (7 * DAY as u64)
        )
    } else {
        let month_seconds = 2_629_800_u64;
        let rounded_months = (elapsed + month_seconds / 2) / month_seconds;
        if elapsed < 365 * DAY as u64 {
            format!("{rounded_months} months ago")
        } else {
            let years = rounded_months / 12;
            let year_label = if years == 1 { "year" } else { "years" };
            if years >= 2 {
                format!("{years} {year_label} ago")
            } else {
                format!("{years} {year_label}, {} months ago", rounded_months % 12)
            }
        }
    }
}

/// Format a Git date according to `--date=<mode>`, using a deterministic
/// timestamp for relative modes and a supplied local timezone.
pub fn format_date_with_tz(date: Date, mode: &str, now: i64, local_tz: &str) -> Result<String> {
    let mut mode = mode;
    let mut local = false;
    if let Some(format) = mode.strip_prefix("format-local:") {
        return Ok(strftime(date, format, true, local_tz));
    }
    if let Some(format) = mode.strip_prefix("format:") {
        return Ok(strftime(date, format, false, local_tz));
    }
    if let Some(without_local) = mode.strip_suffix("-local") {
        local = true;
        mode = without_local;
    }
    if mode == "local" {
        mode = "default";
        local = true;
    }
    let offset = if local {
        zone_info(local_tz, date.timestamp).offset
    } else {
        date.offset_minutes
    };
    let parts = date.parts_at_offset(offset);
    let zone = if local {
        zone_info(local_tz, date.timestamp)
    } else {
        ZoneInfo {
            offset,
            abbreviation: String::new(),
        }
    };
    let offset_s = offset_text(offset);
    let rendered = match mode {
        "default" => format!(
            "{} {} {} {:02}:{:02}:{:02} {}{}",
            weekday_short(date.timestamp + i64::from(offset) * 60),
            month_short(parts.month),
            parts.day,
            parts.hour,
            parts.minute,
            parts.second,
            parts.year,
            if local {
                String::new()
            } else {
                format!(" {offset_s}")
            }
        ),
        "relative" => relative_date(date.timestamp, now),
        "iso" | "iso8601" => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {offset_s}",
            parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.second
        ),
        "iso-strict" | "iso8601-strict" => {
            let suffix = if offset == 0 {
                "Z".to_owned()
            } else {
                format!(
                    "{}{:02}:{:02}",
                    if offset < 0 { '-' } else { '+' },
                    offset.unsigned_abs() / 60,
                    offset.unsigned_abs() % 60
                )
            };
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{suffix}",
                parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.second
            )
        }
        "rfc" | "rfc2822" => format!(
            "{}, {} {} {:04} {:02}:{:02}:{:02} {offset_s}",
            weekday_short(date.timestamp + i64::from(offset) * 60),
            parts.day,
            month_short(parts.month),
            parts.year,
            parts.hour,
            parts.minute,
            parts.second
        ),
        "short" => format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day),
        "raw" => format!("{} {offset_s}", date.timestamp),
        "unix" => date.timestamp.to_string(),
        "human" => human_date(date, now, offset, &zone),
        other => return Err(Error::fatal(format!("unknown date format {other}"))),
    };
    Ok(rendered)
}

pub fn format_date(date: Date, mode: &str, now: i64) -> Result<String> {
    let tz = std::env::var("TZ").unwrap_or_else(|_| "UTC".to_owned());
    format_date_with_tz(date, mode, now, &tz)
}

fn human_date(date: Date, now: i64, offset: i32, zone: &ZoneInfo) -> String {
    let delta = now.saturating_sub(date.timestamp).unsigned_abs();
    if delta < 24 * 3_600 {
        return relative_date(date.timestamp, now);
    }
    let parts = date.parts_at_offset(offset);
    let date_instant = date.timestamp.saturating_add(i64::from(offset) * 60);
    let now_parts = civil_parts(now.saturating_add(i64::from(zone.offset) * 60));
    let different_zone = offset != zone_info_from_zone(zone).offset;
    let suffix = if different_zone {
        format!(" {}", zone.abbreviation)
    } else {
        String::new()
    };
    if parts.year == now_parts.year && delta < 180 * DAY as u64 {
        format!(
            "{} {} {} {:02}:{:02}{suffix}",
            weekday_short(date_instant),
            month_short(parts.month),
            parts.day,
            parts.hour,
            parts.minute
        )
    } else {
        format!(
            "{} {} {}{suffix}",
            month_short(parts.month),
            parts.day,
            parts.year
        )
    }
}

// Keeping this small helper makes the intent explicit in human formatting;
// the supplied zone object already contains the offset at the date instant.
fn zone_info_from_zone(zone: &ZoneInfo) -> ZoneInfo {
    zone.clone()
}

fn strftime(date: Date, format: &str, local: bool, local_tz: &str) -> String {
    let zone = if local {
        zone_info(local_tz, date.timestamp)
    } else {
        ZoneInfo {
            offset: date.offset_minutes,
            abbreviation: String::new(),
        }
    };
    let parts = date.parts_at_offset(zone.offset);
    let day_number = days_from_civil(parts.year, parts.month, parts.day);
    let weekday = (day_number + 4).rem_euclid(7) as u32;
    let yday = day_number - days_from_civil(parts.year, 1, 1) + 1;
    let mut output = String::new();
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            output.push(ch);
            continue;
        }
        let Some(mut directive) = chars.next() else {
            output.push('%');
            break;
        };
        if directive == '%' {
            output.push('%');
            continue;
        }
        let mut pad = '0';
        let mut no_pad = false;
        let mut upper = false;
        if matches!(directive, '_' | '-' | '0' | '^' | '#') {
            match directive {
                '_' => pad = ' ',
                '-' => no_pad = true,
                '0' => pad = '0',
                '^' => upper = true,
                _ => {}
            }
            directive = chars.next().unwrap_or('%');
        }
        if matches!(directive, 'E' | 'O') {
            directive = chars.next().unwrap_or('%');
        }
        let value = match directive {
            'a' => weekday_name(weekday, true).to_owned(),
            'A' => weekday_name(weekday, false).to_owned(),
            'b' | 'h' => month_short(parts.month).to_owned(),
            'B' => month_name(parts.month).to_owned(),
            'c' => format!(
                "{} {} {} {:02}:{:02}:{:02} {:04}",
                weekday_short(date.timestamp + i64::from(zone.offset) * 60),
                month_short(parts.month),
                parts.day,
                parts.hour,
                parts.minute,
                parts.second,
                parts.year
            ),
            'C' => number(parts.year.div_euclid(100), 2, pad, no_pad),
            'd' => number(i64::from(parts.day), 2, pad, no_pad),
            'D' => format!(
                "{:02}/{:02}/{:02}",
                parts.month,
                parts.day,
                parts.year.rem_euclid(100)
            ),
            'e' => number(i64::from(parts.day), 2, ' ', no_pad),
            'F' => format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day),
            'g' => number(
                iso_year_week(parts.year, parts.month, parts.day)
                    .0
                    .rem_euclid(100),
                2,
                pad,
                no_pad,
            ),
            'G' => number(
                iso_year_week(parts.year, parts.month, parts.day).0,
                4,
                pad,
                no_pad,
            ),
            'H' => number(i64::from(parts.hour), 2, pad, no_pad),
            'I' => number(i64::from(((parts.hour + 11) % 12) + 1), 2, pad, no_pad),
            'j' => number(yday, 3, pad, no_pad),
            'm' => number(i64::from(parts.month), 2, pad, no_pad),
            'M' => number(i64::from(parts.minute), 2, pad, no_pad),
            'n' => "\n".to_owned(),
            'p' => if parts.hour < 12 { "AM" } else { "PM" }.to_owned(),
            'r' => format!(
                "{:02}:{:02}:{:02} {}",
                (parts.hour + 11) % 12 + 1,
                parts.minute,
                parts.second,
                if parts.hour < 12 { "AM" } else { "PM" }
            ),
            'R' => format!("{:02}:{:02}", parts.hour, parts.minute),
            'S' => number(i64::from(parts.second), 2, pad, no_pad),
            't' => "\t".to_owned(),
            'T' | 'X' => format!("{:02}:{:02}:{:02}", parts.hour, parts.minute, parts.second),
            'u' => (((weekday + 6) % 7) + 1).to_string(),
            'U' => number(i64::from((yday as u32 + 6 - weekday) / 7), 2, pad, no_pad),
            'V' => number(
                i64::from(iso_year_week(parts.year, parts.month, parts.day).1),
                2,
                pad,
                no_pad,
            ),
            'w' => weekday.to_string(),
            'W' => number(
                i64::from((yday as u32 + 6 - ((weekday + 6) % 7)) / 7),
                2,
                pad,
                no_pad,
            ),
            'x' => format!(
                "{:02}/{:02}/{:02}",
                parts.month,
                parts.day,
                parts.year.rem_euclid(100)
            ),
            'y' => number(parts.year.rem_euclid(100), 2, pad, no_pad),
            'Y' => number(parts.year, 4, pad, no_pad),
            'z' => offset_text(zone.offset),
            'Z' => zone.abbreviation.clone(),
            's' => date.timestamp.to_string(),
            other => format!("%{other}"),
        };
        if upper {
            output.push_str(&value.to_uppercase());
        } else {
            output.push_str(&value);
        }
    }
    output
}

fn number(value: i64, width: usize, pad: char, no_pad: bool) -> String {
    let rendered = value.to_string();
    if no_pad || rendered.len() >= width {
        rendered
    } else {
        format!(
            "{}{}",
            pad.to_string().repeat(width - rendered.len()),
            rendered
        )
    }
}

/// Resolve the numeric UTC offset for a POSIX timezone or zoneinfo name.
pub fn timezone_offset(tz: &str, timestamp: i64) -> i32 {
    zone_info(tz, timestamp).offset
}

fn zone_info(tz: &str, timestamp: i64) -> ZoneInfo {
    if let Some(zone) = parse_posix_zone(tz, timestamp) {
        return zone;
    }
    if let Some(zone) = zoneinfo_file(tz, timestamp) {
        return zone;
    }
    ZoneInfo {
        offset: 0,
        abbreviation: "UTC".to_owned(),
    }
}

#[derive(Clone, Copy)]
struct PosixRule {
    date: PosixRuleDate,
    seconds: i32,
}

#[derive(Clone, Copy)]
enum PosixRuleDate {
    MonthWeek { month: u32, week: u32, weekday: u32 },
    JulianNoLeap(u32),
    Julian(u32),
}

fn parse_posix_zone(tz: &str, timestamp: i64) -> Option<ZoneInfo> {
    if tz.is_empty() || tz == "UTC" || tz == "GMT" || tz == "UTC0" || tz == "GMT0" {
        return Some(ZoneInfo {
            offset: 0,
            abbreviation: "UTC".to_owned(),
        });
    }
    let (std_name, mut rest) = parse_tz_name(tz)?;
    let (std_offset, consumed) = parse_posix_offset(rest)?;
    rest = &rest[consumed..];
    let standard_east = -std_offset / 60;
    if rest.is_empty() {
        return Some(ZoneInfo {
            offset: standard_east,
            abbreviation: std_name,
        });
    }
    let (dst_name, after_dst_name) = parse_tz_name(rest)?;
    rest = after_dst_name;
    let dst_east = if let Some((dst_offset, len)) = parse_posix_offset(rest) {
        rest = &rest[len..];
        -dst_offset / 60
    } else {
        standard_east + 60
    };
    let rules_text = if let Some(rules) = rest.strip_prefix(',') {
        rules
    } else if rest.is_empty() {
        // The POSIX default rules are implementation-defined. Git's usual
        // libc environments use the current US transition rules.
        "M3.2.0,M11.1.0"
    } else {
        return Some(ZoneInfo {
            offset: standard_east,
            abbreviation: std_name,
        });
    };
    let rules = rules_text.split_once(',')?;
    let start = parse_posix_rule(rules.0)?;
    let end = parse_posix_rule(rules.1)?;
    let year = civil_parts(timestamp.saturating_add(i64::from(standard_east) * 60)).year;
    let start_ts = posix_transition(year, start, standard_east);
    let end_ts = posix_transition(year, end, dst_east);
    let in_dst = if start_ts < end_ts {
        timestamp >= start_ts && timestamp < end_ts
    } else {
        timestamp >= start_ts || timestamp < end_ts
    };
    Some(if in_dst {
        ZoneInfo {
            offset: dst_east,
            abbreviation: dst_name,
        }
    } else {
        ZoneInfo {
            offset: standard_east,
            abbreviation: std_name,
        }
    })
}

fn parse_tz_name(text: &str) -> Option<(String, &str)> {
    if let Some(after) = text.strip_prefix('<') {
        let end = after.find('>')?;
        return Some((after[..end].to_owned(), &after[end + 1..]));
    }
    let len = text
        .bytes()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .count();
    if len < 3 {
        return None;
    }
    Some((text[..len].to_owned(), &text[len..]))
}

fn parse_posix_offset(text: &str) -> Option<(i32, usize)> {
    let bytes = text.as_bytes();
    let sign_size = usize::from(matches!(bytes.first(), Some(b'+') | Some(b'-')));
    let digits_start = sign_size;
    let hour_digits = text[digits_start..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    if hour_digits == 0 {
        return None;
    }
    let hours = text[digits_start..digits_start + hour_digits]
        .parse::<i32>()
        .ok()?;
    let mut consumed = digits_start + hour_digits;
    let mut minutes = 0;
    if text.as_bytes().get(consumed) == Some(&b':') {
        consumed += 1;
        let len = text[consumed..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if len == 0 {
            return None;
        }
        minutes = text[consumed..consumed + len].parse::<i32>().ok()?;
        consumed += len;
    }
    let sign = if bytes.first() == Some(&b'-') { -1 } else { 1 };
    Some((sign * (hours * 3600 + minutes * 60), consumed))
}

fn parse_posix_rule(value: &str) -> Option<PosixRule> {
    let (date, time) = value.split_once('/').unwrap_or((value, "2"));
    let rule_date = if let Some(fields) = date.strip_prefix('M') {
        let mut fields = fields.split('.');
        let month = fields.next()?.parse().ok()?;
        let week = fields.next()?.parse().ok()?;
        let weekday = fields.next()?.parse().ok()?;
        if fields.next().is_some()
            || !(1..=12).contains(&month)
            || !(1..=5).contains(&week)
            || weekday > 6
        {
            return None;
        }
        PosixRuleDate::MonthWeek {
            month,
            week,
            weekday,
        }
    } else if let Some(day) = date.strip_prefix('J') {
        let day = day.parse::<u32>().ok()?;
        if !(1..=365).contains(&day) {
            return None;
        }
        PosixRuleDate::JulianNoLeap(day)
    } else {
        let day = date.parse::<u32>().ok()?;
        if day > 365 {
            return None;
        }
        PosixRuleDate::Julian(day)
    };
    let seconds = if let Some((hours, minutes)) = time.split_once(':') {
        hours.parse::<i32>().ok()? * 3600 + minutes.parse::<i32>().ok()? * 60
    } else {
        time.parse::<i32>().ok()? * 3600
    };
    Some(PosixRule {
        date: rule_date,
        seconds,
    })
}

fn posix_transition(year: i64, rule: PosixRule, offset_before: i32) -> i64 {
    let day = match rule.date {
        PosixRuleDate::MonthWeek {
            month,
            week,
            weekday,
        } => {
            let first_weekday = (days_from_civil(year, month, 1) + 4).rem_euclid(7) as u32;
            let mut day = 1 + (weekday + 7 - first_weekday) % 7 + (week - 1) * 7;
            if day > days_in_month(year, month) {
                day -= 7;
            }
            days_from_civil(year, month, day)
        }
        PosixRuleDate::JulianNoLeap(day) => {
            let leap_adjustment = u32::from(is_leap_year(year) && day >= 60);
            days_from_civil(year, 1, 1) + i64::from(day + leap_adjustment - 1)
        }
        PosixRuleDate::Julian(day) => days_from_civil(year, 1, 1) + i64::from(day),
    };
    day * DAY + i64::from(rule.seconds) - i64::from(offset_before) * 60
}

fn zoneinfo_file(tz: &str, timestamp: i64) -> Option<ZoneInfo> {
    if tz.starts_with('/') || tz.split('/').any(|part| part == "..") || tz.is_empty() {
        return None;
    }
    let path = [
        format!("/usr/share/zoneinfo/{tz}"),
        format!("/usr/share/lib/zoneinfo/{tz}"),
    ]
    .into_iter()
    .find(|path| fs::metadata(path).is_ok())?;
    let data = fs::read(path).ok()?;
    parse_tzif(&data, timestamp)
}

fn parse_tzif(data: &[u8], timestamp: i64) -> Option<ZoneInfo> {
    fn counts(data: &[u8], pos: usize) -> Option<[usize; 6]> {
        if data.get(pos..pos + 4)? != b"TZif" {
            return None;
        }
        let mut out = [0; 6];
        for (i, item) in out.iter_mut().enumerate() {
            let start = pos + 20 + i * 4;
            *item = u32::from_be_bytes(data.get(start..start + 4)?.try_into().ok()?) as usize;
        }
        Some(out)
    }
    fn block_size(counts: [usize; 6], width: usize) -> Option<usize> {
        let [gmt, std, leap, time, ty, chars] = counts;
        gmt.checked_add(std)?
            .checked_add(leap.checked_mul(width)?)?
            .checked_add(time.checked_mul(width + 1)?)?
            .checked_add(ty.checked_mul(6)?)?
            .checked_add(chars)
    }
    let first = counts(data, 0)?;
    let version = *data.get(4)?;
    let (header, n, width) = if version == b'2' || version == b'3' || version == b'4' {
        let second_header = 44 + block_size(first, 4)?;
        (second_header + 44, counts(data, second_header)?, 8_usize)
    } else {
        (44, first, 4_usize)
    };
    let [_, _, _, time_count, type_count, chars_count] = n;
    let times_start = header;
    let index_start = times_start.checked_add(time_count.checked_mul(width)?)?;
    let types_start = index_start.checked_add(time_count)?;
    let chars_start = types_start.checked_add(type_count.checked_mul(6)?)?;
    let chars = data.get(chars_start..chars_start + chars_count)?;
    let mut selected = 0usize;
    let mut found = false;
    let mut last_transition = None;
    for index in 0..time_count {
        let start = times_start + index * width;
        let time = if width == 8 {
            i64::from_be_bytes(data.get(start..start + 8)?.try_into().ok()?)
        } else {
            i64::from(i32::from_be_bytes(
                data.get(start..start + 4)?.try_into().ok()?,
            ))
        };
        let type_index = usize::from(*data.get(index_start + index)?);
        last_transition = Some(time);
        if time <= timestamp {
            selected = type_index;
            found = true;
        } else {
            break;
        }
    }
    if (version == b'2' || version == b'3' || version == b'4')
        && last_transition.is_some_and(|last| timestamp > last)
    {
        let footer_pos = header.checked_add(block_size(n, width)?)?;
        let footer = data.get(footer_pos..)?;
        let first_newline = footer.iter().position(|byte| *byte == b'\n')?;
        let footer = footer.get(first_newline + 1..)?;
        let end = footer.iter().position(|byte| *byte == b'\n')?;
        if let Ok(posix) = std::str::from_utf8(&footer[..end])
            && let Some(zone) = parse_posix_zone(posix, timestamp)
        {
            return Some(zone);
        }
    }
    if !found {
        selected = (0..type_count)
            .find(|index| data.get(types_start + index * 6 + 4) == Some(&0))
            .unwrap_or(0);
    }
    let type_pos = types_start + selected * 6;
    let offset = i32::from_be_bytes(data.get(type_pos..type_pos + 4)?.try_into().ok()?) / 60;
    let dst = data.get(type_pos + 4).copied()? != 0;
    let abbreviation_index = usize::from(*data.get(type_pos + 5)?);
    let end = chars
        .get(abbreviation_index..)?
        .iter()
        .position(|byte| *byte == 0)
        .map(|size| abbreviation_index + size)
        .unwrap_or(chars.len());
    let abbreviation = String::from_utf8_lossy(chars.get(abbreviation_index..end)?).into_owned();
    let _ = dst;
    Some(ZoneInfo {
        offset,
        abbreviation,
    })
}

fn month_number(value: &str) -> Option<u32> {
    let first = value.get(..3)?.to_ascii_lowercase();
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|month| *month == first)
    .map(|index| index as u32 + 1)
}

fn weekday_number(value: &str) -> Option<u32> {
    let key = value.get(..3)?.to_ascii_lowercase();
    ["sun", "mon", "tue", "wed", "thu", "fri", "sat"]
        .iter()
        .position(|day| *day == key)
        .map(|index| index as u32)
}

fn month_short(month: u32) -> &'static str {
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .get(month.saturating_sub(1) as usize)
    .copied()
    .unwrap_or("???")
}
fn month_name(month: u32) -> &'static str {
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ]
    .get(month.saturating_sub(1) as usize)
    .copied()
    .unwrap_or("???")
}
fn weekday_short(timestamp: i64) -> &'static str {
    weekday_name(((timestamp.div_euclid(DAY) + 4).rem_euclid(7)) as u32, true)
}
fn weekday_name(day: u32, short: bool) -> &'static str {
    if short {
        ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
            .get(day as usize)
            .copied()
            .unwrap_or("???")
    } else {
        [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ]
        .get(day as usize)
        .copied()
        .unwrap_or("???")
    }
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}
fn is_leap_year(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

// Howard Hinnant's proleptic Gregorian civil-date conversions.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let shifted_month = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_parts(seconds: i64) -> Parts {
    let days = seconds.div_euclid(DAY);
    let daytime = seconds.rem_euclid(DAY) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    Parts {
        year,
        month: month as u32,
        day: day as u32,
        hour: daytime / 3600,
        minute: daytime % 3600 / 60,
        second: daytime % 60,
    }
}

fn iso_year_week(year: i64, month: u32, day: u32) -> (i64, u32) {
    let day_number = days_from_civil(year, month, day);
    let weekday = (day_number + 3).rem_euclid(7);
    let thursday = day_number - weekday + 3;
    let iso_year = civil_parts(thursday * DAY).year;
    let jan4 = days_from_civil(iso_year, 1, 4);
    let week1_monday = jan4 - (jan4 + 3).rem_euclid(7);
    (
        iso_year,
        ((day_number - week1_monday).div_euclid(7) + 1) as u32,
    )
}
