//! F95: reparse forwarded extension bytes at a different absolute offset.
use super::{Extension, copy, dispatch, kept, metadata, sections, stale};
use vstd::prelude::*;

verus! {

// Bounded ranges alone cannot justify reparsing: the original headers must agree.
spec fn block(s: Seq<u8>, e: Extension) -> Seq<u8> {
    s.subrange(e.payload.start - 8, e.payload.end as int)
}

spec fn framed(s: Seq<u8>, e: Extension) -> bool {
    let b = block(s, e);
    &&& 8 <= e.payload.start <= e.payload.end <= s.len()
    &&& dispatch::known(e.tag)
    &&& sections::tag(b) == e.tag
    &&& sections::length(b) == e.payload.end - e.payload.start
}

spec fn valid(s: Seq<u8>, rows: Seq<Extension>) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> framed(s, #[trigger] rows[i])
}

proof fn headers(s: Seq<u8>, end: usize, rest: Seq<u8>, prior: Seq<Extension>, rows: Seq<Extension>)
    requires rest.len() <= end <= s.len(), rest == s.subrange(end - rest.len(), end as int),
        valid(s, prior), sections::parse(rest, end, prior) == Ok(rows),
    ensures valid(s, rows),
    decreases rest.len(),
{
    if rest.len() == 0 { return; }
    let width = 8 + sections::length(rest);
    assert(8 <= width <= rest.len());
    let start = end - rest.len() + 8;
    let stop = start + sections::length(rest);
    let tag = sections::tag(rest);
    let e = Extension { tag, payload: start as usize..stop as usize };
    let next = if dispatch::known(tag) { prior.push(e) } else { prior };
    if dispatch::known(tag) {
        assert(block(s, e) =~= rest.take(width));
        assert(sections::tag(block(s, e)) == tag);
        assert(sections::length(block(s, e)) == sections::length(rest));
        assert(framed(s, e));
        assert forall|i: int| 0 <= i < next.len() implies framed(s, #[trigger] next[i]) by {
            if i < prior.len() { assert(next[i] == prior[i]); }
        }
    }
    assert(rest.skip(width) =~= s.subrange(stop, end as int));
    headers(s, end, rest.skip(width), next, rows);
}

// Compare tag/payload pairs, not absolute ranges. Duplicate tags stay distinct.
type Items = Seq<([u8; 4], Seq<u8>)>;

spec fn item(s: Seq<u8>, e: Extension) -> ([u8; 4], Seq<u8>) {
    (e.tag, s.subrange(e.payload.start as int, e.payload.end as int))
}

spec fn filtered(s: Seq<u8>, rows: Seq<Extension>, n: int, expand: bool) -> Items
    decreases n,
{
    if n <= 0 { Seq::empty() } else {
        let prior = filtered(s, rows, n-1, expand);
        let e = rows[n-1];
        if stale(e.tag, expand) { prior } else { prior.push(item(s, e)) }
    }
}

spec fn matches(bytes: Seq<u8>, rows: Seq<Extension>, items: Items) -> bool {
    &&& rows.len() == items.len()
    &&& forall|i: int| 0 <= i < rows.len() ==> item(bytes, #[trigger] rows[i]) == items[i]
}

proof fn step(bytes: Seq<u8>, at: int, body: usize, prior: Seq<Extension>, items: Items,
    src: Seq<u8>, e: Extension)
    requires matches(bytes, prior, items), framed(src, e), body == bytes.len(),
        0 <= at <= body, at + block(src, e).len() <= body,
        bytes.subrange(at, at + block(src, e).len()) == block(src, e),
    ensures ({
        let end = at + block(src, e).len();
        let r = Extension { tag: e.tag, payload: (at + 8) as usize..end as usize };
        &&& sections::parse(bytes.skip(at), body, prior) == sections::parse(bytes.skip(end), body, prior.push(r))
        &&& matches(bytes, prior.push(r), items.push(item(src, e)))
    }),
{
    let b = block(src, e);
    let end = at + b.len();
    let rest = bytes.skip(at);
    let r = Extension { tag: e.tag, payload: (at + 8) as usize..end as usize };
    assert(rest.take(b.len() as int) =~= b);
    assert(sections::tag(rest) == e.tag);
    assert(8 + sections::length(rest) == b.len());
    assert(rest.skip(b.len() as int) =~= bytes.skip(end));
    assert(bytes.subrange(at + 8, end) =~= b.skip(8));
    assert(b.skip(8) =~= item(src, e).1);
    assert forall|i: int| 0 <= i < prior.push(r).len() implies
        item(bytes, #[trigger] prior.push(r)[i]) == items.push(item(src, e))[i] by {
        if i < prior.len() { assert(prior.push(r)[i] == prior[i]); }
    }
}

// The source can have gaps for ignored optional records. The destination
// has none: each header immediately follows the preceding payload.
#[verifier::opaque]
pub(super) open spec fn packed(rows: Seq<Extension>, start: int, end: int) -> bool {
    &&& if rows.len() == 0 { start == end } else { rows.last().payload.end == end }
    &&& forall|i: int| 0 <= i < rows.len() ==> (#[trigger] rows[i]).payload.start ==
        8 + if i == 0 { start } else { rows[i-1].payload.end as int }
}

proof fn append(rows: Seq<Extension>, start: int, at: int, e: Extension)
    requires packed(rows, start, at), e.payload.start == at + 8,
    ensures packed(rows.push(e), start, e.payload.end as int),
{
    reveal(packed);
    let next = rows.push(e);
    assert forall|i: int| 0 <= i < next.len() implies (#[trigger] next[i]).payload.start ==
        8 + if i == 0 { start } else { next[i-1].payload.end as int } by {
        if i < rows.len() { assert(next[i] == rows[i]); }
        if i > 0 { assert(next[i-1] == rows[i-1]); }
    }
}

proof fn replay(src: Seq<u8>, rows: Seq<Extension>, n: int, expand: bool,
    bytes: Seq<u8>, start: usize, body: usize) -> (decoded: Seq<Extension>)
    requires valid(src, rows), 0 <= n <= rows.len(), body == bytes.len(),
        start + kept(rows, src, n, expand).len() <= body,
        bytes.subrange(start as int, start + kept(rows, src, n, expand).len()) == kept(rows, src, n, expand),
    ensures matches(bytes, decoded, filtered(src, rows, n, expand)),
        packed(decoded, start as int, start + kept(rows, src, n, expand).len()),
        sections::parse(bytes.skip(start as int), body, Seq::empty()) ==
            sections::parse(bytes.skip(start + kept(rows, src, n, expand).len()), body, decoded),
    decreases n,
{
    if n == 0 { reveal(packed); return Seq::empty(); }
    let e = rows[n-1];
    let prev = kept(rows, src, n-1, expand);
    let at = start + prev.len();
    let end = start + kept(rows, src, n, expand).len();
    assert(bytes.subrange(start as int, at) =~= prev);
    let prior = replay(src, rows, n-1, expand, bytes, start, body);
    if stale(e.tag, expand) { return prior; }
    assert(framed(src, e));
    assert(bytes.subrange(at, end) =~= bytes.subrange(start as int, end).skip(prev.len() as int));
    assert((prev + block(src, e)).skip(prev.len() as int) =~= block(src, e));
    step(bytes, at, body, prior, filtered(src, rows, n-1, expand), src, e);
    let r = Extension { tag: e.tag, payload: (at + 8) as usize..end as usize };
    assert(at + 8 <= end <= body);
    assert(r.payload.start == at + 8 && r.payload.end == end);
    append(prior, start as int, at, r);
    prior.push(r)
}

spec fn lookup(items: Items, tag: [u8; 4]) -> Option<Seq<u8>>
    decreases items.len(),
{
    if items.len() == 0 { None } else {
        let earlier = lookup(items.drop_last(), tag);
        if earlier is None && dispatch::same(items.last().0, tag) { Some(items.last().1) } else { earlier }
    }
}

proof fn selection(src: Seq<u8>, rows: Seq<Extension>, n: int, expand: bool, tag: [u8; 4])
    requires 0 <= n <= rows.len(),
    ensures lookup(filtered(src, rows, n, expand), tag) == if stale(tag, expand) { None }
        else { lookup(rows.take(n).map_values(|e: Extension| item(src, e)), tag) },
    decreases n,
{
    let all = rows.take(n).map_values(|e: Extension| item(src, e));
    if n > 0 {
        selection(src, rows, n-1, expand, tag);
        let e = rows[n-1];
        let prev = filtered(src, rows, n-1, expand);
        assert(all.drop_last() =~= rows.take(n-1).map_values(|r: Extension| item(src, r)));
        assert(all.last() == item(src, e));
        assert(prev.push(item(src, e)).drop_last() =~= prev);
        assert(dispatch::same(e.tag, tag) ==> stale(e.tag, expand) == stale(tag, expand));
    }
}

proof fn prefix(bytes: Seq<u8>, rows: Seq<Extension>, items: Items, n: int, tag: [u8; 4])
    requires matches(bytes, rows, items), 0 <= n <= rows.len(),
    ensures lookup(items.take(n), tag) is None <==>
            forall|j: int| 0 <= j < n ==> !dispatch::same(#[trigger] rows[j].tag, tag),
        lookup(items.take(n), tag) is Some ==> exists|i: int| 0 <= i < n &&
            #[trigger] metadata::first(rows, tag, i) && lookup(items.take(n), tag) == Some(item(bytes, rows[i]).1),
    decreases n,
{
    if n > 0 {
        prefix(bytes, rows, items, n-1, tag);
        assert(items.take(n).drop_last() =~= items.take(n-1));
        assert(items.take(n).last() == item(bytes, rows[n-1]));
        if lookup(items.take(n-1), tag) is None && dispatch::same(rows[n-1].tag, tag) {
            assert(metadata::first(rows, tag, n-1));
        }
    }
}

proof fn query(bytes: Seq<u8>, rows: Seq<Extension>, items: Items, tag: [u8; 4], base: int, end: int)
    requires matches(bytes, rows, items), sections::bounded(rows, base, end), end <= bytes.len(),
    ensures metadata::payload(bytes, rows, tag) == lookup(items, tag),
{
    prefix(bytes, rows, items, rows.len() as int, tag);
    assert(items.take(rows.len() as int) =~= items);
    if lookup(items, tag) is Some {
        let i = choose|i: int| 0 <= i < rows.len() && #[trigger] metadata::first(rows, tag, i)
            && lookup(items, tag) == Some(item(bytes, rows[i]).1);
        metadata::unique(rows, tag, i);
        assert(rows[i].payload.start <= rows[i].payload.end <= bytes.len());
    } else {
        let i = choose|i: int| metadata::first(rows, tag, i);
        assert(!metadata::first(rows, tag, i));
    }
}

pub(super) fn compare<const EXPAND: bool>(source: &[u8], rows: &[Extension], out: &[u8], decoded: &[Extension], tag: &[u8; 4])
    requires metadata::payload(out@, decoded@, *tag) == if stale(*tag, EXPAND) { None }
        else { metadata::payload(source@, rows@, *tag) },
{
    let before = metadata::get(source, rows, tag);
    let after = metadata::get(out, decoded, tag);
    assert(metadata::view(after) == if stale(*tag, EXPAND) { None } else { metadata::view(before) });
}

pub(super) closed spec fn retained(source: Seq<u8>, rows: Seq<Extension>, out: Seq<u8>,
    decoded: Seq<Extension>, expand: bool) -> bool {
    matches(out, decoded, filtered(source, rows, rows.len() as int, expand))
}

pub(super) proof fn destination(source: Seq<u8>, from: usize, end: usize, rows: Seq<Extension>,
    out: Seq<u8>, start: usize, body: usize, expand: bool) -> (decoded: Seq<Extension>)
    requires from <= end <= source.len(), start <= body == out.len(),
        sections::parse(source.subrange(from as int, end as int), end, Seq::empty()) == Ok(rows),
        out.skip(start as int) == kept(rows, source, rows.len() as int, expand),
    ensures sections::parse(out.skip(start as int), body, Seq::empty()) == Ok(decoded),
        packed(decoded, start as int, body as int), retained(source, rows, out, decoded, expand),
{
    headers(source, end, source.subrange(from as int, end as int), Seq::empty(), rows);
    let decoded = replay(source, rows, rows.len() as int, expand, out, start, body);
    assert(out.skip(body as int).len() == 0);
    decoded
}

pub(super) proof fn preserved(source: Seq<u8>, from: usize, end: usize, rows: Seq<Extension>,
    out: Seq<u8>, start: usize, decoded: Seq<Extension>, expand: bool, tag: [u8; 4])
    requires sections::bounded(rows, from as int, end as int), end <= source.len(),
        sections::bounded(decoded, start as int, out.len() as int), retained(source, rows, out, decoded, expand),
    ensures metadata::payload(out, decoded, tag) == if stale(tag, expand) { None }
        else { metadata::payload(source, rows, tag) },
{
    let n = rows.len() as int;
    let all = rows.take(n).map_values(|e: Extension| item(source, e));
    assert(matches(source, rows, all));
    query(source, rows, all, tag, from as int, end as int);
    query(out, decoded, filtered(source, rows, n, expand), tag, start as int, out.len() as int);
    selection(source, rows, n, expand, tag);
}

fn check<const EXPAND: bool>(source: &[u8], from: usize, end: usize, mut out: Vec<u8>, tag: &[u8; 4])
    requires from <= end <= source.len(),
{
    let Ok(rows) = sections::read(&source[from..end], end) else { return; };
    let start = out.len();
    let copied = copy::<EXPAND>(&rows, source, &mut out);
    assert(copied is Some);
    let body = out.len();
    let result = sections::read(&out[start..], body);
    proof {
        assert(out@.skip(start as int) =~= kept(rows@, source@, rows@.len() as int, EXPAND));
        let decoded = destination(source@, from, end, rows@, out@, start, body, EXPAND);
        assert(sections::parse(out@.skip(start as int), body, Seq::empty()) == Ok(decoded));
        assert(result is Ok);
        assert(retained(source@, rows@, out@, result->Ok_0@, EXPAND));
        assert(packed(result->Ok_0@, start as int, body as int));
    }
    let decoded = result.ok().unwrap();
    proof {
        preserved(source@, from, end, rows@, out@, start, decoded@, EXPAND, *tag);
    }
    compare::<EXPAND>(source, &rows, &out, &decoded, tag);
}
}
