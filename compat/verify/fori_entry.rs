//! F145–147: pack entry header parsing through the production byte-reader contract.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/pack/entry.rs"]
mod entry;
use entry::{SIZE_BYTES, distance, more, sized};
use vstd::prelude::*;

verus! {
fn byte(input: &mut &[u8]) -> (r: Option<u8>)
    ensures if (*old(input))@.len() == 0 { r is None && *final(input) == *old(input) }
        else { r == Some((*old(input))@[0]) && (*final(input))@ == (*old(input))@.skip(1) },
{
    let (&b, rest) = input.split_first()?;
    *input = rest;
    Some(b)
}

// Stability includes malformed headers: a continued tenth byte can consume
// one more byte before overflow, even though no valid size needs it.
spec fn stable<T>(s: Seq<u8>, extra: Seq<u8>, a: (Option<T>, Seq<u8>),
    b: (Option<T>, Seq<u8>), limit: int) -> bool {
    let used = s.len() - a.1.len();
    &&& 1 <= used <= limit + 1
    &&& a.0 is Some ==> used <= limit
    &&& a.1 == s.skip(used)
    &&& b == (a.0, a.1 + extra)
}

proof fn digits(s: Seq<u8>, extra: Seq<u8>, shift: int, value: u64, left: int)
    requires 0 <= left <= 9, left < s.len(), shift == 67-7*left,
    ensures stable(s, extra, more(s, shift, value), more(s+extra, shift, value), left),
    decreases left,
{
    reveal_with_fuel(more, 2);
    assert((s+extra).skip(1) =~= s.skip(1)+extra);
    let d = s[0] as u64 % 128;
    if shift < 64 && !(shift == 60 && d > 15) && s[0] >= 128 {
        let next = value | (d << shift);
        digits(s.skip(1), extra, shift+7, next, left-1);
        let rest = more(s.skip(1), shift+7, next).1;
        assert(rest =~= s.skip(s.len()-rest.len()));
    }
}

proof fn sizes(s: Seq<u8>, extra: Seq<u8>)
    requires s.len() > SIZE_BYTES,
    ensures stable(s, extra, sized(s), sized(s+extra), SIZE_BYTES as int),
{
    assert((s+extra).skip(1) =~= s.skip(1)+extra);
    if s[0] >= 128 {
        digits(s.skip(1), extra, 4, s[0] as u64 % 16, 9);
        let rest = sized(s).1;
        assert(rest =~= s.skip(s.len()-rest.len()));
    }
}

// Even a run of 0x80 bytes grows by the continuation bias.
spec fn minimum(i: int) -> int
    decreases i,
{
    if i <= 0 { 0 } else { 128 * minimum(i-1) + 1 }
}

proof fn distances(s: Seq<u8>, extra: Seq<u8>, acc: int, seen: int)
    requires 0 <= seen <= 10, minimum(seen) <= acc, s.len() > 10-seen,
    ensures stable(s, extra, distance(s, acc), distance(s+extra, acc), 10-seen),
    decreases 10-seen,
{
    reveal_with_fuel(distance, 2);
    assert((s+extra).skip(1) =~= s.skip(1)+extra);
    let n = acc * 128 + s[0] as int % 128;
    if seen == 10 {
        assert(minimum(10)*128 > u64::MAX) by (compute);
        assert(n > u64::MAX);
    } else if n <= u64::MAX && s[0] >= 128 {
        reveal_with_fuel(minimum, 2);
        distances(s.skip(1), extra, n+1, seen+1);
        let rest = distance(s.skip(1), n+1).1;
        assert(rest =~= s.skip(s.len()-rest.len()));
    }
}

// Describe the bytes read after the size. A REF name is opaque, not an OFS.
spec fn tail(kind: u8, s: Seq<u8>, offset: u64, width: usize) -> (bool, Seq<u8>) {
    if kind == 6 {
        let (d, rest) = distance(s, 0);
        (d is Some && 0 < d->Some_0 && d->Some_0 + 12 <= offset, rest)
    } else if kind == 7 {
        (s.len() >= width, s.skip(width as int))
    } else { (1 <= kind <= 4, s) }
}

spec fn result(s: Seq<u8>, offset: u64, width: usize) -> (bool, Seq<u8>) {
    let (h, rest) = sized(s);
    if h is None { (false, rest) } else { tail(h->Some_0.0, rest, offset, width) }
}

proof fn resident(s: Seq<u8>, extra: Seq<u8>, offset: u64, width: usize)
    requires width == 20 || width == 32, s.len() >= SIZE_BYTES + width,
    ensures ({
        let (ok, rest) = result(s, offset, width);
        &&& result(s+extra, offset, width) == (ok, rest+extra)
        &&& 1 <= s.len()-rest.len() <= SIZE_BYTES + width
        &&& rest == s.skip(s.len()-rest.len())
    }),
{
    sizes(s, extra);
    let (h, rest) = sized(s);
    if h is Some {
        let kind = h->Some_0.0;
        if kind == 6 {
            distances(rest, extra, 0, 0);
        } else if kind == 7 {
            assert((rest+extra).skip(width as int) =~= rest.skip(width as int)+extra);
        }
        let end = tail(kind, rest, offset, width).1;
        assert(end =~= s.skip(s.len()-end.len()));
    }
}

// Instantiate the same parser functions as pack::header with an actual slice.
// Arbitrary unseen bytes cannot change success, the size or where parsing stops.
fn check(input: &mut &[u8], offset: u64, width: usize, Ghost(extra): Ghost<Seq<u8>>) -> (ok: bool)
    requires width == 20 || width == 32, (*old(input))@.len() >= SIZE_BYTES + width,
    ensures result((*old(input))@, offset, width) == (ok, (*final(input))@),
        result((*old(input))@ + extra, offset, width) == (ok, (*final(input))@ + extra),
{
    proof { resident((*input)@, extra, offset, width); }
    let ghost view = |s: &[u8]| s@;
    let Some((kind, size)) = entry::size(input, byte, Ghost(view)) else { return false };
    assert(sized((*old(input))@ + extra).0 == Some((kind, size))) by { sizes((*old(input))@, extra); }
    if kind == 6 {
        let ghost start = (*input)@;
        let Some(base) = entry::ofs(offset, input, byte, Ghost(view)) else { return false };
        proof {
            sizes((*old(input))@, extra);
            distances(start, extra, 0, 0);
            assert(distance(start+extra, 0).0 == Some((offset-base) as u64));
            assert(12 <= base < offset);
        }
        true
    } else if kind == 7 {
        proof { sizes((*old(input))@, extra); }
        let (id, rest) = input.split_at_checked(width).unwrap();
        assert(id@ =~= ((*input)@ + extra).take(width as int));
        *input = rest;
        true
    } else {
        1 <= kind && kind <= 4
    }
}
}
