//! Relocate dirty bits without iterating over individual entries.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn at(words: Seq<u64>, i: int) -> u64 {
        if 0 <= i < words.len() { words[i] } else { 0u64 }
    }

    pub(super) open spec fn bit(words: Seq<u64>, i: int) -> bool {
        at(words, i / 64) & (1u64 << ((i % 64) as u64)) != 0
    }

    proof fn mapped(word: u64, s: u64, d: u64, n: u64, i: u64)
        requires s < 64, d < 64, 0 < n <= 64, s + n <= 64, d + n <= 64, i < 64,
        ensures ({
            let mask = ((word >> s) & (u64::MAX >> ((64 - n) as u64))) << d;
            mask & (1u64 << i) != 0 <==> d <= i < d + n && word & (1u64 << ((s + i - d) as u64)) != 0
        }),
    {
        assert({
            let mask = ((word >> s) & (u64::MAX >> ((64u64 - n) as u64))) << d;
            mask & (1u64 << i) != 0 <==> d <= i && i < d + n && word & (1u64 << ((s + i - d) as u64)) != 0
        }) by (bit_vector) requires s < 64u64, d < 64u64, 0u64 < n, n <= 64u64,
            s + n <= 64u64, d + n <= 64u64, i < 64u64;
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires len > 0,
    ensures ({
        let (n, bits) = ret;
        &&& 0 < n <= len
        &&& src % 64 + n <= 64 && dst % 64 + n <= 64
        &&& n == len || src % 64 + n == 64 || dst % 64 + n == 64
        &&& bits == ((word >> (src % 64)) & (u64::MAX >> ((64 - n) as usize)))
    }),
))]
#[inline]
fn chunk(word: u64, src: usize, dst: usize, len: usize) -> (usize, u64) {
    let n = len.min(64 - src % 64).min(64 - dst % 64);
    let bits = (word >> (src % 64)) & (u64::MAX >> (64 - n));
    (n, bits)
}

#[cfg_attr(verus_only, verus_spec(
    requires old(words)@.len() <= dst / 64 + 1,
    ensures payload == 0 ==> final(words)@ == old(words)@,
        payload != 0 ==> final(words)@.len() == dst / 64 + 1,
        forall|i: int| i >= 0 ==> #[trigger] bit(final(words)@, i) ==
            (bit(old(words)@, i) || i / 64 == dst / 64 &&
                (payload << (dst % 64)) & (1u64 << ((i % 64) as u64)) != 0),
))]
#[inline]
fn merge(words: &mut Vec<u64>, dst: usize, payload: u64) {
    if payload != 0 {
        words.resize(dst / 64 + 1, 0);
        if let Some(last) = words.last_mut() {
            *last |= payload << (dst % 64);
        }
    }
    #[cfg(verus_only)]
    proof! {
        let bits = payload << (dst % 64);
        let offset = (dst % 64) as u64;
        assert(0u64 << offset == 0) by (bit_vector);
        assert forall|i: int| i >= 0 implies #[trigger] at(words@, i) ==
            if i == dst / 64 { at(old(words)@, i) | bits } else { at(old(words)@, i) } by {
            let prior = at(old(words)@, i);
            assert(prior | 0u64 == prior && 0u64 | bits == bits) by (bit_vector);
        }
        assert forall|i: int| i >= 0 implies #[trigger] bit(words@, i) ==
            (bit(old(words)@, i) || i / 64 == dst / 64 && bits & (1u64 << ((i % 64) as u64)) != 0) by {
            let prior = at(old(words)@, i / 64);
            let shift = (i % 64) as u64;
            assert(((prior | bits) & (1u64 << shift) != 0) ==
                (prior & (1u64 << shift) != 0 || bits & (1u64 << shift) != 0)) by (bit_vector);
        }
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires old(words)@.len() <= dst / 64 + 1,
        src + len <= usize::MAX, dst + len <= usize::MAX,
    ensures old(words)@.len() <= final(words)@.len() <= (dst + len) / 64 + 1,
        forall|i: int| i >= 0 ==> #[trigger] bit(final(words)@, i) ==
            (bit(old(words)@, i) || dst <= i < dst + len && bit(input@, src + i - dst)),
))]
#[inline]
pub(super) fn copy(input: &[u64], words: &mut Vec<u64>, src: usize, dst: usize, len: usize) {
    let (mut from, mut to, mut left) = (src, dst, len);
    #[cfg_attr(verus_only, verus_spec(
        invariant
            src <= from, dst <= to, from + left == src + len, to + left == dst + len,
            src + len <= usize::MAX, dst + len <= usize::MAX,
            old(words)@.len() <= words@.len() <= to / 64 + 1,
            forall|i: int| i >= 0 ==> #[trigger] bit(words@, i) ==
                (bit(old(words)@, i) || dst <= i < to && bit(input@, src + i - dst)),
        decreases left,
    ))]
    while left > 0 {
        let Some(&word) = input.get(from / 64) else {
            #[cfg(verus_only)]
            proof! {
                assert forall|i: int| to <= i < dst + len implies !#[trigger] bit(input@, src + i - dst) by {
                    let shift = ((src + i - dst) % 64) as u64;
                    assert(0u64 & (1u64 << shift) == 0) by (bit_vector);
                }
            }
            return;
        };
        let (n, bits) = chunk(word, from, to, left);
        merge(words, to, bits);
        #[cfg(verus_only)]
        proof! {
            assert forall|i: int| i >= 0 implies #[trigger] bit(words@, i) ==
                (bit(old(words)@, i) || dst <= i < to + n && bit(input@, src + i - dst)) by {
                let shift = (i % 64) as u64;
                if i / 64 == to / 64 {
                    mapped(word, (from % 64) as u64, (to % 64) as u64, n as u64, shift);
                    if to <= i < to + n {
                        assert((src + i - dst) / 64 == from / 64);
                        assert((src + i - dst) % 64 == from % 64 + i % 64 - to % 64);
                    }
                }
            }
        }
        from += n;
        to += n;
        left -= n;
    }
}
