//! Decode the first ordinal of every nonempty IEOT block.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn be(s: Seq<u8>, i: int) -> int {
        s[i] * 0x1000000 + s[i+1] * 0x10000 + s[i+2] * 0x100 + s[i+3]
    }

    #[verifier::prophetic]
    pub(super) open spec fn parse<F: Fn(usize, usize) -> bool>(s: Seq<u8>, entries: usize,
        matches: F, pos: usize, starts: Seq<usize>) -> Option<Seq<usize>>
        decreases s.len(),
    {
        if s.len() == 0 {
            if pos == entries { Some(starts) } else { None }
        } else if s.len() < 8 || be(s, 4) == 0 || pos + be(s, 4) > entries ||
            !matches.ensures((pos, be(s, 0) as usize), true) {
            None
        } else {
            parse(s.skip(8), entries, matches, (pos + be(s, 4)) as usize, starts.push(pos))
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn table<F: Fn(usize, usize) -> bool>(s: Seq<u8>, entries: usize,
        matches: F) -> Option<Seq<usize>> {
        if s.len() <= 4 || be(s, 0) != 1 || (s.len() - 4) % 8 != 0 { None }
        else { parse(s.skip(4), entries, matches, 0, Seq::empty()) }
    }

    pub(super) open spec fn ordered(starts: Seq<usize>, pos: usize) -> bool {
        forall|i: int| 0 <= i < starts.len() ==> {
            let p = #[trigger] starts[i];
            &&& p < pos
            &&& if i == 0 { p == 0 } else { starts[i-1] < p }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires s@.len() >= 4,
    ensures ret == be(s@, 0),
))]
#[inline]
fn word(s: &[u8]) -> usize {
    ((s[0] as u32) * 0x1000000 + (s[1] as u32) * 0x10000 + (s[2] as u32) * 0x100 + s[3] as u32) as usize
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: usize, off: usize| i < entries ==> #[trigger] matches.requires((i, off)),
        forall|i: usize, off: usize| #[trigger] matches.ensures((i, off), false) ==> !matches.ensures((i, off), true),
    ensures match ret {
        None => table(input@, entries, matches) is None,
        Some(starts) => table(input@, entries, matches) == Some(starts@) &&
            ordered(starts@, entries) && 0 < starts@.len() && 4 + 8 * starts@.len() == input@.len(),
    },
))]
#[inline]
pub(super) fn read(input: &[u8], entries: usize, matches: impl Fn(usize, usize) -> bool) -> Option<Vec<usize>> {
    let (version, mut data) = input.split_at_checked(4)?;
    if word(version) != 1 || data.is_empty() || !data.len().is_multiple_of(8) {
        return None;
    }
    let mut starts = Vec::new();
    let mut pos = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            forall|i: usize, off: usize| i < entries ==> #[trigger] matches.requires((i, off)),
            forall|i: usize, off: usize| #[trigger] matches.ensures((i, off), false) ==> !matches.ensures((i, off), true),
            table(input@, entries, matches) == parse(data@, entries, matches, pos, starts@),
            ordered(starts@, pos), starts@.len() == 0 ==> pos == 0,
            pos <= entries, input@.len() > 4, data@.len() % 8 == 0,
            4 + 8 * starts@.len() + data@.len() == input@.len(),
        decreases data@.len(),
    ))]
    while data.len() >= 8 {
        let (record, rest) = data.split_at_checked(8)?;
        let offset = word(record);
        let count = word(&record[4..]);
        if count == 0 || count > entries - pos || !matches(pos, offset) {
            return None;
        }
        let next = pos + count;
        #[cfg(verus_only)]
        proof! {
            let after = starts@.push(pos);
            assert forall|i: int| 0 <= i < after.len() implies
                #[trigger] after[i] < next && (if i == 0 { after[i] == 0 } else { after[i-1] < after[i] }) by {
                if i < starts@.len() { assert(after[i] == starts@[i]); }
                if i > 0 { assert(after[i-1] == starts@[i-1]); }
            }
        }
        starts.push(pos);
        pos = next;
        data = rest;
    }
    #[cfg(verus_only)]
    proof! { assert(data@.len() == 0); }
    if pos != entries {
        return None;
    }
    Some(starts)
}
