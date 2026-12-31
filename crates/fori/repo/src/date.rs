use fori_core::{Error, Result};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, sync::OnceLock};

/// Fixed-duration units only. Each date grammar handles plurals and overflow.
pub fn unit_seconds(unit: &[u8]) -> Option<u64> {
    match unit {
        b"second" => Some(1),
        b"minute" => Some(60),
        b"hour" => Some(3600),
        b"day" => Some(86400),
        b"week" => Some(604800),
        _ => None,
    }
}

fn invalid() -> Error {
    Error::invalid("invalid identity date")
}
fn format_date(seconds: u64, minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.unsigned_abs();
    format!("{seconds} {sign}{:02}{:02}", m / 60, m % 60)
}
fn offset(s: &str, header: bool) -> Option<i32> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let text = s.get(1..)?;
    let (h, m) = match text.as_bytes() {
        [_, _] => (text, "00"),
        [_, _, _, _] => text.split_at_checked(2)?,
        [_, _, b':', _, _] => text.split_once(':')?,
        _ => return None,
    };
    if !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours = h.parse::<i32>().ok()?;
    let minutes = m.parse::<i32>().ok()?;
    (header || hours < 24 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}
// Zone abbreviations and their historical offsets from Git date.c.
fn named_zone(s: &str) -> Option<i32> {
    Some(
        60 * match s {
            "IDLW" => -12,
            "NT" => -11,
            "CAT" | "HST" => -10,
            "HDT" | "YST" => -9,
            "YDT" | "PST" => -8,
            "PDT" | "MST" => -7,
            "MDT" | "CST" => -6,
            "CDT" | "EST" => -5,
            "EDT" => -4,
            "AST" => -3,
            "ADT" => -2,
            "WAT" => -1,
            "GMT" | "UTC" | "Z" | "WET" => 0,
            "BST" | "CET" | "MET" | "MEWT" | "FWT" => 1,
            "MEST" | "CEST" | "MESZ" | "FST" | "EET" => 2,
            "EEST" => 3,
            "WAST" => 7,
            "WADT" | "CCT" => 8,
            "JST" => 9,
            "EAST" | "GST" => 10,
            "EADT" => 11,
            "NZT" | "NZST" | "IDLE" => 12,
            "NZDT" => 13,
            _ => return None,
        },
    )
}
/// The zone of localtime(3), for Git's local dates. Jiff finds the same zone
/// through an index of the whole database; only one of its files is needed.
pub fn local_zone() -> TimeZone {
    static ZONE: OnceLock<TimeZone> = OnceLock::new();
    ZONE.get_or_init(|| zone(std::env::var_os("TZ").as_deref())).clone()
}
fn zone(value: Option<&OsStr>) -> TimeZone {
    let read = |path: &Path| TimeZone::tzif("Local", &std::fs::read(path).ok()?).ok();
    let Some(value) = value else { return read(Path::new("/etc/localtime")).unwrap_or(TimeZone::UTC) };
    let name = value.as_bytes().strip_prefix(b":").unwrap_or(value.as_bytes());
    if name.is_empty() {
        return TimeZone::UTC;
    }
    // An absolute name replaces the directory. As in the C library a file wins
    // over a rule, a rule without dates changes as in the United States, and
    // anything else is UTC.
    let directory = std::env::var_os("TZDIR").unwrap_or_else(|| "/usr/share/zoneinfo".into());
    read(&Path::new(&directory).join(OsStr::from_bytes(name)))
        .or_else(|| {
            let rule = std::str::from_utf8(name).ok()?;
            TimeZone::posix(rule).or_else(|_| TimeZone::posix(&format!("{rule},M3.2.0,M11.1.0"))).ok()
        })
        .unwrap_or(TimeZone::UTC)
}
fn calendar(s: &str) -> Option<(i16, i8, i8)> {
    let sep = s.bytes().find(|b| !b.is_ascii_digit())?;
    let mut n = s.split(char::from(sep));
    let a = n.next()?.parse::<i16>().ok()?;
    let b = n.next()?.parse::<i8>().ok()?;
    let c = n.next()?.parse::<i16>().ok()?;
    if a > 70 {
        let c = i8::try_from(c).ok()?;
        return if b > 12 { Some((a, c, b)) } else { Some((a, b, c)) };
    }
    let a = i8::try_from(a).ok()?;
    if s.contains('.') && b <= 12 || a > 12 { Some((c, b, a)) } else { Some((c, a, b)) }
}
fn clock(s: &str) -> Option<(i8, i8, i8)> {
    let mut n = s.split('.').next()?.split(':');
    let h = n.next()?.parse().ok()?;
    let m = n.next()?.parse().ok()?;
    let sec = n.next().unwrap_or("0").split('.').next()?.parse().ok()?;
    Some((h, m, sec))
}
fn compact_clock(s: &str) -> Option<(i8, i8, i8)> {
    let h = s.get(..2)?.parse().ok()?;
    let m = s.get(2..4).unwrap_or("0").parse().ok()?;
    let sec = s.get(4..6).unwrap_or("0").parse().ok()?;
    Some((h, m, sec))
}
fn civil(s: &str) -> Result<(DateTime, Option<i32>, bool)> {
    let mut epoch = false;
    let mut date = None;
    let mut time = None;
    let mut zone = None;
    let mut month = None;
    let mut day = None;
    let mut year = None;
    let mut meridiem = None;
    let mut rest = s;
    let mut iso = false;
    while let Some(c) = rest.as_bytes().first().copied() {
        let len = if c.is_ascii_alphabetic() {
            rest.bytes().take_while(u8::is_ascii_alphabetic).count()
        } else if c.is_ascii_digit() {
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            if n >= 9
                && date.is_none()
                && time.is_none()
                && year.is_none()
                && month.is_none()
                && day.is_none()
                && let Ok(stamp @ 100_000_000..=4_102_444_799) = rest[..n].parse::<i64>()
            {
                let utc = TimeZone::UTC.to_datetime(Timestamp::new(stamp, 0).map_err(|_| invalid())?);
                date = Some((utc.year(), utc.month(), utc.day()));
                time = Some((utc.hour(), utc.minute(), utc.second()));
                epoch = true;
                rest = &rest[n..];
                continue;
            }
            match rest.as_bytes().get(n) {
                // A minus after a compact ISO clock starts the UTC offset,
                // not another component of a numeric calendar date.
                Some(b'-') if iso && matches!(n, 4 | 6) => n,
                Some(b':') => rest.bytes().take_while(|b| b.is_ascii_digit() || matches!(b, b':' | b'.')).count(),
                Some(sep @ (b'-' | b'/' | b'.')) if rest.as_bytes().get(n + 1).is_some_and(u8::is_ascii_digit) => {
                    let mut end = n + 1 + rest.bytes().skip(n + 1).take_while(u8::is_ascii_digit).count();
                    if rest.as_bytes().get(end) == Some(sep)
                        && rest.as_bytes().get(end + 1).is_some_and(u8::is_ascii_digit)
                    {
                        end += 1 + rest.bytes().skip(end + 1).take_while(u8::is_ascii_digit).count();
                    }
                    end
                }
                _ => n,
            }
        } else if matches!(c, b'+' | b'-') {
            1 + rest.bytes().skip(1).take_while(|b| b.is_ascii_digit() || *b == b':').count()
        } else {
            1
        };
        let (word, next) = rest.split_at_checked(len).ok_or_else(invalid)?;
        rest = next;
        if c.is_ascii_alphabetic() {
            let word = word.to_ascii_uppercase();
            if word == "T" && date.is_some() {
                iso = true;
                continue;
            }
            if let Some(i) = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"]
                .iter()
                .position(|m| word.starts_with(m))
            {
                month = Some((i + 1) as i8)
            } else if let Some(z) = named_zone(&word) {
                zone.get_or_insert(z);
            } else if matches!(word.as_str(), "AM" | "PM") {
                meridiem = Some(word == "PM")
            }
        } else if matches!(c, b'+' | b'-') {
            if let Some(z) = offset(word, false) {
                zone = (z != -1).then_some(z)
            }
        } else if c.is_ascii_digit() {
            let digits = word.split('.').next().unwrap_or_default();
            if word.contains(':') {
                time = clock(word)
            } else if word.len() == 8 && word.bytes().all(|b| b.is_ascii_digit()) {
                date = Some((
                    word[..4].parse().map_err(|_| invalid())?,
                    word[4..6].parse().map_err(|_| invalid())?,
                    word[6..].parse().map_err(|_| invalid())?,
                ));
            } else if (digits.len() == 6 || iso && matches!(digits.len(), 2 | 4))
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                time = compact_clock(digits);
            } else if word.contains(['-', '.', '/']) {
                date = calendar(word)
            } else if word.len() == 4
                && zone.is_none()
                && let Ok(n @ 0..=1400) = word.parse::<i32>()
            {
                zone = Some(n / 100 * 60 + n % 100)
            } else if word.len() == 4 {
                if let Ok(y @ 1901..=2099) = word.parse() {
                    year = Some(y)
                }
            } else if word.len() <= 2
                && let Ok(n) = word.parse::<i8>()
            {
                if day.is_none() && (1..=31).contains(&n) {
                    day = Some(n)
                } else if word.len() == 2 && year.is_none() && (n >= 70 || n < 10 && day.is_some()) {
                    year = Some(i16::from(n))
                } else if month.is_none() && (1..=12).contains(&n) {
                    month = Some(n)
                }
            }
            iso = false;
        }
    }
    let (y, m, d) = date.or_else(|| Some((year?, month?, day?))).ok_or_else(invalid)?;
    let y = match y {
        0..=37 => y + 2000,
        70..=99 => y + 1900,
        1970..=2099 => y,
        _ => return Err(invalid()),
    };
    let (mut h, min, sec) = time.ok_or_else(invalid)?;
    if let Some(pm) = meridiem {
        h = h % 12 + if pm { 12 } else { 0 }
    }
    if !(1..=31).contains(&d) || !(0..=24).contains(&h) || !(0..60).contains(&min) || !(0..=60).contains(&sec) {
        return Err(invalid());
    }
    // Git normalizes day overflow, hour 24 and leap seconds arithmetically.
    let seconds = ((i64::from(d) - 1) * 24 + i64::from(h)) * 3600 + i64::from(min) * 60 + i64::from(sec);
    let date = DateTime::new(y, m, 1, 0, 0, 0, 0)
        .map_err(|_| invalid())?
        .checked_add(jiff::SignedDuration::from_secs(seconds))
        .map_err(|_| invalid())?;
    Ok((date, zone, epoch))
}
pub fn parse(raw: &str) -> Result<String> {
    let s = raw.split('\n').next().unwrap_or_default();
    if raw.is_empty() {
        let now = Timestamp::now();
        return Ok(format_date(
            now.as_second().try_into().map_err(|_| invalid())?,
            local_zone().to_offset(now).seconds() / 60,
        ));
    }
    if let Some((number, tz)) = s.strip_prefix('@').and_then(|s| s.split_once(' '))
        && number.bytes().all(|c| c.is_ascii_digit())
        && let Ok(stamp) = number.parse::<u64>()
        && stamp != u64::MAX
        && tz.len() == 5
        && let Some(z) = offset(tz, true)
    {
        return Ok(format_date(stamp, z));
    }
    let (date, zone, epoch) = civil(s)?;
    let utc = date.to_zoned_datetime(TimeZone::UTC).map_err(|_| invalid())?.timestamp().as_second();
    let minutes = match zone {
        Some(z) => z,
        // Inside a skipped hour the offset in force afterwards is not the one applied.
        None => {
            let local = date.to_zoned_datetime(local_zone()).map_err(|_| invalid())?.timestamp().as_second();
            ((utc - local) / 60) as i32
        }
    };
    let stamp = if epoch { utc } else { utc - i64::from(minutes) * 60 };
    if !(0..=4_102_444_799).contains(&stamp) {
        return Err(invalid());
    }
    Ok(format_date(stamp as u64, minutes))
}
