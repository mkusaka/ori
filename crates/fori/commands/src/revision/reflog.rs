use super::{missing, number};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{LogEntry, RefName, RefStore, Reflog};
use std::io::Write;

pub(crate) struct Found<H: HashKind> {
    pub name: Vec<u8>,
    pub id: Id<H>,
    pub target: Vec<u8>,
    own: bool,
}

impl<H: HashKind> Found<H> {
    pub(super) fn log_name(&self) -> Option<&[u8]> {
        if self.own { Some(&self.name) } else { (self.target != self.name).then_some(&self.target) }
    }
}

pub(crate) fn previous<H: HashKind>(refs: &dyn RefStore<H>, index: usize) -> Result<Vec<u8>> {
    if !refs.reflog_exists(RefName::new(b"HEAD")?)? {
        return Err(missing());
    }
    crate::refs::previous_in(refs, index)?.ok_or_else(missing)
}

// Only the final @{...} can be the entry selector. Earlier marks belong
// to the branch spelling used in ambiguity and cutoff diagnostics.
pub(crate) fn spelling(input: &[u8]) -> &[u8] {
    input.windows(2).rposition(|pair| pair == b"@{").map_or(input, |at| &input[..at])
}

// refs.c:repo_dwim_log counts only candidates with logs, including a
// symbolic target's log. A bare @{...} instead selects HEAD's terminal ref.
pub(crate) fn lookup<H: HashKind>(
    ctx: &crate::Context<'_>,
    refs: &dyn RefStore<H>,
    name: &[u8],
    spelling: &[u8],
    require_log: bool,
    report: bool,
) -> Result<Option<Found<H>>> {
    let key = if matches!(name, b"" | b"@") { b"HEAD".as_slice() } else { name };
    let mut found = None;
    for &(prefix, suffix) in super::REF_RULES {
        let candidate = [prefix, key, suffix].concat();
        let Some(reference) = super::ref_candidate(&candidate) else { continue };
        let target = refs.resolve(reference)?;
        let Some(id) = target.id else { continue };
        let full = if name.is_empty() { target.name.clone() } else { candidate };
        let own = require_log && refs.reflog_exists(RefName::new(&full)?)?;
        if require_log
            && !name.is_empty()
            && !own
            && (full == target.name || !refs.reflog_exists(RefName::new(&target.name)?)?)
        {
            continue;
        }
        if found.is_some() {
            eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(spelling));
            break;
        }
        found = Some(Found { name: full, id, target: target.name, own });
        if name.is_empty() || !report || !ctx.repo.config.boolean("core.warnambiguousrefs", true)? {
            break;
        }
    }
    Ok(found)
}

#[derive(Clone, Copy)]
pub(crate) enum Selector {
    Index(usize),
    Time(u64),
}
impl Selector {
    // object-name.c treats large decimal selectors as epoch seconds, even
    // when reflog-walk.c subsequently uses the digits as a cursor index.
    pub(crate) fn decimal(n: usize) -> Self {
        if n >= 100_000_000 { Self::Time(n as u64) } else { Self::Index(n) }
    }

    pub(super) fn parse(raw: &[u8], listing: bool) -> Result<Self> {
        if raw.iter().all(u8::is_ascii_digit) {
            return Ok(Self::decimal(number(raw)?));
        }
        let value = std::str::from_utf8(raw).map_err(|_| missing())?;
        // Approximate selectors tolerate commentary after the time expression.
        let value = match value.split_once('[') {
            Some((time, prose)) if prose.trim_end().ends_with(']') => time.trim_end(),
            _ => value,
        };
        let now = || u64::try_from(crate::for_each_ref::object::date_now()).map_err(|_| missing());
        if value.eq_ignore_ascii_case("now") {
            return Ok(Self::Time(now()?));
        }
        if value.eq_ignore_ascii_case("yesterday") {
            return Ok(Self::Time(now()?.saturating_sub(86400)));
        }
        if let Some(n) = raw.strip_prefix(b"-")
            && n.iter().all(u8::is_ascii_digit)
        {
            // Previous checkout is only valid as a standalone base, handled by revision::base.
            return Err(missing());
        }
        if listing
            && let Some(seconds) = value.strip_prefix('@').and_then(|s| s.parse::<u64>().ok())
            && seconds >= 100_000_000
        {
            return Ok(Self::Time(seconds));
        }
        if value.ends_with(" ago") || value.ends_with(".ago") {
            return crate::rev_list::time(value.as_bytes()).map(Self::Time);
        }
        let stamp = if value.contains(':') {
            fori_repo::parse_date(value)
        } else {
            let now = jiff::Timestamp::from_second(crate::for_each_ref::object::date_now())
                .map_err(|_| missing())?
                .to_zoned_datetime(jiff::tz::TimeZone::system());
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
        report: bool,
    ) -> Result<Id<H>> {
        if !refs.reflog_exists(reference)? {
            return Err(missing());
        }
        self.select_log(&refs.reflog(reference)?, tip, name, reference.as_bytes(), report)
    }

    pub(super) fn empty<H: HashKind>(self, tip: Id<H>, full: &[u8]) -> Result<Id<H>> {
        if matches!(self, Self::Index(0)) { Ok(tip) } else { Err(empty(full)) }
    }

    pub(crate) fn select_log<H: HashKind>(
        self,
        log: &Reflog<H>,
        tip: Id<H>,
        requested: &[u8],
        full: &[u8],
        report: bool,
    ) -> Result<Id<H>> {
        let name = if requested.is_empty() { full.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD") } else { requested };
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
        if count == 0 {
            return self.empty(tip, full);
        }
        if let Some(n) = index {
            if n == count
                && let Some(old) = newer
            {
                return Ok(old);
            }
            let label = String::from_utf8_lossy(name);
            return Err(Error::invalid(format!("log for '{label}' only has {count} entries")));
        }
        let oldest = log.entries().next().ok_or_else(missing)?;
        if report {
            let _ = writeln!(
                std::io::stderr().lock(),
                "warning: log for '{}' only goes back to {}",
                String::from_utf8_lossy(name),
                date(&oldest)?
            );
        }
        Ok(if oldest.old.is_null() { oldest.new } else { oldest.old })
    }
}
pub(crate) fn empty(full: &[u8]) -> Error {
    Error::invalid(format!("log for {} is empty", String::from_utf8_lossy(full)))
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
