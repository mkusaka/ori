//! F79: whole-image offsets and extension boundaries.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/layout/scan.rs"]
mod scan;
use dispatch::Extension;
use vstd::prelude::*;
verus! {
// A returned range must be backed by its own tag and length in the original image.
spec fn framed(image: Seq<u8>, base: int, end: int, row: Extension) -> bool {
    let at = row.payload.start - 8;
    &&& base <= at && row.payload.start <= row.payload.end <= end <= image.len()
    &&& row.tag == sections::tag(image.skip(at))
    &&& row.payload.end - row.payload.start == envelope::be(image, at + 4)
}

spec fn exact(image: Seq<u8>, base: int, end: int, rows: Seq<Extension>) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> framed(image, base, end, #[trigger] rows[i])
}

proof fn frames(image: Seq<u8>, base: int, end: usize, input: Seq<u8>,
    prefix: Seq<Extension>, result: Seq<Extension>)
    requires 0 <= base <= end - input.len(), end <= image.len(),
        input == image.subrange(end - input.len(), end as int),
        exact(image, base, end as int, prefix),
        sections::parse(input, end, prefix) == Ok(result),
    ensures exact(image, base, end as int, result),
    decreases input.len(),
{
    reveal_with_fuel(sections::parse, 2);
    if input.len() == 0 { return; }
    let at = end - input.len();
    let tag = sections::tag(input);
    let n = sections::length(input);
    let tail = input.skip(8 + n);
    assert(tail =~= image.subrange(at + 8 + n, end as int));
    if dispatch::known(tag) {
        let row = Extension { tag, payload: (at + 8) as usize..(at + 8 + n) as usize };
        assert(tag == sections::tag(image.skip(at)));
        assert(n == envelope::be(image, at + 4));
        assert(framed(image, base, end as int, row));
        assert forall|i: int| 0 <= i < prefix.push(row).len() implies
            framed(image, base, end as int, #[trigger] prefix.push(row)[i]) by {
            if i < prefix.len() { assert(prefix.push(row)[i] == prefix[i]); }
        }
        frames(image, base, end, tail, prefix.push(row), result);
    } else {
        frames(image, base, end, tail, prefix, result);
    }
}

// The row decoder leaves an arbitrary suffix of the post-header input.
fn check(image: &[u8], width: usize, consumed: usize, key: &[u8; 4])
    requires image@.len() <= usize::MAX, width + 42 <= usize::MAX,
{
    let Ok(e) = envelope::read(image, width) else { return };
    let body = e.body.len();
    assert(e.trailer@.len() == width);
    assert(image@ =~= e.body@ + e.trailer@);
    assert(e.rows@ =~= e.body@.skip(12));
    if body > u32::MAX as usize { return; }
    let Some(count) = scan::admit(e.rows.len(), width, e.count) else {
        assert(envelope::be(image@, 8) * (42 + width) > body - 12);
        return;
    };
    assert(count == envelope::be(image@, 8));
    let Some((entries, rest)) = e.rows.split_at_checked(consumed) else { return };
    let end = body - rest.len();
    assert(end == 12 + consumed <= u32::MAX);
    assert(entries@ =~= image@.subrange(12, end as int));
    assert(rest@ =~= image@.subrange(end as int, body as int));
    lookup(image, end, body, rest, key);
}

fn lookup(image: &[u8], end: usize, body: usize, rest: &[u8], key: &[u8; 4])
    requires end <= body <= image@.len(), rest@ == image@.subrange(end as int, body as int),
{
    let rows = match envelope::finish(body, rest) {
        Ok((at, rows)) => {
            assert(at == end);
            rows
        },
        Err(failure) => {
            assert(sections::parse(rest@, body, Seq::empty()) == Err(failure));
            return;
        },
    };
    proof { frames(image@, end as int, body, rest@, Seq::empty(), rows@); }
    project(image, end, body, &rows, key);
}

fn project(image: &[u8], end: usize, body: usize, rows: &[Extension], key: &[u8; 4])
    requires exact(image@, end as int, body as int, rows@),
{
    let Some(row) = dispatch::first(rows, key) else { return };
    proof {
        let i = choose|i: int| 0 <= i < rows@.len() && dispatch::same(#[trigger] rows@[i].tag, *key) &&
            *row == rows@[i] && forall|j: int| 0 <= j < i ==> !dispatch::same(#[trigger] rows@[j].tag, *key);
        assert(framed(image@, end as int, body as int, rows@[i]));
        assert(dispatch::same(sections::tag(image@.skip(row.payload.start - 8)), *key));
    }
    let (_, tail) = image.split_at_checked(row.payload.start).unwrap();
    let len = row.payload.end - row.payload.start;
    let (payload, _) = tail.split_at_checked(len).unwrap();
    assert(payload@ =~= image@.subrange(row.payload.start as int, row.payload.end as int));
    assert(end + 8 <= row.payload.start && row.payload.end <= body);
    assert(len == envelope::be(image@, row.payload.start - 4));
}
}
