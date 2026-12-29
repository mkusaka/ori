use super::super::http_settings::Retry;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// IMF-fixdate and the equivalent zero-offset date used by Git's HTTP tests.
pub(super) fn date(text: &str) -> Option<u64> {
    let mut words = text.split_ascii_whitespace();
    words.next()?.strip_suffix(',')?;
    let day = words.next()?.parse::<u64>().ok()?;
    let month = words.next()?;
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter()
        .position(|m| month.eq_ignore_ascii_case(m))?;
    let year = words.next()?.parse::<u64>().ok()?;
    let mut time = words.next()?.split(':');
    let hour = time.next()?.parse::<u64>().ok()?;
    let minute = time.next()?.parse::<u64>().ok()?;
    let second = time.next()?.parse::<u64>().ok()?;
    if time.next().is_some()
        || !matches!(words.next()?, "GMT" | "+0000")
        || words.next().is_some()
        || !(1601..=9999).contains(&year)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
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
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return Some(value.parse().unwrap_or(u64::MAX));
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
