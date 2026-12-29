use super::super::http_settings::Retry;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Git delegates Retry-After and cookie expiry to the same HTTP date parser.
pub(super) fn date(text: &str) -> Option<u64> {
    let mut words = text.split_ascii_whitespace();
    let first = words.next()?;
    let (day, month, year, clock) = if first.ends_with(',') || first.starts_with(|c: char| c.is_ascii_digit()) {
        let field = if first.ends_with(',') { words.next()? } else { first };
        if let Some((day, rest)) = field.split_once('-') {
            let (month, year) = rest.split_once('-')?;
            (day, month, year, words.next()?)
        } else {
            (field, words.next()?, words.next()?, words.next()?)
        }
    } else {
        // asctime: Sun Nov  6 08:49:37 1994
        let month = words.next()?;
        let day = words.next()?;
        let clock = words.next()?;
        (day, month, words.next()?, clock)
    };
    if let Some(zone) = words.next()
        && (!zone.eq_ignore_ascii_case("GMT") && !zone.eq_ignore_ascii_case("UTC") && zone != "+0000"
            || words.next().is_some())
    {
        return None;
    }
    let day = day.parse::<u64>().ok()?;
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter()
        .position(|m| month.eq_ignore_ascii_case(m))?;
    if !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year = match (year.len(), year.parse::<u64>().ok()?) {
        (2, y @ 0..=70) => 2000 + y,
        (2, y) => 1900 + y,
        (4, y @ 1601..=9999) => y,
        _ => return None,
    };
    let mut time = clock.split(':');
    let hour = time.next()?.parse::<u64>().ok()?;
    let minute = time.next()?.parse::<u64>().ok()?;
    let second = time.next()?.parse::<u64>().ok()?;
    if time.next().is_some() || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let leaps = |y: u64| y / 4 - y / 100 + y / 400;
    let days = [31, 28 + leaps(year) - leaps(year - 1), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=days[month]).contains(&day) {
        return None;
    }
    if year < 1970 {
        return Some(0);
    }
    let elapsed = (year - 1970) * 365 + leaps(year - 1) - leaps(1969) + days[..month].iter().sum::<u64>() + day - 1;
    Some(elapsed * 86400 + hour * 3600 + minute * 60 + second)
}

fn requested(value: &str, now: u64) -> Option<u64> {
    let value = value.trim_ascii();
    // A positive decimal prefix wins even on a date without a weekday.
    let digits = value.len() - value.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits != 0 {
        let seconds = value[..digits].parse().unwrap_or(u64::MAX);
        if seconds != 0 || digits == value.len() {
            return Some(seconds);
        }
    }
    Some(date(value)?.saturating_sub(now))
}

pub(super) fn retry_after(value: &str) -> Option<u64> {
    requested(value, SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

// Git http.c:handle_rate_limit_retry caps only the exponential backoff.
pub(super) fn delay(policy: &Retry, attempt: u32, header: Option<u64>) -> Option<Duration> {
    if attempt >= policy.attempts {
        return None;
    }
    let seconds = if let Some(delay) = header {
        if delay > u64::from(policy.limit) {
            eprintln!(
                "error: response requested a delay greater than http.maxRetryTime ({delay} > {} seconds)",
                policy.limit
            );
            return None;
        }
        delay
    } else {
        if policy.after > policy.limit {
            eprintln!("error: http.retryAfter exceeds http.maxRetryTime ({} > {} seconds)", policy.after, policy.limit);
            return None;
        }
        (u64::from(policy.after) << attempt.min(32)).min(u64::from(policy.limit))
    };
    Some(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obsolete_dates() {
        for value in ["Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994", "Sun, 06 Nov 1994 08:49:37"] {
            assert_eq!(requested(value, 784111776), Some(1));
        }
        assert_eq!(requested("06 Nov 1994 08:49:37 GMT", 784111776), Some(6));
        assert_eq!(requested("0invalid", 0), None);
        assert_eq!(date("Thu, 01-Jan-70 00:00:00 GMT"), Some(3155760000));
        assert_eq!(date("Fri, 01-Jan-71 00:00:00 GMT"), Some(31536000));
        assert_eq!(date("Sun, 29-Feb-99 00:00:00 GMT"), None);
        assert_eq!(date("Sun Nov 6 08:49:37 1994 GMT extra"), None);
        assert_eq!(date("06 Nov 1994 08:49:37 -0100"), None);
    }

    #[test]
    fn retry_budget() {
        let mut retry = Retry::default();
        assert_eq!(delay(&retry, 0, Some(0)), None);
        retry.attempts = 4;
        retry.limit = 25;
        assert_eq!(delay(&retry, 1, None), Some(Duration::from_secs(20)));
        assert_eq!(delay(&retry, 2, retry_after("invalid")), Some(Duration::from_secs(25)));
        assert_eq!(delay(&retry, 3, retry_after("0")), Some(Duration::ZERO));
        assert_eq!(delay(&retry, 3, Some(26)), None);
        assert_eq!(delay(&retry, 4, Some(1)), None);
        assert_eq!(requested("Sun, 06 Nov 1994 08:49:37 GMT", 784111776), Some(1));
        assert_eq!(requested("Sun, 06 Nov 1994 08:49:37 +0000", 784111778), Some(0));
    }
}
