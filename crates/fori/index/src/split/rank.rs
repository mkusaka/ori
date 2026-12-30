//! Replacements occupy the prefix of the split index, before named additions.
#[cfg(verus_only)]
use vstd::{bits::nat_count_ones, prelude::*};

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn total(words: Seq<u64>) -> nat
        decreases words.len(),
    {
        if words.len() == 0 { 0 }
        else { total(words.drop_last()) + nat_count_ones(words.last() as nat) }
    }

    pub(super) proof fn weight(word: u64)
        ensures word.count_ones() == nat_count_ones(word as nat), word.count_ones() <= 64,
    {
        vstd::arithmetic::power2::lemma2_to64();
        vstd::bits::lemma_nat_count_ones_bound(word as nat, 64);
    }

    pub(super) proof fn prefix(words: Seq<u64>, n: int)
        requires 0 <= n <= words.len(),
        ensures total(words.take(n)) <= total(words) <= words.len() * 64,
        decreases words.len(),
    {
        if words.len() != 0 {
            weight(words.last());
            if n < words.len() {
                prefix(words.drop_last(), n);
                assert(words.take(n) =~= words.drop_last().take(n));
            } else {
                prefix(words.drop_last(), n - 1);
                assert(words.take(n) =~= words);
            }
        } else {
            assert(words.take(n) =~= words);
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires total(words@) <= usize::MAX,
    ensures ret == total(words@),
))]
#[inline]
pub(super) fn count(words: &[u64]) -> usize {
    let mut n = 0;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= words@.len(),
            total(words@) <= usize::MAX,
            n == total(words@.take(i as int)),
        decreases words@.len() - i,
    ))]
    while i < words.len() {
        #[cfg(verus_only)]
        proof! {
            let next = words@.take(i + 1);
            weight(words@[i as int]);
            prefix(words@, i + 1);
            assert(next.drop_last() =~= words@.take(i as int));
            assert(next.last() == words@[i as int]);
        }
        n += words[i].count_ones() as usize;
        i += 1;
    }
    #[cfg(verus_only)]
    proof! { assert(words@.take(i as int) =~= words@); }
    n
}
