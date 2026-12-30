//! F35: index extension dispatch and first-match lookup.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
use dispatch::{Extension, first, record};
use vstd::prelude::*;

verus! {
// Duplicates address the first payload, even when that payload is empty.
fn duplicate(data: &[u8], tag: [u8; 4], len: usize)
    requires dispatch::known(tag), len <= data@.len() <= usize::MAX,
{
    let mut rows = Vec::new();
    let mut rest = data;
    let Some(a) = extension::payload(&mut rest, data.len(), len) else { assert(false); return };
    let remaining = rest.len();
    let Some(b) = extension::payload(&mut rest, data.len(), remaining) else { assert(false); return };
    let ok = record(&mut rows, tag, a);
    assert(ok);
    let ok = record(&mut rows, tag, b);
    assert(ok);
    assert(rows@.len() == 2);
    assert(rows@[0].payload.end == rows@[1].payload.start == len);
    assert(rows@[1].payload.end == data@.len());
    let slice = rows.as_slice();
    let result = first(slice, &tag);
    assert(dispatch::same(slice@[0].tag, tag));
    assert(result is Some);
    assert((result->Some_0).payload.start == 0 && (result->Some_0).payload.end == len);
}

// An optional extension cannot provide a missing split or sparse marker.
fn optional(mut rows: Vec<Extension>, tag: [u8; 4])
    requires 65 <= tag[0] <= 90, !dispatch::known(tag),
{
    let ghost before = rows@;
    let ok = record(&mut rows, tag, 0..0);
    assert(ok && rows@ == before);
}

fn mandatory(tag: [u8; 4])
    requires tag[0] < 65 || tag[0] > 90,
{
    let mut rows = Vec::new();
    let ok = record(&mut rows, tag, 0..0);
    assert(ok <==> dispatch::same(tag, [b'l', b'i', b'n', b'k']) || dispatch::same(tag, [b's', b'd', b'i', b'r']));
    assert(ok <==> rows@.len() == 1);
}

fn absent(rows: &[Extension], tag: [u8; 4])
    requires forall|i: int| 0 <= i < rows@.len() ==> dispatch::known(#[trigger] rows@[i].tag),
        !dispatch::known(tag),
{
    let result = first(rows, &tag);
    assert(result is None);
}
}
