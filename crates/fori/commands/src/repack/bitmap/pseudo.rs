//! Select pseudo-merge parents in index order; encoding maps them to pack positions.
use super::{Context, Error, HashKind, HashMap, HashSet, Id, ObjectKind, ObjectStore, Peel, Result, peel};
use std::collections::BTreeMap;

fn threshold(value: &[u8]) -> Result<u64> {
    if let Ok(epoch) = std::str::from_utf8(value).unwrap_or_default().parse() {
        return Ok(epoch);
    }
    if value != b"1.month.ago" {
        return crate::prune::expiry(value);
    }
    let invalid = |_| Error::invalid("invalid pseudo-merge month");
    let zone = jiff::tz::TimeZone::try_system().map_err(invalid)?;
    let now = jiff::Timestamp::now().to_zoned_datetime(zone.clone());
    // Normalize excess days into the following month, as for Git's approxidate.
    let date = now
        .date()
        .first_of_month()
        .checked_sub(jiff::Span::new().months(1))
        .and_then(|d| d.checked_add(jiff::Span::new().days(i64::from(now.day()) - 1)))
        .map_err(invalid)?;
    let stamp = date.to_datetime(now.time()).to_zoned_datetime(zone).map_err(invalid)?.timestamp();
    Ok(stamp.as_second().max(0) as u64)
}

pub(super) fn select<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    positions: &HashMap<&Id<H>, usize>,
    candidates: &[(u64, u32, bool)],
    commits: &[u32],
) -> Result<Vec<Vec<u32>>> {
    let mut configs = BTreeMap::new();
    for (_, key, value) in ctx.repo.config.entries() {
        let Some(key) = key.strip_prefix(b"bitmappseudomerge.") else { continue };
        let Some(dot) = key.iter().rposition(|&b| b == b'.') else { continue };
        let (name, suffix) = key.split_at(dot);
        let Some(field) = suffix.strip_prefix(b".") else { continue };
        let value = value.ok_or_else(|| {
            Error::invalid(format!("missing value for 'bitmappseudomerge.{}'", String::from_utf8_lossy(key)))
        })?;
        configs.entry(name).or_insert_with(HashMap::new).insert(field, value);
    }
    if configs.is_empty() {
        return Ok(Vec::new());
    }
    let selected: HashSet<_> = commits.iter().copied().collect();
    let dates: HashMap<_, _> = candidates.iter().map(|&(time, row, _)| (row, time)).collect();
    let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
    let mut result = Vec::new();
    let mut scratch = Vec::new();
    for (name, values) in configs {
        let name = String::from_utf8_lossy(name);
        let error = || Error::invalid(format!("invalid pseudo-merge group '{name}'"));
        let get = |key: &str| values.get(key.as_bytes()).copied();
        let number = |key: &str, default| -> Result<f64> {
            let Some(raw) = get(key) else { return Ok(default) };
            let value: f64 = std::str::from_utf8(raw).map_err(|_| error())?.parse().map_err(|_| error())?;
            if !value.is_finite() {
                return Err(error());
            }
            Ok(value)
        };
        let size = |key: &str, default| -> Result<usize> {
            let Some(raw) = get(key) else { return Ok(default) };
            std::str::from_utf8(raw).map_err(|_| error())?.parse().map_err(|_| error())
        };
        let raw = get("pattern")
            .ok_or_else(|| Error::invalid(format!("pseudo-merge group '{name}' missing required pattern")))?;
        let pattern = std::str::from_utf8(raw).map_err(|_| error())?;
        let re = regex::bytes::RegexBuilder::new(&format!("^{}", pattern.strip_prefix('^').unwrap_or(pattern)))
            .unicode(false)
            .build()
            .map_err(|_| error())?;
        let stable = threshold(get("stablethreshold").unwrap_or(b"1.month.ago"))?;
        let recent = threshold(get("threshold").unwrap_or(b"1.week.ago"))?;
        if recent < stable {
            return Err(Error::invalid(format!(
                "pseudo-merge group '{name}' has unstable threshold before stable one"
            )));
        }
        let chunk = size("stablesize", 512)?;
        let limit = size("maxmerges", 64)?;
        let decay = number("decay", 1.0)?;
        let sample = number("samplerate", 1.0)?;
        if chunk == 0 || limit > 65536 || decay < 0.0 || sample <= 0.0 || sample > 1.0 {
            return Err(error());
        }
        let mut buckets = BTreeMap::new();
        crate::ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
            for row in page.rows() {
                let Some(caps) = re.captures(row.name) else { continue };
                let (id, kind) = peel(store, row.id, Peel::Tags, &mut scratch)?;
                if kind != ObjectKind::Commit {
                    continue;
                }
                let Some(&pos) = positions.get(&id) else { continue };
                let pos = pos as u32;
                let time = *dates.get(&pos).ok_or_else(error)?;
                if time > recent || (time > stable && selected.contains(&pos)) {
                    continue;
                }
                let key = caps
                    .iter()
                    .skip(usize::from(caps.len() > 1))
                    .flatten()
                    .map(|m| m.as_bytes())
                    .collect::<Vec<_>>()
                    .join(&b'-');
                buckets.entry(key).or_insert_with(Vec::new).push((time, pos));
            }
            Ok(())
        })?;
        let weight = |i: usize| 1.0 / (i as f64).powf(decay);
        let scale: f64 = (1..=limit).map(weight).sum();
        for mut rows in buckets.into_values() {
            rows.sort_unstable();
            rows.dedup();
            let (old, young) = rows.split_at(rows.partition_point(|&(time, _)| time <= stable));
            result.extend(old.chunks(chunk).map(|part| part.iter().map(|&(_, pos)| pos).collect()));
            let mut start = 0;
            for i in 1..=limit {
                if start == young.len() {
                    break;
                }
                let count = (young.len() as f64 * weight(i) / scale).round() as usize;
                let end = if count < 8 { young.len() } else { (start + count).min(young.len()) };
                let members: Vec<_> = young
                    .iter()
                    .enumerate()
                    .take(end)
                    .skip(start)
                    .filter(|(j, _)| j % (1.0 / sample) as usize == 0)
                    .map(|(_, &(_, pos))| pos)
                    .collect();
                if !members.is_empty() {
                    result.push(members);
                }
                start = end;
            }
        }
    }
    Ok(result)
}
