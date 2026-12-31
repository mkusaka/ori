//! F142–144: derive restart positions from the bytes consumed by reference targets.
use super::{block::{self, Payload, length, number}, reference_header::{self, consumed, header},
    restart_trailer::{self, Row, trace}};
use vstd::prelude::*;

verus! {

spec fn after(s: Seq<u8>, tag: usize, width: usize) -> Option<Seq<u8>> {
    if tag <= 2 {
        let n = if tag == 0 { 0int } else if tag == 1 { width as int } else { 2*width };
        if n <= s.len() { Some(s.skip(n)) } else { None }
    } else {
        let (n, rest) = length(s);
        if tag == 3 && n is Some && n->Some_0 <= rest.len() { Some(rest.skip(n->Some_0 as int)) }
        else { None }
    }
}

spec fn exact(s: Seq<u8>, tag: usize, width: usize, value: Payload) -> bool {
    match value {
        Payload::Delete => tag == 0,
        Payload::Direct(id) => tag == 1 && id@ == s.take(width as int),
        Payload::Peeled(id, peeled) => tag == 2 && id@ == s.take(width as int) &&
            peeled@ == s.subrange(width as int, 2*width),
        Payload::Symbolic(name) => tag == 3 && name@ == length(s).1.take(length(s).0->Some_0 as int),
    }
}

// The next record is determined by the header and tag, not by restart metadata.
#[verifier::opaque]
spec fn step(s: Seq<u8>, key: Seq<u8>, min: u64, max: u64, width: usize)
    -> Option<(usize, Seq<u8>, Seq<u8>)>
{
    let (h, rest) = header(s, key);
    let (delta, body) = number(rest, 0);
    let tail = after(body, h->Some_0.1, width);
    if h is Some && delta is Some && min + delta->Some_0 <= max && tail is Some {
        Some((length(s).0->Some_0, h->Some_0.0, tail->Some_0))
    } else { None }
}

proof fn suffix(s: Seq<u8>, tag: usize, width: usize, tail: Seq<u8>)
    requires after(s, tag, width) == Some(tail),
    ensures tail.len() <= s.len(), tail == s.skip(s.len()-tail.len()),
{
    if tag == 3 {
        consumed(s, 0);
        assert(tail =~= s.skip(s.len()-tail.len()));
    }
}

proof fn progress(s: Seq<u8>, key: Seq<u8>, min: u64, max: u64, width: usize,
    p: usize, next: Seq<u8>, tail: Seq<u8>)
    requires step(s, key, min, max, width) == Some((p, next, tail)),
    ensures tail.len() < s.len(), tail == s.skip(s.len()-tail.len()), (p == 0) == (s[0] == 0),
{
    reveal(step);
    let a = length(s).1;
    let b = length(a).1;
    let (h, rest) = header(s, key);
    let body = number(rest, 0).1;
    consumed(s, 0);
    consumed(a, 0);
    assert(rest == b.skip(length(a).0->Some_0 as int / 8));
    assert(b =~= s.skip(s.len()-b.len()));
    assert(rest =~= s.skip(s.len()-rest.len()));
    consumed(rest, 0);
    assert(body =~= s.skip(s.len()-body.len()));
    suffix(body, h->Some_0.1, width, tail);
    assert(tail =~= s.skip(s.len()-tail.len()));
}

fn one<'a>(data: &mut &'a [u8], key: &mut Vec<u8>, min: u64, max: u64, width: usize)
    -> (r: Option<(usize, u64, Payload<'a>)>)
    ensures ({
        let s = (*old(data))@;
        let parsed = step(s, old(key)@, min, max, width);
        let (h, rest) = header(s, old(key)@);
        let (delta, body) = number(rest, 0);
        &&& (r is Some <==> parsed is Some)
        &&& r is Some ==> {
            &&& parsed == Some((r->Some_0.0, final(key)@, (*final(data))@))
            &&& r->Some_0.1 == min + delta->Some_0
            &&& exact(body, h->Some_0.1, width, r->Some_0.2)
        }
    }),
{
    proof { reveal(step); }
    let (p, index, kind) = reference_header::check(data, key, min, max)?;
    let value = block::payload(data, kind, width)?;
    Some((p, index, value))
}

#[verifier::opaque]
spec fn history(s: Seq<u8>, rows: Seq<Row>, keys: Seq<Seq<u8>>, end: int, min: u64, max: u64, width: usize) -> bool
    decreases rows.len(),
{
    if rows.len() == 0 { end == 0 && keys.len() == 1 }
    else {
        let i = rows.len()-1;
        let (pos, p) = rows[i];
        &&& pos < end <= s.len()
        &&& keys.len() == rows.len()+1
        &&& step(s.skip(pos as int), keys[i], min, max, width) == Some((p, keys[i+1], s.skip(end)))
        &&& history(s, rows.drop_last(), keys.drop_last(), pos as int, min, max, width)
    }
}

spec fn complete(s: Seq<u8>, rows: Seq<Row>, first: Seq<u8>, last: Seq<u8>, min: u64, max: u64, width: usize) -> bool {
    exists|keys: Seq<Seq<u8>>| #[trigger] history(s, rows, keys, s.len() as int, min, max, width)
        && keys[0] == first && keys.last() == last
}

fn scan(records: &[u8], key: &mut Vec<u8>, base: usize, min: u64, max: u64, width: usize)
    -> (r: Option<Vec<Row>>)
    requires base + records.len() <= usize::MAX,
    ensures r is Some ==> trace(records@, r->Some_0@, base) &&
        complete(records@, r->Some_0@, old(key)@, final(key)@, min, max, width),
{
    let mut rows = Vec::<Row>::new();
    let mut data = records;
    let ghost mut keys = seq![key@];
    assert(records@.skip(0) =~= records@);
    proof { reveal(history); }
    while !data.is_empty()
        invariant base + records.len() <= usize::MAX, data.len() <= records.len(),
            data@ == records@.skip(records.len()-data.len()),
            trace(records@, rows@, base), rows.len() > 0 ==> rows@.last().0 < records.len()-data.len(),
            keys.len() == rows.len()+1, keys[0] == old(key)@, keys.last() == key@,
            history(records@, rows@, keys, records.len()-data.len(), min, max, width),
        decreases data.len(),
    {
        let start = records.len() - data.len();
        let ghost before = data@;
        let ghost prior = key@;
        let ghost previous = rows@;
        let (prefix, _, _) = one(&mut data, key, min, max, width)?;
        rows.push((start, prefix));
        proof {
            progress(before, prior, min, max, width, prefix, key@, data@);
            assert(data@ =~= records@.skip(records.len()-data.len()));
            assert forall|i: int| 0 <= i < rows.len() implies {
                let (pos, p) = #[trigger] rows@[i];
                &&& pos < records.len() && base + pos <= usize::MAX
                &&& i > 0 ==> rows@[i-1].0 < pos
                &&& (p == 0) == (records@[pos as int] == 0)
            } by {
                if i < previous.len() { assert(rows@[i] == previous[i]); }
                if i > 0 { assert(rows@[i-1] == previous[i-1]); }
            }
            assert(rows@.drop_last() =~= previous);
            assert(keys.push(key@).drop_last() =~= keys);
            keys = keys.push(key@);
            reveal_with_fuel(history, 2);
        }
    }
    assert(history(records@, rows@, keys, records.len() as int, min, max, width));
    assert(complete(records@, rows@, old(key)@, key@, min, max, width));
    Some(rows)
}

// A successful restart has a nonempty key, so the order check also succeeds
// when decode starts there with no previous key.
proof fn reset(s: Seq<u8>, key: Seq<u8>, min: u64, max: u64, width: usize, next: Seq<u8>, tail: Seq<u8>)
    requires step(s, key, min, max, width) == Some((0usize, next, tail)),
    ensures step(s, Seq::empty(), min, max, width) == Some((0usize, next, tail)),
        header(s, Seq::empty()) == header(s, key),
{
    reveal(step);
    assert(key.take(0) =~= Seq::<u8>::empty());
    assert(block::less(key, next));
    assert(next.len() > 0);
    let empty = Seq::<u8>::empty();
    assert(empty.take(0) =~= next.take(0));
    assert(block::less(empty, next));
    assert(empty.take(0) =~= key.take(0));
}

proof fn at(s: Seq<u8>, rows: Seq<Row>, keys: Seq<Seq<u8>>, end: int, min: u64, max: u64, width: usize, i: int)
    requires history(s, rows, keys, end, min, max, width), 0 <= i < rows.len(), rows[i].1 == 0,
    ensures step(s.skip(rows[i].0 as int), Seq::empty(), min, max, width) ==
        Some((0usize, keys[i+1], s.skip(if i+1 == rows.len() { end } else { rows[i+1].0 as int }))),
        header(s.skip(rows[i].0 as int), Seq::empty()) == header(s.skip(rows[i].0 as int), keys[i]),
    decreases rows.len(),
{
    reveal_with_fuel(history, 2);
    if i+1 == rows.len() {
        reset(s.skip(rows[i].0 as int), keys[i], min, max, width, keys[i+1], s.skip(end));
    } else {
        at(s, rows.drop_last(), keys.drop_last(), rows.last().0 as int, min, max, width, i);
        assert(keys.drop_last()[i+1] == keys[i+1]);
        if i+2 < rows.len() { assert(rows.drop_last()[i+1] == rows[i+1]); }
    }
}

fn check(payload: &[u8], key: &mut Vec<u8>, base: usize, min: u64, max: u64, width: usize, q: usize)
    -> (r: Option<Vec<Row>>)
    requires base + payload.len() <= usize::MAX,
    ensures r is Some ==> {
        let end = payload.len()-2-3*block::count(payload@);
        let records = payload@.take(end);
        let offsets = payload@.subrange(end, payload.len()-2);
        &&& block::framed(payload@)
        &&& complete(records, r->Some_0@, old(key)@, final(key)@, min, max, width)
        &&& block::valid(records, offsets, base, None)
        &&& restart_trailer::aligned(r->Some_0@, offsets, base)
    },
{
    let (records, offsets) = block::frame(payload)?;
    let rows = scan(records, key, base, min, max, width)?;
    if !restart_trailer::verify(records, offsets, &rows, base) { return None; }
    assert(block::valid(records@, offsets@, base, None));
    assert(restart_trailer::aligned(rows@, offsets@, base));
    if q < offsets.len() / 3 {
        let i = restart_trailer::locate(&rows, offsets, base, q);
        let mut cursor = &records[rows[i].0..];
        let mut fresh = Vec::new();
        let ghost keys = choose|keys: Seq<Seq<u8>>| #[trigger] history(records@, rows@, keys, records.len() as int,
            min, max, width) && keys[0] == old(key)@ && keys.last() == key@;
        proof {
            at(records@, rows@, keys, records.len() as int, min, max, width, i as int);
            assert(cursor@ =~= records@.skip(rows@[i as int].0 as int));
        }
        let isolated = one(&mut cursor, &mut fresh, min, max, width);
        assert(isolated is Some);
        assert(fresh@ == keys[i+1]);
        let ghost end = if i+1 == rows.len() { records.len() as int } else { rows@[i+1].0 as int };
        assert(cursor@ == records@.skip(end));
    }
    Some(rows)
}
}
