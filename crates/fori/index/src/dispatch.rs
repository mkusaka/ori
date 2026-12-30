//! Retain recognized extensions in wire order, including duplicates.
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Extension {
    pub(super) tag: [u8; 4],
    pub(super) payload: Range<usize>,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn same(a: [u8; 4], b: [u8; 4]) -> bool {
        a[0] == b[0] && a[1] == b[1] && a[2] == b[2] && a[3] == b[3]
    }

    pub(super) open spec fn known(tag: [u8; 4]) -> bool {
        ||| same(tag, [b'T', b'R', b'E', b'E'])
        ||| same(tag, [b'R', b'E', b'U', b'C'])
        ||| same(tag, [b'U', b'N', b'T', b'R'])
        ||| same(tag, [b'F', b'S', b'M', b'N'])
        ||| same(tag, [b'E', b'O', b'I', b'E'])
        ||| same(tag, [b'I', b'E', b'O', b'T'])
        ||| same(tag, [b'l', b'i', b'n', b'k'])
        ||| same(tag, [b's', b'd', b'i', b'r'])
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == (known(tag) || 65 <= tag[0] <= 90),
        known(tag) ==> final(rows)@ == old(rows)@.push(Extension { tag, payload }),
        !known(tag) ==> final(rows)@ == old(rows)@,
))]
#[inline]
pub(super) fn record(rows: &mut Vec<Extension>, tag: [u8; 4], payload: Range<usize>) -> bool {
    match tag {
        [b'T', b'R', b'E', b'E']
        | [b'R', b'E', b'U', b'C']
        | [b'U', b'N', b'T', b'R']
        | [b'F', b'S', b'M', b'N']
        | [b'E', b'O', b'I', b'E']
        | [b'I', b'E', b'O', b'T']
        | [b'l', b'i', b'n', b'k']
        | [b's', b'd', b'i', b'r'] => rows.push(Extension { tag, payload }),
        [b'A'..=b'Z', _, _, _] => (),
        _ => return false,
    }
    true
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is None <==> forall|i: int| 0 <= i < rows@.len() ==> !same(#[trigger] rows@[i].tag, *tag),
        ret is Some ==> exists|i: int| 0 <= i < rows@.len() && same(#[trigger] rows@[i].tag, *tag) &&
            *ret->Some_0 == rows@[i] && forall|j: int| 0 <= j < i ==> !same(#[trigger] rows@[j].tag, *tag),
))]
#[inline]
pub(super) fn first<'a>(rows: &'a [Extension], tag: &[u8; 4]) -> Option<&'a Extension> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= rows@.len(),
            forall|j: int| 0 <= j < i ==> !same(#[trigger] rows@[j].tag, *tag),
        decreases rows@.len() - i,
    ))]
    while i < rows.len() {
        let row = &rows[i];
        if (row.tag[0] == tag[0]) & (row.tag[1] == tag[1]) & (row.tag[2] == tag[2]) & (row.tag[3] == tag[3]) {
            return Some(row);
        }
        i += 1;
    }
    None
}
