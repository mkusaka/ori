//! Canonical EWAH length and marker boundaries for split and monitor bitmaps.
use super::marker;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn trimmed(input: Seq<u64>, words: Seq<u64>) -> bool {
        &&& words.len() <= input.len()
        &&& words == input.take(words.len() as int)
        &&& words.len() > 0 ==> words.last() != 0
        &&& forall|i: int| words.len() <= i < input.len() ==> #[trigger] input[i] == 0
    }

    pub(super) open spec fn high(word: u64, n: int) -> bool {
        &&& 1 <= n <= 64
        &&& (word >> ((n - 1) as usize)) & 1 != 0
        &&& n == 64 || word >> (n as usize) == 0
    }

    pub(super) open spec fn bits(words: Seq<u64>) -> int {
        if words.len() == 0 { 0 }
        else { words.len() * 64 - vstd::std_specs::bits::u64_leading_zeros(words.last()) }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures trimmed(input@, ret@),
))]
#[inline]
pub(super) fn trim(input: &[u64]) -> &[u64] {
    let mut n = input.len();
    #[cfg_attr(verus_only, verus_spec(
        invariant n <= input.len(),
            forall|i: int| n <= i < input.len() ==> #[trigger] input@[i] == 0,
        decreases n,
    ))]
    while n > 0 && input[n - 1] == 0 {
        n -= 1;
    }
    &input[..n]
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires words.len() == 0 || words@.last() != 0,
    ensures ret is Some <==> bits(words@) <= u32::MAX,
        ret is Some ==> ret->Some_0 == bits(words@),
        ret is Some ==> if words.len() == 0 { ret->Some_0 == 0 }
        else { high(words@.last(), ret->Some_0 - (words.len() - 1) * 64) },
))]
#[inline]
pub(super) fn length(words: &[u64]) -> Option<u32> {
    let Some(&last) = words.last() else { return Some(0) };
    if words.len() > marker::capacity(u32::MAX as usize) {
        return None;
    }
    let zeros = last.leading_zeros();
    #[cfg(verus_only)]
    proof! { assert(high(last, 64 - zeros)); }
    u32::try_from(words.len() as u64 * 64 - zeros as u64).ok()
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn literal(w: u64) -> bool { w != 0 && w != u64::MAX }

    pub(super) open spec fn group(input: Seq<u64>, control: u64, literals: Seq<u64>, tail: Seq<u64>) -> bool {
        let run = ((control >> 1) & 0xffff_ffff) as int;
        let fill = if control & 1 == 0 { 0u64 } else { u64::MAX };
        &&& run == 0 ==> fill == 0
        &&& run <= input.len()
        &&& forall|i: int| 0 <= i < run ==> #[trigger] input[i] == fill
        &&& run < input.len() && run > 0 ==> input[run] != fill
        &&& control >> 33 == literals.len()
        &&& input.skip(run) == literals + tail
        &&& forall|i: int| 0 <= i < literals.len() ==> literal(#[trigger] literals[i])
        &&& tail.len() > 0 ==> !literal(tail[0])
        &&& input.len() > 0 ==> tail.len() < input.len()
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires words.len() <= (u32::MAX + 63) / 64,
    ensures ret is Some, ({
        let (control, literals, tail) = ret->Some_0;
        group(words@, control, literals@, tail@)
    }),
))]
#[inline]
pub(super) fn next(words: &[u64]) -> Option<(u64, &[u64], &[u64])> {
    let Some(&fill) = words.first() else {
        #[cfg(verus_only)]
        proof! { assert(words@.skip(0) =~= words@ + words@); }
        return Some((marker::pack(0, 0, false), words, words));
    };
    let mut run = 0;
    if fill == 0 || fill == u64::MAX {
        run = 1;
        #[cfg_attr(verus_only, verus_spec(
            invariant run <= words.len(), forall|i: int| 0 <= i < run ==> #[trigger] words@[i] == fill,
            decreases words.len() - run,
        ))]
        while run < words.len() && words[run] == fill {
            run += 1;
        }
    }
    let rest = words.get(run..)?;
    let mut n = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant n <= rest.len(), forall|i: int| 0 <= i < n ==> literal(#[trigger] rest@[i]),
        decreases rest.len() - n,
    ))]
    while n < rest.len() && rest[n] != 0 && rest[n] != u64::MAX {
        n += 1;
    }
    let control = marker::pack(run, n, fill == u64::MAX);
    let (literals, tail) = rest.split_at_checked(n)?;
    #[cfg(verus_only)]
    proof! { assert(rest@ =~= literals@ + tail@); }
    Some((control, literals, tail))
}
