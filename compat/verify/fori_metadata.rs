//! F81: post-parse extension selection and split monitor deferral.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/decode.rs"]
mod decode;
#[path = "../../crates/fori/index/src/bitmap/fsmn.rs"]
mod fsmn;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
mod monitor_admission;
use dispatch::Extension;
use extension::Failure;
use metadata::{first, payload, view};
use vstd::prelude::*;
verus! {
// Walk the serialized records independently of the retained range table.
spec fn find(s: Seq<u8>, key: [u8; 4]) -> Option<Seq<u8>>
    decreases s.len(),
{
    if s.len() < 8 || 8 + sections::length(s) > s.len() { None }
    else {
        let end = 8 + sections::length(s);
        if dispatch::same(sections::tag(s), key) { Some(s.subrange(8, end)) }
        else { find(s.skip(end), key) }
    }
}

spec fn absent(rows: Seq<Extension>, key: [u8; 4]) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> !dispatch::same(#[trigger] rows[i].tag, key)
}

proof fn none(image: Seq<u8>, rows: Seq<Extension>, key: [u8; 4])
    requires absent(rows, key),
    ensures payload(image, rows, key) is None,
{
    let i = choose|i: int| first(rows, key, i);
    assert(!first(rows, key, i));
}

proof fn retained(prefix: Seq<Extension>, result: Seq<Extension>, s: Seq<u8>, body: usize)
    requires sections::parse(s, body, prefix) == Ok(result),
    ensures prefix.len() <= result.len(),
        forall|j: int| 0 <= j < prefix.len() ==> #[trigger] result[j] == prefix[j],
    decreases s.len(),
{
    reveal_with_fuel(sections::parse, 2);
    if s.len() > 0 {
        let tag = sections::tag(s);
        let start = body - s.len() + 8;
        let row = Extension { tag, payload: start as usize..(start + sections::length(s)) as usize };
        let next = if dispatch::known(tag) { prefix.push(row) } else { prefix };
        retained(next, result, s.skip(8 + sections::length(s)), body);
        assert forall|j: int| 0 <= j < prefix.len() implies #[trigger] result[j] == prefix[j] by {
            assert(next[j] == prefix[j]);
        }
    }
}

proof fn resolve(image: Seq<u8>, body: usize, s: Seq<u8>, prefix: Seq<Extension>,
    result: Seq<Extension>, key: [u8; 4])
    requires s.len() <= body <= image.len(), s == image.subrange(body - s.len(), body as int),
        dispatch::known(key), absent(prefix, key), sections::parse(s, body, prefix) == Ok(result),
    ensures payload(image, result, key) == find(s, key),
    decreases s.len(),
{
    reveal_with_fuel(sections::parse, 2);
    reveal_with_fuel(find, 2);
    if s.len() == 0 {
        none(image, result, key);
        return;
    }
    let tag = sections::tag(s);
    let end = 8 + sections::length(s);
    let start = body - s.len() + 8;
    let row = Extension { tag, payload: start as usize..(start + sections::length(s)) as usize };
    let next = if dispatch::known(tag) { prefix.push(row) } else { prefix };
    let tail = s.skip(end);
    assert(sections::parse(tail, body, next) == Ok(result));
    if dispatch::same(tag, key) {
        assert(dispatch::known(tag));
        retained(next, result, tail, body);
        let i = prefix.len() as int;
        assert(result[i] == row);
        assert forall|j: int| 0 <= j < i implies !dispatch::same(#[trigger] result[j].tag, key) by {
            assert(result[j] == prefix[j]);
        }
        metadata::unique(result, key, i);
        assert(image.subrange(start, start + sections::length(s)) =~= s.subrange(8, end));
    } else {
        assert forall|j: int| 0 <= j < next.len() implies !dispatch::same(#[trigger] next[j].tag, key) by {
            if j < prefix.len() { assert(next[j] == prefix[j]); }
        }
        assert(tail =~= image.subrange(body - tail.len(), body as int));
        resolve(image, body, tail, next, result, key);
    }
}

spec fn selected(s: Seq<u8>, width: usize, unnamed: bool, sparse: bool) -> Result<Option<Seq<u8>>, Failure> {
    let link = find(s, [b'l', b'i', b'n', b'k']);
    let marker = find(s, [b's', b'd', b'i', b'r']);
    if (unnamed && link is None) || (sparse && marker is None) { Err(Failure::Invalid) }
    else if marker is Some && marker->Some_0.len() > 0 { Err(Failure::SparsePayload) }
    else if link is Some {
        if link->Some_0.len() < width { Err(Failure::Invalid) } else { Ok(None) }
    } else { Ok(find(s, [b'F', b'S', b'M', b'N'])) }
}

fn select<'a>(image: &'a [u8], body: usize, rest: &[u8], rows: &[Extension],
    width: usize, unnamed: bool, sparse: bool) -> (ret: Result<Option<&'a [u8]>, Failure>)
    requires rest.len() <= body <= image.len(),
        rest@ == image@.subrange(body - rest.len(), body as int),
        sections::parse(rest@, body, Seq::empty()) == Ok(rows@),
    ensures match ret {
        Ok(value) => selected(rest@, width, unnamed, sparse) == Ok(view(value)),
        Err(e) => selected(rest@, width, unnamed, sparse) == Err(e),
    },
{
    let result = metadata::monitor(image, rows, unnamed, sparse, width);
    proof {
        let link = [b'l', b'i', b'n', b'k'];
        let marker = [b's', b'd', b'i', b'r'];
        let monitor = [b'F', b'S', b'M', b'N'];
        resolve(image@, body, rest@, Seq::empty(), rows@, link);
        resolve(image@, body, rest@, Seq::empty(), rows@, marker);
        resolve(image@, body, rest@, Seq::empty(), rows@, monitor);
        let base = find(rest@, link);
        let directory = find(rest@, marker);
        if (unnamed && base is None) || (sparse && directory is None) {
            assert(result == Err(Failure::Invalid));
        } else if directory is Some && directory->Some_0.len() > 0 {
            assert(result == Err(Failure::SparsePayload));
        } else if base is Some {
            assert(result == if base->Some_0.len() < width { Err(Failure::Invalid) } else { Ok(None) });
        } else {
            assert(result is Ok && view(result->Ok_0) == find(rest@, monitor));
        }
    }
    result
}

// Selection alone needs no assumptions about the bitmap callbacks.
fn check(image: &[u8], width: usize, consumed: usize, unnamed: bool, sparse: bool) {
    let Ok(e) = envelope::read(image, width) else { return };
    let Some((_, rest)) = e.rows.split_at_checked(consumed) else { return };
    let body = e.body.len();
    let Ok((end, rows)) = envelope::finish(body, rest) else { return };
    assert(rest@ =~= image@.subrange(end as int, body as int));
    let _ = select(image, body, rest, &rows, width, unnamed, sparse);
}
}
