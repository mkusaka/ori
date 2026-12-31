//! CDAT stores a 30-bit level and a 34-bit time. GDA2 offsets count from that stored time.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
const HIGH: u32 = 0x8000_0000;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const MAX_LEVEL: u32 = 0x3fff_ffff;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Default)]
pub(super) struct Generation {
    pub(super) level: u32,
    pub(super) date: u64,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures final(range).end == old(range).end,
        old(range).start < old(range).end ==> ret == Some(old(range).start) && final(range).start == old(range).start+1,
        old(range).start >= old(range).end ==> ret is None && final(range).start == old(range).start,
))]
#[inline]
pub(super) fn edge(range: &mut Range<usize>) -> Option<usize> {
    range.next()
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Visit {
    Cycle,
    Descend,
    Reuse,
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(row).level == 0x8000_0000, final(row).date == old(row).date,
))]
#[inline]
pub(super) fn enter(row: &mut Generation) {
    row.level = HIGH;
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Cycle <==> level == 0x8000_0000,
        ret is Descend <==> level == 0,
        ret is Reuse <==> level != 0 && level != 0x8000_0000,
        final(path)@ == if level == 0 { old(path)@.push(child) } else { old(path)@ },
))]
#[inline]
pub(super) fn follow(level: u32, child: usize, path: &mut Vec<usize>) -> Visit {
    match level {
        HIGH => Visit::Cycle,
        0 => {
            path.push(child);
            Visit::Descend
        }
        _ => Visit::Reuse,
    }
}

// Different parents can supply the longest path and the latest corrected date.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret.level == if saved.level >= parent.level { saved.level } else { parent.level },
        ret.date == if saved.date >= parent.date { saved.date } else { parent.date },
))]
#[inline]
pub(super) fn merge(saved: Generation, parent: Generation) -> Generation {
    Generation { level: saved.level.max(parent.level), date: saved.date.max(parent.date) }
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(frames)@ == if count > 1 { old(frames)@.push((remaining.start, maximum)) } else { old(frames)@ },
))]
#[inline]
pub(super) fn suspend(
    frames: &mut Vec<(usize, Generation)>,
    count: usize,
    remaining: &Range<usize>,
    maximum: Generation,
) {
    if count > 1 {
        frames.push((remaining.start, maximum));
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures edges.end == edges.start + 1 ==> ret == Some(parent) && final(frames)@ == old(frames)@ &&
            *final(remaining) == *old(remaining),
        edges.end != edges.start + 1 && old(frames)@.len() == 0 ==> ret is None &&
            final(frames)@ == old(frames)@ && *final(remaining) == *old(remaining),
        edges.end != edges.start + 1 && old(frames)@.len() > 0 ==> {
            let (next, saved) = old(frames)@.last();
            &&& final(frames)@ == old(frames)@.drop_last()
            &&& final(remaining).start == next && final(remaining).end == edges.end
            &&& ret is Some
            &&& ret->Some_0.level == if saved.level >= parent.level { saved.level } else { parent.level }
            &&& ret->Some_0.date == if saved.date >= parent.date { saved.date } else { parent.date }
        },
))]
#[inline]
pub(super) fn resume(
    frames: &mut Vec<(usize, Generation)>,
    edges: &Range<usize>,
    remaining: &mut Range<usize>,
    parent: Generation,
) -> Option<Generation> {
    if matches!(edges.end.checked_sub(edges.start), Some(1)) {
        // The exhausted range is also correct for this child.
        return Some(parent);
    }
    let (next, saved) = frames.pop()?;
    *remaining = next..edges.end;
    Some(merge(saved, parent))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == if parent < 0x3fff_ffff { parent + 1 } else { 0x3fff_ffffint },
))]
#[inline]
pub(super) fn next_level(parent: u32) -> u32 {
    parent.saturating_add(1).min(MAX_LEVEL)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> parent < u64::MAX,
        ret is Some ==> ret->Some_0 == if stamp > parent { stamp as int } else { parent + 1 },
))]
#[inline]
pub(super) fn next_date(stamp: u64, parent: u64) -> Option<u64> {
    Some(stamp.max(parent.checked_add(1)?))
}

