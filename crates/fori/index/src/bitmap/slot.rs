//! Split-index bit positions refer to the original base, including deleted slots.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(crate) open spec fn present(words: Seq<u64>, pos: usize) -> bool {
        pos / 64 < words.len() && words[pos as int / 64] & (1u64 << (pos % 64)) != 0
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == present(words@, pos),
))]
#[inline]
pub(crate) fn set(words: &[u64], pos: usize) -> bool {
    matches!(words.get(pos / 64), Some(&word) if word & (1u64 << (pos % 64)) != 0)
}

// Callers visit positions in ascending order, so resize never drops a word.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires old(words)@.len() <= pos / 64 + 1,
    ensures ret is Some, final(words)@.len() == pos / 64 + 1,
        forall|i: int| 0 <= i < pos / 64 ==> #[trigger] final(words)@[i] ==
            if i < old(words)@.len() { old(words)@[i] } else { 0u64 },
        final(words)@.last() == ((if pos / 64 < old(words)@.len() { old(words)@.last() } else { 0u64 }) |
            (1u64 << (pos % 64))),
))]
#[inline]
pub(crate) fn mark(words: &mut Vec<u64>, pos: usize) -> Option<()> {
    words.resize(pos / 64 + 1, 0);
    *words.last_mut()? |= 1u64 << (pos % 64);
    Some(())
}

#[cfg_attr(verus_only, verus_verify)]
pub(crate) enum Action {
    Keep,
    Delete,
    Replace,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let drop = present(deleted@, pos);
        let change = present(replaced@, pos);
        &&& ret is None <==> drop && change
        &&& ret == Some(Action::Keep) <==> !drop && !change
        &&& ret == Some(Action::Delete) <==> drop && !change
        &&& ret == Some(Action::Replace) <==> !drop && change
    }),
))]
#[inline]
pub(crate) fn action(deleted: &[u64], replaced: &[u64], pos: usize) -> Option<Action> {
    match (set(deleted, pos), set(replaced, pos)) {
        (true, true) => None,
        (true, false) => Some(Action::Delete),
        (false, true) => Some(Action::Replace),
        (false, false) => Some(Action::Keep),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> update@.len() == 0,
        ret is Some ==> (ret->Some_0)@ == base@,
))]
#[inline]
pub(crate) fn inherited<'a>(base: &'a [u8], update: &[u8]) -> Option<&'a [u8]> {
    update.is_empty().then_some(base)
}
