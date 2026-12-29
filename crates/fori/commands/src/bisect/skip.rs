use super::{HashKind, Id, Result, unsupported};
use std::collections::BTreeSet;

pub(super) enum Choice<H: HashKind> {
    Test { candidate: Id<H>, count: usize, reaches: usize },
    Exhausted { tried: Vec<Id<H>>, possible: Vec<Id<H>> },
    MergeBase(Id<H>),
    InvalidBounds,
    NoPaths,
}

// Git bisect.c, get_prn and skip_away: the size of the surviving list is
// the seed. Both the wrapping and the order of divisions affect checkout.
fn offset(count: usize) -> usize {
    let random = (count as u32).wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16 & 32767;
    let scaled = (count as u128 * u128::from(random)) / 32768;
    (scaled * u128::from(random.isqrt()) / 32768u128.isqrt()) as usize
}

pub(super) fn choose<H: HashKind>(
    ids: Vec<Id<H>>,
    skipped: &BTreeSet<Id<H>>,
    graph: Option<super::weights::Weights>,
    hidden_parent: bool,
) -> Result<Choice<H>> {
    let count = ids.len();
    let bad = *ids.first().ok_or_else(unsupported)?;
    if skipped.is_empty() {
        // Without skips the first near-half weight wins, starting one
        // commit after the known-good boundary's immediate successor.
        let tolerance = (count / 1024).saturating_sub(1).max(1);
        let first = if count <= 2 || hidden_parent { 1 } else { 2 };
        let weight = count.saturating_sub(tolerance).div_ceil(2).max(first);
        let position = graph.as_ref().map_or(count - weight, |weights| weights.best);
        let candidate = *ids.get(position).ok_or_else(unsupported)?;
        let reaches = graph.as_ref().and_then(|g| g.reaches.get(position)).copied().unwrap_or(weight);
        return Ok(Choice::Test { candidate, count, reaches });
    }
    let mut ranked: Vec<_> = ids
        .iter()
        .copied()
        .enumerate()
        .map(|(i, id)| {
            let weight = graph.as_ref().and_then(|g| g.reaches.get(i)).copied().unwrap_or(count - i);
            (weight, id)
        })
        .collect();
    ranked.sort_unstable_by_key(|&(n, id)| (std::cmp::Reverse(n.min(count.saturating_sub(n))), id));
    let &(reaches, first) = ranked.first().ok_or_else(unsupported)?;
    if !skipped.contains(&first) {
        return Ok(Choice::Test { candidate: first, count, reaches });
    }
    let (mut tried, remaining): (Vec<_>, Vec<_>) =
        ranked.into_iter().map(|(_, id)| id).partition(|id| skipped.contains(id));
    if remaining.is_empty() || remaining.as_slice() == [bad] {
        tried.extend(remaining);
        return Ok(Choice::Exhausted { tried, possible: ids });
    }
    let index = offset(remaining.len());
    let mut candidate = *remaining.get(index).ok_or_else(unsupported)?;
    if candidate == bad {
        candidate = *remaining.get(index.saturating_sub(1)).ok_or_else(unsupported)?;
    }
    Ok(Choice::Test { candidate, count, reaches })
}

#[test]
fn skip_never_indexes_past_a_candidate() {
    for n in [1, 2, 3, 8, 31, 100, 10_000, usize::MAX] {
        assert!(offset(n) < n);
    }
}
