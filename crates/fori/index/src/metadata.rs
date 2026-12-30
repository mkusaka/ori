//! Resolve the first matching index extensions before interpreting monitor bits.
use super::{dispatch, dispatch::Extension, extension, extension::Failure};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn first(rows: Seq<Extension>, tag: [u8; 4], i: int) -> bool {
        &&& 0 <= i < rows.len()
        &&& dispatch::same(rows[i].tag, tag)
        &&& forall|j: int| 0 <= j < i ==> !dispatch::same(#[trigger] rows[j].tag, tag)
    }

    pub(super) open spec fn payload(bytes: Seq<u8>, rows: Seq<Extension>, tag: [u8; 4]) -> Option<Seq<u8>> {
        let i = choose|i: int| first(rows, tag, i);
        if first(rows, tag, i) {
            let range = rows[i].payload;
            if range.start <= range.end <= bytes.len() {
                Some(bytes.subrange(range.start as int, range.end as int))
            } else { None }
        } else { None }
    }

    pub(super) open spec fn view(value: Option<&[u8]>) -> Option<Seq<u8>> {
        match value { Some(s) => Some(s@), None => None }
    }

    pub(super) proof fn unique(rows: Seq<Extension>, tag: [u8; 4], i: int)
        requires first(rows, tag, i),
        ensures i == choose|j: int| first(rows, tag, j),
    {
        let j = choose|j: int| first(rows, tag, j);
        assert(first(rows, tag, j));
        if i < j { assert(dispatch::same(rows[i].tag, tag)); }
        if j < i { assert(dispatch::same(rows[j].tag, tag)); }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures view(ret) == payload(bytes@, rows@, *tag),
))]
#[inline]
pub(super) fn get<'a>(bytes: &'a [u8], rows: &[Extension], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let ext = dispatch::first(rows, tag)?;
    #[cfg(verus_only)]
    proof! {
        let i = choose|i: int| 0 <= i < rows@.len() && dispatch::same(#[trigger] rows@[i].tag, *tag) &&
            *ext == rows@[i] && forall|j: int| 0 <= j < i ==> !dispatch::same(#[trigger] rows@[j].tag, *tag);
        unique(rows@, *tag, i);
    }
    bytes.get(ext.payload.start..ext.payload.end)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let link = payload(bytes@, rows@, [b'l', b'i', b'n', b'k']);
        let marker = payload(bytes@, rows@, [b's', b'd', b'i', b'r']);
        let monitor = payload(bytes@, rows@, [b'F', b'S', b'M', b'N']);
        if (unnamed && link is None) || (sparse && marker is None) {
            ret == Err(Failure::Invalid)
        } else if marker is Some && marker->Some_0.len() != 0 {
            ret == Err(Failure::SparsePayload)
        } else if link is Some {
            if link->Some_0.len() < width { ret == Err(Failure::Invalid) } else { ret == Ok(None) }
        } else {
            ret is Ok && view(ret->Ok_0) == monitor
        }
    }),
))]
#[inline]
pub(super) fn monitor<'a>(
    bytes: &'a [u8],
    rows: &[Extension],
    unnamed: bool,
    sparse: bool,
    width: usize,
) -> Result<Option<&'a [u8]>, Failure> {
    // Explicit wire bytes let Verus check each tag against its ASCII spelling.
    let link = get(bytes, rows, &[0x6c, 0x69, 0x6e, 0x6b]);
    let marker = get(bytes, rows, &[0x73, 0x64, 0x69, 0x72]);
    if extension::admit(unnamed, sparse, link, marker, width)? {
        Ok(get(bytes, rows, &[0x46, 0x53, 0x4d, 0x4e]))
    } else {
        Ok(None)
    }
}
