//! Resolve the length and skip an entire v2/v3 name field, including padding.
#[cfg(verus_only)]
use super::compressed::{first, unique, zero};
use super::{name, plain};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn end(header: usize, len: usize) -> int {
        len + 8 - (header + len) % 8
    }

    pub(super) open spec fn accepts(s: Seq<u8>, expected: usize, header: usize, len: usize) -> bool {
        &&& if expected == 4095 { len >= 4095 && first(s, Some(len)) } else { len == expected }
        &&& name::aligned(s, header, len, end(header, len))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires expected <= 4095, header + (*old(data))@.len() <= usize::MAX,
        expected == 4095 ==> find.requires(()),
        expected == 4095 ==> forall|n: Option<usize>| #[trigger] find.ensures((), n) ==> first((*old(data))@, n),
    ensures forall|len: usize| #[trigger] accepts((*old(data))@, expected, header, len) <==> ret == Some(len),
        ret is Some ==> (*final(data))@ == (*old(data))@.skip(end(header, ret->Some_0)),
        ret is None ==> *final(data) == *old(data),
))]
#[inline]
pub(super) fn read(
    data: &mut &[u8],
    expected: usize,
    header: usize,
    find: impl FnOnce() -> Option<usize>,
) -> Option<usize> {
    let input = *data;
    let resolved = plain::length(expected, find);
    #[cfg(verus_only)]
    proof! {
        if expected == 4095 {
            let found = choose|n: Option<usize>| #[trigger] find.ensures((), n) &&
                resolved == if n is Some && n->Some_0 >= 4095 { n } else { None };
            unique(input@, found);
            assert forall|len: usize| #[trigger] accepts(input@, expected, header, len) implies resolved == Some(len) by {
                unique(input@, Some(len));
                assert(zero(input@) == Some(len));
            }
            assert(resolved is Some ==> first(input@, resolved) && resolved->Some_0 >= 4095);
        }
    }
    let len = resolved?;
    *data = name::next(input, header, len)?;
    Some(len)
}
