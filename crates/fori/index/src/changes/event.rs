//! Bound monitor work before using an inherited clean bit.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (exact + below <= *old(remaining)),
        ret ==> *final(remaining) + exact + below == *old(remaining) && final(words)@ == old(words)@,
        !ret ==> *final(remaining) == *old(remaining) && all_dirty(final(words)@, count),
))]
#[inline]
pub(crate) fn charge(words: &mut Vec<u64>, count: usize, remaining: &mut usize, exact: usize, below: usize) -> bool {
    if exact <= *remaining && below <= *remaining - exact {
        *remaining -= exact + below;
        return true;
    }
    // Never return partially invalidated evidence on exhaustion.
    *words = baseline(count);
    false
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> (len == name@.len() || len < name@.len() && name@[len as int] == 47),
        ret is Some ==> (ret->Some_0)@ == name@.take(len as int),
))]
#[inline]
pub(super) fn prefix(name: &[u8], len: usize) -> Option<&[u8]> {
    let (head, tail) = name.split_at_checked(len)?;
    matches!(tail.first(), None | Some(b'/')).then_some(head)
}

#[cfg(verus_only)]
verus! {
    pub(crate) open spec fn all_dirty(words: Seq<u64>, count: usize) -> bool {
        &&& words.len() == (count + 63) / 64
        &&& forall|i: int| 0 <= i < words.len() ==> #[trigger] words[i] ==
            if i * 64 + 64 <= count { u64::MAX } else { u64::MAX >> ((64 - count % 64) as usize) }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures all_dirty(ret@, count),
))]
#[inline]
pub(crate) fn baseline(count: usize) -> Vec<u64> {
    let mut words = vec![u64::MAX; crate::bitmap::marker::capacity(count)];
    if count.is_multiple_of(64) {
        return words;
    }
    if let Some(last) = words.last_mut() {
        *last >>= 64 - count % 64;
    }
    words
}
