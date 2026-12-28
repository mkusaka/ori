use fori_core::{Error, Result};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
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
fn local() -> Result<TimeZone> {
    TimeZone::try_system().map_err(|_| Error::unsupported("system time zone"))
}
fn calendar(s: &str) -> Option<(i16, i8, i8)> {
    let mut n = s.split(['-', '/', '.']);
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
    let mut n = s.split(':');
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
fn civil(s: &str) -> Result<(DateTime, Option<i32>)> {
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
            match rest.as_bytes().get(n) {
                Some(b':') => rest.bytes().take_while(|b| b.is_ascii_digit() || matches!(b, b':' | b'.')).count(),
                Some(b'-' | b'/' | b'.') => {
                    rest.bytes().take_while(|b| b.is_ascii_digit() || matches!(b, b'-' | b'/' | b'.')).count()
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
                zone = Some(z)
            } else if matches!(word.as_str(), "AM" | "PM") {
                meridiem = Some(word == "PM")
            }
        } else if matches!(c, b'+' | b'-') {
            if let Some(z) = offset(word, false) {
                zone = Some(z)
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
            } else if word.len() == 4 || day.is_some() {
                year = word.parse().ok()
            } else {
                day = word.parse().ok()
            }
            iso = false;
        }
    }
    let (y, m, d) = date.or_else(|| Some((year?, month?, day?))).ok_or_else(invalid)?;
    let y = match y {
        0..=69 => y + 2000,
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
    Ok((date, zone))
}
pub(crate) fn parse(raw: &str) -> Result<String> {
    let s = raw.lines().next().unwrap_or_default().trim_ascii();
    if s.is_empty() {
        let now = Timestamp::now();
        return Ok(format_date(
            now.as_second().try_into().map_err(|_| invalid())?,
            local()?.to_offset(now).seconds() / 60,
        ));
    }
    let mut fields = s.trim_start_matches('@').split_ascii_whitespace();
    if let Some(stamp) = fields.next().and_then(|v| v.parse::<u64>().ok())
        && stamp != u64::MAX
    {
        let tz = fields.next();
        if s.starts_with('@')
            && s.bytes().filter(|b| b.is_ascii_whitespace()).count() == 1
            && s.contains(' ')
            && let Some(z) = tz.filter(|s| s.len() == 5).and_then(|v| offset(v, true))
        {
            return Ok(format_date(stamp, z));
        }
        if (100_000_000..=4_102_444_799).contains(&stamp) {
            let z = tz.and_then(|v| offset(v, false).or_else(|| named_zone(&v.to_ascii_uppercase())));
            let minutes = match z {
                Some(m) => m,
                None => local()?.to_offset(Timestamp::new(stamp as i64, 0).map_err(|_| invalid())?).seconds() / 60,
            };
            return Ok(format_date(stamp, minutes));
        }
    }
    let (date, zone) = civil(s)?;
    let utc = date.to_zoned_datetime(TimeZone::UTC).map_err(|_| invalid())?.timestamp().as_second();
    let minutes = match zone {
        Some(z) => z,
        None => date.to_zoned_datetime(local()?).map_err(|_| invalid())?.offset().seconds() / 60,
    };
    let stamp = utc - i64::from(minutes) * 60;
    if !(0..=4_102_444_799).contains(&stamp) {
        return Err(invalid());
    }
    Ok(format_date(stamp as u64, minutes))
}
