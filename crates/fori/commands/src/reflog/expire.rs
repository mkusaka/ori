use crate::{Context, prune, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_refs::{LogCut, RefName, RefStore};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct Policy<'a, H: HashKind> {
    objects: OnceCell<fori_odb::ObjectStore<H>>,
    explicit: [Option<u64>; 2],
    defaults: [u64; 2],
    now: u64,
    // An exact name can only be shadowed by globs declared before its first occurrence.
    exact: BTreeMap<&'a [u8], (usize, [u64; 2])>,
    globs: Vec<Glob<'a>>,
}

struct Glob<'a> {
    raw: &'a [u8],
    pattern: OnceCell<fori_repo::Pattern>,
    limits: [u64; 2],
}

fn current_time() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Error::invalid("invalid clock"))?.as_secs())
}

// GC skips the whole expiry pass, including ref-specific patterns, only when
// both global limits parse to the epoch. An explicit expiry task still runs.
pub(crate) fn gc_enabled(ctx: &Context<'_>) -> Result<bool> {
    for key in ["gc.reflogexpire", "gc.reflogexpireunreachable"] {
        let Some(raw) = ctx.repo.config.get(key) else { return Ok(true) };
        if date(raw, prune::relative_now, None)? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn cutoff(raw: &[u8], option: &str) -> Result<u64> {
    date(raw, prune::relative_now, Some(option))
}

fn date(raw: &[u8], now: impl FnOnce() -> Result<u64>, option: Option<&str>) -> Result<u64> {
    match raw {
        // Git's parse_expiry_date treats now as all, even for clock-skewed entries.
        b"all" | b"now" => return Ok(u64::MAX),
        b"never" | b"false" => return Ok(0),
        // A zero quantity leaves the local clock unchanged in approxidate.
        b"0" | b"00" | b"@0" | b"@00" => return now(),
        _ => (),
    }
    if let Some(stamp) = prune::expiry_timestamp(raw)? {
        return Ok(stamp);
    }
    let raw = raw.strip_prefix(b"@").unwrap_or(raw);
    prune::relative_cutoff(raw, now, option)?.ok_or_else(|| Error::unsupported("reflog expiry date"))
}

impl<'a, H: HashKind> Policy<'a, H> {
    pub(crate) fn new(ctx: &'a Context<'_>, explicit: [Option<u64>; 2]) -> Result<Self> {
        Self::from_config(&ctx.repo.config, explicit)
    }

    pub(super) fn from_config(config: &'a fori_repo::Config, explicit: [Option<u64>; 2]) -> Result<Self> {
        let now = current_time()?;
        let mut policy = Self {
            objects: OnceCell::new(),
            explicit,
            defaults: [now.saturating_sub(90 * 86400), now.saturating_sub(30 * 86400)],
            now,
            exact: BTreeMap::new(),
            globs: Vec::new(),
        };
        let mut positions = BTreeMap::new();
        for (_, key, value) in config.entries() {
            let Some(key) = key.strip_prefix(b"gc.") else { continue };
            let (pattern, field) = key
                .iter()
                .rposition(|b| *b == b'.')
                .and_then(|p| key.split_at_checked(p))
                .map_or((None, key), |(p, k)| (Some(p), k.strip_prefix(b".").unwrap_or(k)));
            let field = match field {
                b"reflogexpire" => 0,
                b"reflogexpireunreachable" => 1,
                _ => continue,
            };
            let limit = date(value.unwrap_or_default(), || prune::relative_clock(now), None)?;
            let Some(pattern) = pattern else {
                policy.defaults[field] = limit;
                continue;
            };
            // Explicit limits override matching, but invalid configuration still fails above.
            if explicit.iter().all(Option::is_some) {
                continue;
            }
            if pattern.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\')) {
                let index = *positions.entry(pattern).or_insert_with(|| {
                    let index = policy.globs.len();
                    policy.globs.push(Glob { raw: pattern, pattern: OnceCell::new(), limits: [0; 2] });
                    index
                });
                policy.globs[index].limits[field] = limit;
            } else {
                let (_, values) = policy.exact.entry(pattern).or_insert((policy.globs.len(), [0; 2]));
                values[field] = limit;
            }
        }
        Ok(policy)
    }

    fn limits(&self, name: RefName<'_>) -> [u64; 2] {
        let name = name.as_bytes();
        let defaults = if name == b"refs/stash" { [0; 2] } else { self.defaults };
        let (before, fallback) = self.exact.get(name).copied().unwrap_or((self.globs.len(), defaults));
        let [total, unreachable] = self.globs[..before]
            .iter()
            .find(|g| g.pattern.get_or_init(|| fori_repo::Pattern::new(g.raw, false, false)).matches(name))
            .map_or(fallback, |g| g.limits);
        let [a, b] = self.explicit;
        [a.unwrap_or(total), b.unwrap_or(unreachable)]
    }

    fn objects(&self, ctx: &Context<'_>) -> Result<&fori_odb::ObjectStore<H>> {
        if let Some(objects) = self.objects.get() {
            return Ok(objects);
        }
        let objects = ctx.objects::<H>()?;
        Ok(self.objects.get_or_init(|| objects))
    }

    fn commit(&self, ctx: &Context<'_>, id: Id<H>, data: &mut Vec<u8>) -> Result<Option<Id<H>>> {
        if id.is_null() {
            return Ok(None);
        }
        match fori_history::peel(self.objects(ctx)?, id, fori_history::Peel::Tags, data) {
            Ok((id, ObjectKind::Commit)) => Ok(Some(id)),
            Ok(_) => Ok(None),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    // The auto condition counts HEAD candidates before marking reachable
    // commits. Only the real expiry pass may decide which rows to remove.
    pub(crate) fn due(&self, ctx: &Context<'_>, refs: &dyn RefStore<H>, mut limit: i64) -> Result<bool> {
        let head = RefName::new(b"HEAD")?;
        if !refs.reflog_exists(head)? {
            return Ok(false);
        }
        let [total, unreachable] = self.limits(head);
        let mut data = Vec::new();
        for row in refs.reflog_for_edit(head)?.checked_entries() {
            let row = row?;
            if row.timestamp < total
                || (row.timestamp < unreachable
                    && (self.commit(ctx, row.old, &mut data)?.is_some()
                        || self.commit(ctx, row.new, &mut data)?.is_some()))
            {
                limit -= 1;
                if limit == 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Never use the moving-image path for immediate expiry, which can consume a peer's new row.
    pub(super) fn replan(&self, name: RefName<'_>) -> bool {
        let [total, unreachable] = self.limits(name);
        (1..self.now).contains(&total.max(unreachable))
    }

    /// A read-only no-op is safe without a reservation; a due row must be planned again under lock.
    pub(super) fn might_expire(&self, name: RefName<'_>, log: &fori_refs::Reflog<H>) -> bool {
        let [total, unreachable] = self.limits(name);
        let cutoff = total.max(unreachable);
        cutoff != 0 && log.checked_entries().any(|row| !row.is_ok_and(|row| row.timestamp >= cutoff))
    }

    pub(super) fn needs_settings(&self, name: RefName<'_>) -> bool {
        // Git looks up a non-HEAD tip before comparing the limits, even
        // when every row expires. HEAD only walks for reachability.
        let [total, unreachable] = self.limits(name);
        unreachable > 0 && (name.as_bytes() != b"HEAD" || unreachable > total)
    }

    pub(crate) fn cut_with_history<'p>(
        &'p self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        name: RefName<'_>,
        walk: &mut Option<fori_history::History<'p, H>>,
    ) -> Result<LogCut<H>> {
        let [total, unreachable] = self.limits(name);
        if total == u64::MAX {
            return Ok(LogCut::All);
        }
        if total >= unreachable || !refs.reflog_exists(name)? {
            return Ok(LogCut::Before(total));
        }
        let log = refs.reflog_for_edit(name)?;
        self.cut_for_image(ctx, refs, name, &log, walk)
    }

    pub(crate) fn cut_for_image<'p>(
        &'p self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        name: RefName<'_>,
        log: &fori_refs::Reflog<H>,
        walk: &mut Option<fori_history::History<'p, H>>,
    ) -> Result<LogCut<H>> {
        let [total, unreachable] = self.limits(name);
        if total == u64::MAX {
            return Ok(LogCut::All);
        }
        if total >= unreachable {
            return Ok(LogCut::Before(total));
        }
        let mut candidates = std::collections::BTreeSet::new();
        for entry in log.checked_entries() {
            let entry = entry?;
            if (total..unreachable).contains(&entry.timestamp) {
                candidates.extend([entry.old, entry.new]);
            }
        }
        candidates.remove(&Id::null());
        if candidates.is_empty() {
            return Ok(LogCut::Before(total));
        }
        let mut data = Vec::new();
        let mut commit = |id| self.commit(ctx, id, &mut data);
        // Share parsed commits, never the reachability decision for a different tip.
        let history = match walk {
            Some(history) => history,
            None => walk.insert(ranges::history(ctx, self.objects(ctx)?)?),
        };
        let mut todo = Vec::new();
        if name.as_bytes() == b"HEAD" {
            ranges::ref_pages(refs, b"refs/", |page| {
                for row in page.rows() {
                    if row.symbolic.is_none()
                        && let Some(id) = commit(row.id)?
                    {
                        todo.push(history.position(id)?);
                    }
                }
                Ok(())
            })?;
        } else if let Some(id) = refs.resolve(name)?.id
            && let Some(tip) = commit(id)?
        {
            todo.push(history.position(tip)?);
        } else {
            return Ok(LogCut::Before(unreachable));
        }
        let mut detached = HashSet::new();
        let mut targets = BTreeMap::new();
        for id in candidates {
            if let Some(peeled) = commit(id)? {
                targets.entry(peeled).or_insert_with(Vec::new).push(id);
            }
        }
        let mut visited = HashSet::new();
        while let Some(pos) = todo.pop() {
            if targets.is_empty() {
                break;
            }
            if visited.insert(pos) {
                let row = history.get(pos)?;
                targets.remove(&row.id);
                todo.extend_from_slice(row.parents);
            }
        }
        for ids in targets.into_values() {
            detached.extend(ids);
        }
        Ok(LogCut::Expire { total, unreachable, detached })
    }
}

#[cfg(test)]
mod tests {
    use fori_core::{Reason, Result};

    fn date(raw: &[u8], now: u64, option: Option<&str>) -> Result<u64> {
        super::date(raw, || Ok(now), option)
    }

    #[test]
    fn indexed_expiry_preserves_first_match_and_skips_shadowed_globs() -> Result<()> {
        use fori_repo::{Config, Scope, Source};
        type Policy<'a> = super::Policy<'a, fori_core::Sha1>;
        let mut config = Config::default();
        let local = || Source { scope: Scope::Local, file: None };
        for i in 0..64 {
            config.parse(local(), format!("[gc \"refs/heads/r{i}\"]\nreflogExpire = never\n").as_bytes())?;
        }
        config.parse(
            local(),
            br#"[gc "refs/heads/r*"]
            reflogExpire = all
            [gc "refs/heads/r63"]
            reflogExpireUnreachable = all
            [gc "refs/heads/rest"]
            reflogExpire = all
            [gc "refs/heads/*"]
            reflogExpire = all
            [gc "refs/heads/r*"]
            reflogExpire = never
        "#,
        )?;
        let policy = Policy::from_config(&config, [None; 2])?;
        assert_eq!((policy.exact.len(), policy.globs.len()), (65, 2));
        let limits = |name| fori_refs::RefName::new(name).map(|name| policy.limits(name));
        assert_eq!(limits(b"refs/heads/r63")?, [0, u64::MAX]);
        assert!(policy.globs.iter().all(|g| g.pattern.get().is_none()));
        assert_eq!(limits(b"refs/heads/rest")?, [0, 0]);
        assert!(policy.globs[0].pattern.get().is_some() && policy.globs[1].pattern.get().is_none());
        assert_eq!(limits(b"refs/heads/other")?, [u64::MAX, 0]);
        assert_eq!(limits(b"refs/stash")?, [0; 2]);
        let forced = Policy::from_config(&config, [Some(0), Some(1)])?;
        assert!(forced.exact.is_empty() && forced.globs.is_empty());
        config.parse(local(), b"[gc \"*\"]\nreflogExpire = invalid-date\n")?;
        assert!(Policy::from_config(&config, [Some(0); 2]).is_err());
        Ok(())
    }

    #[test]
    fn zero_expiry() -> Result<()> {
        for raw in ["0", "00", "@0", "@00"] {
            assert_eq!(date(raw.as_bytes(), 123, None)?, 123);
        }
        for raw in ["never", "false", "@0 +0000", "@0 -0700"] {
            assert_eq!(date(raw.as_bytes(), 123, None)?, 0);
        }
        assert_eq!(date(b"now", 123, None)?, u64::MAX);
        Ok(())
    }

    #[test]
    fn zoned_expiry() -> Result<()> {
        use crate::prune;
        for (input, expected) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-01-01 01:00:00 +0100", 0),
            ("2000-02-29T12:00:00Z", 951_825_600),
            ("2025-06-15T15:06:40Z", 1_750_000_000),
            ("2025-06-15 20:51:40 +0545", 1_750_000_000),
            ("2025-06-15T11:36:40-03:30", 1_750_000_000),
            ("2025-06-16T00:06:40+0900", 1_750_000_000),
            ("2099-12-31T23:59:59Z", 4_102_444_799),
        ] {
            assert_eq!(date(input.as_bytes(), 1, None)?, expected);
            assert_eq!(prune::cutoff(input.as_bytes())?, expected);
            assert!(prune::expiry(input.as_bytes()).is_err());
        }
        for input in [
            "1969-12-31T23:00:00-0100",
            "1970-01-01T00:00:00+0001",
            "2100-01-01T00:00:00+0100",
            "2099-12-31T23:59:59-0200",
            "2025-02-29T00:00:00Z",
            "2025-06-15T24:00:00Z",
            "2025-06-15T23:59:60Z",
            "2025-06-15T15:06:40",
            "2025-06-15T15:06:40.5Z",
            "2025-06-15T15:06:40-00:01",
            "2025-06-15T15:06:40 -0001",
            "2025-06-15T15:06:40+24:00",
            "2025-06-15T15:06:40+0160",
            "2025-06-15T15:06:40Z\nnow",
            "2025-06-15T15:06:40Z[UTC]",
        ] {
            assert!(date(input.as_bytes(), 1, None).is_err(), "{input}");
            assert!(prune::cutoff(input.as_bytes()).is_err(), "{input}");
        }
        Ok(())
    }

    #[test]
    fn numeric_expiry() -> Result<()> {
        use crate::prune;
        for (input, expected) in [
            ("100000000", 100_000_000),
            ("@4102444799", 4_102_444_799),
            ("@0 +0000", 0),
            ("@4102444800 -0700", 4_102_444_800),
        ] {
            assert_eq!(date(input.as_bytes(), 100_000, None)?, expected);
            assert_eq!(prune::cutoff(input.as_bytes())?, expected);
        }
        for input in ["@1", "20251231", "@4102444800", "9999999999.days.ago", "@18446744073709551615 +0000"] {
            assert!(date(input.as_bytes(), 100_000, None).is_err());
            assert!(prune::cutoff(input.as_bytes()).is_err());
        }
        // Collection syntax must not broaden other cleanup policies.
        assert!(prune::expiry(b"@4102444800 -0700").is_err());
        assert!(prune::expiry(b"4102444799").is_err());
        assert_eq!(prune::expiry(b"@1750000000")?, 1_750_000_000);
        Ok(())
    }

    #[test]
    fn fixed_ages() -> Result<()> {
        use crate::prune;
        let now = 1_750_000_000;
        for (raw, age) in [
            ("1 week 2 days", 777_600),
            ("1.day.2.hours.3.minutes.4.seconds.ago", 93_784),
            ("0 minutes 49 seconds ago", 49),
            ("1 day 100000 seconds ago", 186_400),
            ("1 day 99999999 seconds ago", 100_086_399),
            ("yesterday", 86400),
            ("LAST WEEK two Days AGO", 777_600),
            ("one.hour.5.minutes.ten.seconds", 3910),
            ("three seconds four seconds five seconds six seconds", 18),
            ("seven minutes eight seconds nine hours", 32828),
        ] {
            assert_eq!(date(raw.as_bytes(), now, None)?, now - age);
            assert_eq!(prune::fixed_age(raw.as_bytes(), None, false)?, age);
            assert!(prune::expiry(raw.as_bytes()).is_err());
            assert!(prune::cutoff(raw.as_bytes()).is_err());
        }
        for raw in [
            "0 days 500000000 seconds ago",
            "50 days 100000000 seconds ago",
            "1 day 2 hours 100000000 seconds ago",
            "20200101 seconds 120000 seconds ago",
            "2020 seconds 01 hours 02 minutes 120000 seconds ago",
            "1 day 0002 hours ago",
            "0002 days 1 hour ago",
            "1 day 99999999 weeks ago",
            "1 day 0002 months ago",
            "1 day ago 2 hours",
            "1 day 1",
            "one week ten",
            "zero days",
            "eleven minutes",
            "two seconds yesterday",
            "one day 500000000 seconds",
            "last day 0002 hours",
        ] {
            assert!(date(raw.as_bytes(), now, None).is_err(), "{raw}");
            assert!(prune::collection_cutoff(raw.as_bytes()).is_err(), "{raw}");
        }
        Ok(())
    }

    #[test]
    fn calendar_pairs_validate_both_steps() -> Result<()> {
        use crate::prune;
        for raw in ["1 day 2 months ago", "one month two days", "one year one month", "1 month 24 hours"] {
            let raw = raw.as_bytes();
            let end = prune::relative_cutoff(raw, || Ok(1750000100), None)?.unwrap();
            assert!(end < 1750000100);
            assert!(prune::fixed_age(raw, None, false).is_err());
            assert!(prune::expiry(raw).is_err());
            assert!(prune::cutoff(raw).is_err());
            assert!(prune::relative_cutoff(raw, || Ok(86400), None).is_err());
        }
        for raw in [
            "1 day 0 months ago",
            "one month 0002 days",
            "2 years 100000000 seconds",
            "120000 seconds 1 year",
            "20250101 seconds last month",
            "1 month 2 days 3 hours",
            "1 year 2 months ago ago",
            "1 month 1 Sunday",
            "one month 24 hours midnight noon",
        ] {
            assert!(prune::relative_cutoff(raw.as_bytes(), || panic!("sampled: {raw}"), None).is_err());
        }
        Ok(())
    }

    #[test]
    fn compound_clocks_reject_competing_calendar_fields() -> Result<()> {
        use crate::prune;
        for (prefix, seconds) in [
            ("1 day 1 hour", 90_000),
            ("one.week.2.days.ago", 777_600),
            ("one week 2 days 3 hours", 788_400),
            ("one second two minutes THREE hours last day", 97_321),
        ] {
            assert_eq!(prune::fixed_age(prefix.as_bytes(), None, true)?, seconds);
            let raw = format!("{prefix} 3:08:20 pm");
            assert!(prune::expiry(raw.as_bytes()).is_err());
            assert!(prune::cutoff(raw.as_bytes()).is_err());
        }
        for raw in [
            "1 day 2 hours 03 minutes 15:08:20",
            "2020 seconds 1 hour 2 minutes 12:00",
            "1.day.2.hours.3.minutes.ago.noon",
            "0 hours one minute midnight",
            "1 day 0 hours noon",
            "1 week 100000 seconds noon",
            "20250615 seconds 1 day 12:00",
            "1 day 0002 hours noon",
            "1 day ago 1 hour noon",
            "1 day 2 months noon ago",
            "1 day 2 hours 1pm 2pm",
            "1 day 2 hours 12:00 UTC",
            "15:08:20 1 day 2 hours 03 minutes",
            "noon 1 hour ago 1 day",
            "3 PM last month 3 PM",
            "12:00 0 hours",
            "12:00 1 day noon",
        ] {
            let now = || panic!("sampled clock before rejecting {raw}");
            assert!(prune::collection_cutoff_at(raw.as_bytes(), now).is_err(), "{raw}");
        }
        assert!(date(b"one hour two minutes noon", 3719, None).is_err());
        Ok(())
    }

    #[test]
    fn leading_calendar_clocks_validate_before_sampling() {
        for raw in [
            "midnight 0 Sundays",
            "3pm 0 years",
            "noon 0002 months",
            "3 PM 100000 months",
            "12:00 last month 1 hour 1pm",
            "tea last year ago ago",
            "noon one Monday 2pm",
            "midnight yesterday noon",
            "3 PM 1 year 1 month 1 day",
        ] {
            let now = || panic!("sampled clock before rejecting {raw}");
            assert!(crate::prune::collection_cutoff_at(raw.as_bytes(), now).is_err(), "{raw}");
        }
    }

    #[test]
    fn clocked_calendar_pairs_validate_before_sampling() -> Result<()> {
        use crate::prune;
        for raw in [
            "one month 24 hours midnight",
            "1 month 2 weeks 3pm",
            "1 day 2 months noon",
            "12:00 last month 1 hour",
            "3 PM 1 year 1 month",
            "3pm 1 year 1 day",
            "one.year.one.month.ago.3:08:20 PM",
        ] {
            let raw = raw.as_bytes();
            let now = 1750000100;
            let cutoff = prune::relative_cutoff(raw, || Ok(now), None)?.unwrap();
            assert!(cutoff < now);
            assert_eq!(date(raw, now, None)?, cutoff);
            assert!(prune::relative_cutoff(raw, || Ok(86400), None).is_err());
            assert!(prune::expiry(raw).is_err());
            assert!(prune::cutoff(raw).is_err());
        }
        for raw in [
            "1 month 1 day 24:00",
            "1 month 1 day ago noon ago",
            "1 month 1 hour 00:00:00.5",
            "1 month 1 hour 3pm UTC",
            "1 day 1 month 12:00 noon",
            "1 year 1 month 1 day 12:00",
            "1 year 0001 month 3pm",
            "100000 seconds 1 year noon",
            "noon 0002 months 1 day",
            "3 PM 1 day 0 months",
            "12:00 1 month 1 day ago midnight",
            "tea 1 year 120000 seconds",
        ] {
            let now = || panic!("sampled clock before rejecting {raw}");
            assert!(prune::collection_cutoff_at(raw.as_bytes(), now).is_err(), "{raw}");
        }
        Ok(())
    }

    #[test]
    fn calendar_clocks_stay_in_collection_grammar() {
        use crate::prune;
        // Do not broaden the shared index and worktree cleanup parsers.
        for raw in [
            "last Friday noon",
            "1.month.ago.00:01",
            "two years 3 PM",
            "1.week.AGO.tea",
            "noon one day",
            "3 PM last week 1 hour",
            "11:59:59 1.day.ago",
            "3 PM last month",
            "tea last year",
            "noon two Sundays",
            "12:00 yesterday",
        ] {
            assert!(prune::expiry(raw.as_bytes()).is_err(), "{raw}");
            assert!(prune::cutoff(raw.as_bytes()).is_err(), "{raw}");
        }
        for raw in [
            "last Sunday 12:00:00.5",
            "one.month.ago.noon.ago",
            "last year 3 pm UTC",
            "1 month 2 weeks 3pm noon",
            "0002 Mondays noon",
            "20250615.months.12:00",
            "0 years midnight",
        ] {
            let now = || panic!("sampled clock before rejecting {raw}");
            assert!(prune::collection_cutoff_at(raw.as_bytes(), now).is_err(), "{raw}");
        }
    }

    #[test]
    fn compound_expiry() -> Result<()> {
        let parse = |s: &[u8]| date(s, 100_000, Some("expire"));
        assert_eq!(parse(b"1 day 1 second ago")?, 13_599);
        assert_eq!(parse(b"1.hour.30.minutes.ago")?, 94_600);
        assert_eq!(parse(b"@2147483648")?, 2_147_483_648);
        assert!(parse(b"1 day 2147483648 seconds ago").is_err_and(|e| matches!(e.reason(), Reason::Invalid(_))));
        assert!(parse(b"1 day 4 hours ago").is_err_and(|e| matches!(e.reason(), Reason::Unsupported(_))));
        assert!(parse(b"1 day 1 second ago 2 hours").is_err());
        Ok(())
    }
}
