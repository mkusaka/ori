use jiff::{SignedDuration, Timestamp, tz::TimeZone};

// Unlike reflog expiry, `now` means no upper bound, not the current clock.
pub(super) fn parse(raw: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("never") || text.eq_ignore_ascii_case("false") {
        return Some(0);
    }
    if text.eq_ignore_ascii_case("all") || text.eq_ignore_ascii_case("now") {
        return Some(u64::MAX);
    }
    if let Some(seconds) = absolute(text) {
        return Some(seconds);
    }
    let now = std::env::var("GIT_TEST_DATE_NOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .and_then(|n| Timestamp::from_second(n).ok())
        .unwrap_or_else(Timestamp::now);
    relative(text, now, TimeZone::try_system().ok()?)
}

fn absolute(text: &str) -> Option<u64> {
    fori_repo::parse_date(text).ok()?.split_once(' ')?.0.parse().ok()
}

fn relative(text: &str, now: Timestamp, zone: TimeZone) -> Option<u64> {
    let local = now.to_zoned_datetime(zone);
    let stamp = |seconds: i64| u64::try_from(seconds).ok();
    if text.eq_ignore_ascii_case("today") {
        return stamp(local.start_of_day().ok()?.timestamp().as_second());
    }
    if text.eq_ignore_ascii_case("yesterday") {
        return stamp(now.as_second().checked_sub(86400)?);
    }
    if text.contains(['/', '-']) && !text.contains(':') {
        return absolute(&format!("{text} {}", local.strftime("%H:%M:%S")));
    }
    // A bare small number selects a day in the current month, not epoch seconds.
    let digits = text.strip_suffix('M').unwrap_or(text);
    if let Ok(day) = digits.parse::<i8>() {
        if day == 0 {
            return stamp(now.as_second());
        }
        return stamp(local.with().day(day).build().ok()?.timestamp().as_second());
    }
    let mut parts = text.split([' ', '.']).filter(|part| !part.is_empty());
    let mut seconds = 0i64;
    let mut count = false;
    while let Some(part) = parts.next() {
        if count && part == "ago" && parts.clone().next().is_none() {
            break;
        }
        if part.contains(':') && parts.clone().next().is_none() {
            let day = local.checked_sub(SignedDuration::from_secs(seconds)).ok()?;
            let clock = part.parse::<jiff::civil::Time>().ok()?;
            return stamp(day.with().time(clock).build().ok()?.timestamp().as_second());
        }
        let amount = part.parse::<u32>().ok()?;
        let unit = parts.next()?.trim_end_matches('s');
        let scale = i64::try_from(fori_repo::unit_seconds(unit.as_bytes())?).ok()?;
        seconds = seconds.checked_add(i64::from(amount).checked_mul(scale)?)?;
        count = true;
    }
    count.then_some(())?;
    stamp(now.as_second().checked_sub(seconds)?)
}

#[test]
fn expiry_values() {
    assert_eq!(parse(b"never"), Some(0));
    assert_eq!(parse(b"now"), Some(u64::MAX));
    assert_eq!(parse(b"3 weeks ago ago"), None);
    assert_eq!(parse(b"Fri Jun 4 15:46:55 2010 UTC"), Some(1275666415));
    let now = Timestamp::from_second(1700000000).unwrap();
    assert_eq!(relative("3.weeks.5.days 00:00", now, TimeZone::UTC), Some(1697673600));
}
