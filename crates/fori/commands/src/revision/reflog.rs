use super::{missing, number};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{LogEntry, RefName, RefStore};
use std::io::Write;

#[derive(Clone, Copy)]
pub(super) enum Selector {
    Index(usize),
    Time(u64),
}
impl Selector {
    pub(super) fn parse(raw: &[u8]) -> Result<Self> {
        if raw.iter().all(u8::is_ascii_digit) {
            let n = number(raw)?;
            // Git object-name.c treats large decimal selectors as epoch seconds.
            return Ok(if n >= 100_000_000 { Self::Time(n as u64) } else { Self::Index(n) });
        }
        let value = std::str::from_utf8(raw).map_err(|_| missing())?;
        let now = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .map_err(|_| missing())
        };
        if value.eq_ignore_ascii_case("now") {
            return Ok(Self::Time(now()?));
        }
        if value.eq_ignore_ascii_case("yesterday") {
            return Ok(Self::Time(now()?.saturating_sub(86400)));
        }
        if let Some(text) = value.strip_suffix(" ago").or_else(|| value.strip_suffix(".ago"))
            && let Some((count, unit)) = text.split_once([' ', '.'])
        {
            let scale = fori_repo::unit_seconds(unit.trim_end_matches('s').as_bytes())
                .ok_or_else(|| Error::unsupported("relative reflog date"))?;
            let delta = count.parse::<u64>().ok().and_then(|n| n.checked_mul(scale)).ok_or_else(missing)?;
            return Ok(Self::Time(now()?.saturating_sub(delta)));
        }
        let stamp = if value.contains(':') {
            fori_repo::parse_date(value)
        } else {
            let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
            let clock = now.strftime("%H:%M:%S");
            fori_repo::parse_date(&format!("{value} {clock}"))
        }
        .map_err(|_| Error::unsupported("reflog date or selector"))?;
        let (seconds, _) = stamp.split_once(' ').ok_or_else(missing)?;
        Ok(Self::Time(seconds.parse().map_err(|_| missing())?))
    }
    pub(super) fn select<H: HashKind>(
        self,
        refs: &dyn RefStore<H>,
        tip: Id<H>,
        name: &[u8],
        reference: RefName<'_>,
    ) -> Result<Id<H>> {
        if !refs.reflog_exists(reference)? {
            return Err(missing());
        }
        let log = refs.reflog(reference)?;
        let full = reference.as_bytes();
        let (seconds, index) = match self {
            Self::Time(seconds) => (seconds, None),
            Self::Index(n) => (0, Some(n)),
        };
        let mut newer = None;
        let mut count = 0;
        for entry in log.entries().rev() {
            if index == Some(count) || entry.timestamp <= seconds {
                // A creation after a deletion breaks the chain; Git keeps the current tip.
                if let Some(previous) = newer {
                    if entry.new != previous {
                        warn(full, "has gap after", &entry)?;
                    }
                } else if entry.timestamp != seconds && entry.new != tip {
                    warn(full, "unexpectedly ended on", &entry)?;
                    return Ok(tip);
                }
                return Ok(entry.new);
            }
            newer = (!entry.old.is_null()).then_some(entry.old);
            count += 1;
        }
        if let Some(n) = index {
            if n == 0 {
                return Ok(tip);
            }
            if n == count
                && let Some(old) = newer
            {
                return Ok(old);
            }
            let label = String::from_utf8_lossy(if name.is_empty() { full } else { name });
            return Err(Error::invalid(format!("log for '{label}' only has {count} entries")));
        }
        let oldest = log.entries().next().ok_or_else(missing)?;
        let _ = writeln!(
            std::io::stderr().lock(),
            "warning: log for '{}' only goes back to {}",
            String::from_utf8_lossy(if name.is_empty() { full } else { name }),
            date(&oldest)?
        );
        Ok(if oldest.old.is_null() { oldest.new } else { oldest.old })
    }
}
fn date<H: HashKind>(entry: &LogEntry<'_, H>) -> Result<String> {
    let mut raw = entry.timestamp.to_string().into_bytes();
    raw.push(b' ');
    raw.extend_from_slice(entry.timezone);
    let mut bytes = Vec::new();
    crate::for_each_ref::object::date_value(&raw, b"rfc2822", &mut bytes)?;
    String::from_utf8(bytes).map_err(|_| Error::corrupt("reflog date"))
}
fn warn<H: HashKind>(name: &[u8], reason: &str, entry: &LogEntry<'_, H>) -> Result<()> {
    let _ = writeln!(
        std::io::stderr().lock(),
        "warning: log for ref {} {reason} {}",
        String::from_utf8_lossy(name),
        date(entry)?
    );
    Ok(())
}