// Zero generations are checked separately for consistency across the graph.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (value != 0 && value <= maximum &&
        (corrected || maximum != 0x3fff_ffff || value != maximum)),
))]
#[inline]
pub(super) fn invalid(corrected: bool, maximum: u64, value: u64) -> bool {
    let saturated = !corrected && maximum == u64::from(MAX_LEVEL) && value == maximum;
    value != 0 && !saturated && value <= maximum
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == value % 0x4_0000_0000,
))]
#[inline]
pub(super) fn time(value: u64) -> u64 {
    #[cfg(verus_only)]
    proof! { assert((value & 0x3_ffff_ffffu64) == value % 0x4_0000_0000u64) by (bit_vector); }
    value & 0x3_ffff_ffff
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == packed / 0x4_0000_0000,
))]
#[inline]
pub(super) fn level(packed: u64) -> u64 {
    #[cfg(verus_only)]
    proof! { assert((packed >> 34u64) == packed / 0x4_0000_0000u64) by (bit_vector); }
    packed >> 34
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret % 0x4_0000_0000 == stamp % 0x4_0000_0000,
        ret / 0x4_0000_0000 == depth % 0x4000_0000,
))]
#[inline]
pub(super) fn pack(depth: u32, stamp: u64) -> u64 {
    let low = time(stamp);
    #[cfg(verus_only)]
    proof! {
        assert((((depth as u64) << 34u64) | low) % 0x4_0000_0000u64 == low
            && (((depth as u64) << 34u64) | low) / 0x4_0000_0000u64 == (depth % 0x4000_0000u32) as u64)
            by (bit_vector) requires low < 0x4_0000_0000u64;
    }
    u64::from(depth) << 34 | low
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> date >= stamp % 0x4_0000_0000,
        ret is Some ==> ret->Some_0 == date - stamp % 0x4_0000_0000,
))]
#[inline]
pub(super) fn offset(stamp: u64, date: u64) -> Option<u64> {
    date.checked_sub(time(stamp))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (delta >= 0x8000_0000),
))]
#[inline]
pub(super) fn indirect(delta: u64) -> bool {
    delta >= u64::from(HIGH)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> remaining / 8 <= total,
        ret is Some && total < 0x8000_0000 ==> ret->Some_0 == 0x8000_0000 + total - remaining / 8,
))]
#[inline]
pub(super) fn pointer(total: usize, remaining: usize) -> Option<u32> {
    let index = total.checked_sub(remaining / 8)?;
    #[cfg_attr(verus_only, verifier::truncate)]
    let word = index as u32;
    #[cfg(verus_only)]
    proof! {
        if total < 0x8000_0000 {
            assert((word | 0x8000_0000u32) == add(word, 0x8000_0000u32)) by (bit_vector)
                requires word < 0x8000_0000u32;
        }
    }
    Some(word | HIGH)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> word >= 0x8000_0000,
        ret is Some ==> ret->Some_0 == word - 0x8000_0000,
))]
#[inline]
pub(super) fn index(word: u32) -> Option<usize> {
    #[cfg(verus_only)]
    proof! {
        assert((word & !0x8000_0000u32) == word % 0x8000_0000u32) by (bit_vector);
        if word >= HIGH { assert(word % 0x8000_0000 == word - 0x8000_0000); }
    }
    (word >= HIGH).then_some((word & !HIGH) as usize)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (word >= 0x8000_0000 && 8 * (word - 0x8000_0000 + 1) > bytes),
))]
#[inline]
pub(super) fn missing(word: u32, bytes: usize) -> bool {
    match index(word) {
        Some(i) => i >= bytes / 8,
        None => false,
    }
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn sum(stamp: u64, delta: u64) -> Option<u64> {
        if stamp + delta <= u64::MAX { Some((stamp + delta) as u64) } else { None }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires word >= 0x8000_0000 ==> read.requires((((word - 0x8000_0000) as usize),)),
    ensures word < 0x8000_0000 ==> ret == sum(stamp, word as u64),
        word >= 0x8000_0000 ==> exists|v: Option<u64>|
            #[trigger] read.ensures((((word - 0x8000_0000) as usize),), v) &&
            ret == match v { Some(d) => sum(stamp, d), None => None },
))]
#[inline]
pub(super) fn corrected(stamp: u64, word: u32, read: impl FnOnce(usize) -> Option<u64>) -> Option<u64> {
    let delta = match index(word) {
        Some(i) => read(i)?,
        None => u64::from(word),
    };
    stamp.checked_add(delta)
}
