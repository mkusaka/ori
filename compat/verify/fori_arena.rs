//! F75/F97/F98: v4 round trips, storage budgets and compact row coordinates.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/arena.rs"]
mod arena;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
mod varint_inverse;
mod arena_roundtrip;
mod restart_names;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/layout/storage.rs"]
mod storage;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
use std::ops::Range;
use vstd::prelude::*;
verus! {
// Executable witness for the native vector operation used by Layout.
fn copy(out: &mut Vec<u8>, r: Range<usize>)
    requires r.start <= r.end <= old(out)@.len(), old(out)@.len() + r.end - r.start <= usize::MAX,
    ensures final(out)@ == old(out)@ + old(out)@.subrange(r.start as int, r.end as int),
{
    let ghost v = *old(out);
    let mut i = r.start;
    while i < r.end
        invariant r.start <= i <= r.end <= v@.len(),
            v@.len() + r.end - r.start <= usize::MAX,
            out@ == v@ + v@.subrange(r.start as int, i as int),
        decreases r.end - i,
    {
        let b = out[i];
        assert(b == v@[i as int]);
        out.push(b);
        i += 1;
        assert(out@ =~= v@ + v@.subrange(r.start as int, i as int));
    }
}

spec fn path(input: Seq<u8>, previous: Seq<u8>) -> Seq<u8> {
    let (strip, tail) = varint::parse(input, 0);
    previous.take(previous.len() - strip->Some_0) + tail.take(compressed::zero(tail)->Some_0 as int)
}

spec fn stored(bytes: Seq<u8>, span: (usize, usize), value: Seq<u8>) -> bool {
    &&& span.0 + span.1 <= bytes.len()
    &&& bytes.subrange(span.0 as int, span.0 + span.1) == value
}

proof fn append(before: Seq<u8>, after: Seq<u8>, input: Seq<u8>, rest: Seq<u8>, prior: Seq<u8>,
    previous: usize, limit: usize, expected: usize, span: (usize, usize))
    requires arena::step(input, rest, before, after, previous, limit, expected, Ok(span)),
        prior.len() == previous, before.skip(before.len() - previous) == prior,
    ensures stored(after, span, path(input, prior)),
        after.skip(after.len() - span.1) == path(input, prior),
        path(input, prior).len() == span.1,
{
    let (strip, tail) = varint::parse(input, 0);
    let at = before.len() as int;
    let n = previous - strip->Some_0;
    assert(before.subrange(at - previous, at - strip->Some_0) =~= prior.take(n));
    assert(after =~= before + path(input, prior));
    assert(after.subrange(at, at + span.1) =~= path(input, prior));
    assert(after.skip(at) =~= path(input, prior));
}

// Each input starts at the strip count and may have arbitrary following bytes.
fn scan(fields: &[(&[u8], usize)], limit: usize, find: impl Fn(&[u8]) -> Option<usize> + Copy)
    requires forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
{
    let mut names = Vec::<u8>::new();
    let mut spans = Vec::<(usize, usize)>::new();
    let mut previous = 0usize;
    let ghost mut paths = Seq::<Seq<u8>>::empty();
    let mut i = 0usize;
    while i < fields.len()
        invariant i <= fields@.len(), spans@.len() == i, paths.len() == i,
            names@.len() <= limit, previous <= names@.len(),
            (if i == 0 { Seq::empty() } else { paths.last() }) == names@.skip(names@.len() - previous),
            forall|j: int| 0 <= j < i ==> #[trigger] stored(names@, spans@[j], paths[j]),
            forall|j: int| 0 <= j < i ==> #[trigger] paths[j] == path(fields@[j].0@,
                if j == 0 { Seq::empty() } else { paths[j-1] }),
            forall|s: &[u8]| #[trigger] find.requires((s,)),
            forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
        decreases fields@.len() - i,
    {
        let (input, expected) = fields[i];
        let mut data = input;
        let ghost before = names@;
        let result = arena::expand(&mut data, &mut names, previous, limit, expected, find, copy);
        let Ok(span) = result else {
            assert(names@ == before);
            break;
        };
        proof {
            let prior = if i == 0 { Seq::empty() } else { paths.last() };
            append(before, names@, input@, data@, prior, previous, limit, expected, span);
            assert forall|j: int| 0 <= j < i implies #[trigger] stored(names@, spans@[j], paths[j]) by {
                assert(stored(before, spans@[j], paths[j]));
                let s = spans@[j];
                assert(names@.subrange(s.0 as int, s.0 + s.1) =~= before.subrange(s.0 as int, s.0 + s.1));
            }
            paths = paths.push(path(input@, prior));
        }
        spans.push(span);
        previous = span.1;
        i += 1;
    }
    let mut j = 0;
    while j < i
        invariant j <= i, spans@.len() == i, paths.len() == i,
            forall|k: int| 0 <= k < i ==> #[trigger] stored(names@, spans@[k], paths[k]),
        decreases i - j,
    {
        let (start, len) = spans[j];
        assert(stored(names@, spans@[j as int], paths[j as int]));
        let borrowed = name::path(&names, start, len).unwrap();
        assert(borrowed@ == paths[j as int]);
        j += 1;
    }
}
}
