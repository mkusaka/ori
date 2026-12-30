//! Validate only the part after the last shared directory separator.
use super::validate::{self, Failure};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn first(s: Seq<u8>, hit: Option<usize>) -> bool {
        let n = if hit is Some { hit->Some_0 as int } else { s.len() as int };
        &&& hit is Some ==> n < s.len() && (s[n] == 0 || s[n] == 47)
        &&& forall|j: int| 0 <= j < n ==> #[trigger] s[j] != 0 && s[j] != 47
    }

    // p is the absolute component start; n counts ordinary bytes since p.
    pub(super) open spec fn walk(s: Seq<u8>, p: int, d: int, n: int) -> Result<(usize, usize), Failure>
        decreases s.len(),
    {
        if s.len() == 0 { Ok((p as usize, d as usize)) }
        else if s[0] == 0 || (s[0] == 47 && n == 0) { Err(Failure::Invalid) }
        else if s[0] != 47 { walk(s.skip(1), p, d, n + 1) }
        else if d >= 128 { Err(Failure::Depth) }
        else { walk(s.skip(1), p + n + 1, d + 1, 0) }
    }

    proof fn skip(s: Seq<u8>, p: int, d: int, n: int)
        requires 0 <= n <= s.len(),
            forall|j: int| 0 <= j < n ==> #[trigger] s[j] != 0 && s[j] != 47,
        ensures walk(s, p, d, 0) == walk(s.skip(n), p, d, n),
        decreases n,
    {
        if n > 0 {
            skip(s, p, d, n - 1);
            let tail = s.skip(n - 1);
            assert(tail[0] == s[n - 1]);
            assert(tail.skip(1) =~= s.skip(n));
            reveal_with_fuel(walk, 2);
        } else { assert(s.skip(0) =~= s); }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires prefix + tail@.len() <= usize::MAX, depth <= 128,
        forall|s: &[u8]| find.requires((s,)),
        forall|s: &[u8], hit: Option<usize>| #[trigger] find.ensures((s,), hit) ==> first(s@, hit),
    ensures ret == walk(tail@, prefix as int, depth as int, 0),
))]
#[inline]
pub(super) fn scan(
    tail: &[u8],
    prefix: usize,
    depth: usize,
    find: impl Fn(&[u8]) -> Option<usize>,
) -> Result<(usize, usize), Failure> {
    let mut suffix = tail;
    let mut start = prefix;
    let mut level = depth;
    #[cfg_attr(verus_only, verus_spec(
        invariant start + suffix@.len() == prefix + tail@.len() <= usize::MAX, level <= 128,
            forall|s: &[u8]| find.requires((s,)),
            forall|s: &[u8], hit: Option<usize>| #[trigger] find.ensures((s,), hit) ==> first(s@, hit),
            walk(suffix@, start as int, level as int, 0) == walk(tail@, prefix as int, depth as int, 0),
        decreases suffix@.len(),
    ))]
    loop {
        let Some(n) = find(suffix) else {
            #[cfg(verus_only)]
            proof! { skip(suffix@, start as int, level as int, suffix@.len() as int); }
            return Ok((start, level));
        };
        #[cfg(verus_only)]
        proof! {
            skip(suffix@, start as int, level as int, n as int);
            assert(suffix@.skip(n as int)[0] == suffix@[n as int]);
            assert(suffix@.skip(n as int).skip(1) =~= suffix@.skip(n + 1));
            reveal_with_fuel(walk, 2);
        }
        let byte = *suffix.get(n).ok_or(Failure::Invalid)?;
        start = validate::separator(start, start + n, byte, level)?;
        level += 1;
        suffix = suffix.get(n + 1..).ok_or(Failure::Invalid)?;
    }
}
