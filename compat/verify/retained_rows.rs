//! Later extension headers cannot replace previously recorded ranges.
use super::{dispatch, dispatch::Extension, metadata, metadata::{first, payload}, sections};
use vstd::prelude::*;

verus! {
// Walk the serialized records independently of the retained range table.
pub(super) open spec fn find(s: Seq<u8>, key: [u8; 4]) -> Option<Seq<u8>>
    decreases s.len(),
{
    if s.len() < 8 || 8 + sections::length(s) > s.len() { None }
    else {
        let end = 8 + sections::length(s);
        if dispatch::same(sections::tag(s), key) { Some(s.subrange(8, end)) }
        else { find(s.skip(end), key) }
    }
}

pub(super) open spec fn absent(rows: Seq<Extension>, key: [u8; 4]) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> !dispatch::same(#[trigger] rows[i].tag, key)
}

proof fn none(image: Seq<u8>, rows: Seq<Extension>, key: [u8; 4])
    requires absent(rows, key),
    ensures payload(image, rows, key) is None,
{
    let i = choose|i: int| first(rows, key, i);
    assert(!first(rows, key, i));
}

pub(super) proof fn resolve(image: Seq<u8>, body: usize, s: Seq<u8>, prefix: Seq<Extension>,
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

pub(super) proof fn retained(prefix: Seq<Extension>, result: Seq<Extension>, s: Seq<u8>, body: usize)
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
}
