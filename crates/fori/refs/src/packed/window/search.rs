//! Byte ranges for an ordered sequence of packed reference records.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const WINDOW: usize = 8192;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret <= pos, pos - ret < WINDOW, (ret as int) % (WINDOW as int) == 0,
))]
#[inline]
pub(super) fn page_start(pos: u64) -> u64 {
    let at = pos / WINDOW as u64 * WINDOW as u64;
    #[cfg(verus_only)]
    proof! {
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(pos as int, WINDOW as int);
    }
    at
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn bracket<S, E, P: Fn(&mut S, u64, u64) -> Result<(bool, u64), E>>(
        probe: P, end: u64, answer: u64,
    ) -> bool {
        &&& forall|s: &mut S, lo: u64, mid: u64| lo <= answer && lo <= mid < end ==>
            #[trigger] probe.requires((s, lo, mid))
        &&& forall|s: &mut S, lo: u64, mid: u64, before: bool, at: u64|
            lo <= answer && lo <= mid < end && #[trigger] probe.ensures((s, lo, mid), Ok((before, at))) ==>
            (if before { mid < at <= answer } else { answer <= at <= mid })
    }
}

// A probe returns the next record boundary if the key sorts later, or the start of this record otherwise.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= answer@ <= end, bracket(probe, end, answer@),
    ensures ret is Ok ==> ret == Ok(Some(answer@)),
))]
#[inline]
pub(super) fn search<S, E>(
    start: u64,
    end: u64,
    state: &mut S,
    probe: impl Fn(&mut S, u64, u64) -> Result<(bool, u64), E>,
    #[cfg(verus_only)] answer: Ghost<u64>,
) -> Result<Option<u64>, E> {
    let (mut lo, mut hi) = (start, end);
    #[cfg_attr(verus_only, verus_spec(
        invariant lo <= answer@ <= hi <= end, bracket(probe, end, answer@),
        decreases hi - lo,
    ))]
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (before, at) = probe(state, lo, mid)?;
        if before {
            lo = at;
            // An inconsistent search interval isn't proof of absence.
            if lo > hi {
                return Ok(None);
            }
        } else {
            hi = at;
        }
    }
    Ok(Some(lo))
}
