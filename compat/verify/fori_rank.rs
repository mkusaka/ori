//! F37: replacement prefix length and original-slot accounting.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/base.rs"]
mod base;
#[path = "../../crates/fori/index/src/cursor.rs"]
mod cursor;
#[path = "../../crates/fori/index/src/split/rank.rs"]
mod rank;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
use rank::total;
use vstd::{bits::nat_count_ones, prelude::*};

verus! {
// Count the bits before p by removing the unvisited suffix of its word.
spec fn before(words: Seq<u64>, p: usize) -> int {
    let i = p as int / 64;
    if i >= words.len() { total(words) as int }
    else { total(words.take(i + 1)) - nat_count_ones((words[i] >> (p % 64)) as nat) }
}

proof fn boundary(words: Seq<u64>, p: usize)
    requires p % 64 == 0, p / 64 <= words.len(),
    ensures before(words, p) == total(words.take(p as int / 64)),
{
    let i = p as int / 64;
    if i < words.len() {
        let next = words.take(i + 1);
        assert(next.drop_last() =~= words.take(i));
        assert(next.last() == words[i]);
        let w = words[i];
        assert(w >> 0 == w) by (bit_vector);
    } else {
        assert(words.take(i) =~= words);
    }
}

proof fn step(words: Seq<u64>, p: usize)
    requires p < usize::MAX,
    ensures before(words, (p + 1) as usize) == before(words, p) + if slot::present(words, p) { 1int } else { 0int },
{
    let i = p as int / 64;
    let next = (p + 1) as usize;
    if i < words.len() {
        let w = words[i];
        let k = p % 64;
        let tail = w >> k;
        assert((w & (1u64 << k) != 0) == (tail % 2 == 1)) by (bit_vector)
            requires k < 64, tail == w >> k;
        assert(nat_count_ones(tail as nat) == nat_count_ones(tail as nat / 2) + tail as nat % 2);
        if k == 63 {
            assert(tail / 2 == 0) by (bit_vector) requires tail == w >> 63;
            boundary(words, next);
        } else {
            assert(tail / 2 == w >> (k + 1)) by (bit_vector) requires k < 63, tail == w >> k;
        }
    }
}

proof fn bounds(words: Seq<u64>, p: usize)
    ensures 0 <= before(words, p) <= p, before(words, p) <= total(words),
        base::rank(words, p) == before(words, p),
    decreases p,
{
    if p == 0 {
        boundary(words, 0);
    } else {
        bounds(words, (p - 1) as usize);
        step(words, (p - 1) as usize);
    }
    if p / 64 < words.len() {
        rank::prefix(words, p as int / 64 + 1);
    }
}

// F32 limits the bit count; F33 guarantees the exact word count and padding.
proof fn padded(words: &[u64], bits: usize, base: usize)
    requires bits <= base, words@.len() == (bits + 63) / 64,
        bits % 64 == 0 || words@.last() >> (bits % 64) == 0,
    ensures before(words@, base) == total(words@), base::rank(words@, base) == total(words@), total(words@) <= base,
{
    bounds(words@, base);
    if base / 64 < words@.len() {
        assert(words@.take(base as int / 64 + 1) =~= words@);
        assert(words@[base as int / 64] == words@.last());
        let w = words@.last();
        let low = bits % 64;
        let high = base % 64;
        assert(w >> high == 0) by (bit_vector)
            requires low <= high < 64, w >> low == 0;
    }
    assert(before(words@, base) == total(words@));
}

fn split(words: &[u64], bits: usize, base: usize, delta: usize)
    requires bits <= base, words@.len() == (bits + 63) / 64,
        bits % 64 == 0 || words@.last() >> (bits % 64) == 0,
{
    proof { padded(words, bits, base); }
    let n = rank::count(words);
    assert(n <= base);
    let mut additions = 0;
    let ok = cursor::seek(&mut additions, delta, n);
    assert(ok <==> before(words@, base) <= delta);
    assert(ok ==> additions == before(words@, base));
    assert(!ok ==> additions == 0);
}

// One original slot either rejects an overlap, leaves the changes cursor
// untouched, or consumes precisely the next ordinal before the additions.
fn consume(deleted: &[u64], words: &[u64], pos: usize, mut changes: usize, delta: usize)
    requires pos < usize::MAX, changes == before(words@, pos), total(words@) <= delta,
{
    proof {
        step(words@, pos);
        bounds(words@, (pos + 1) as usize);
    }
    let Some(action) = slot::action(deleted, words, pos) else {
        assert(slot::present(deleted@, pos) && slot::present(words@, pos));
        return;
    };
    if let slot::Action::Replace = action {
        assert(changes < total(words@));
        let result = cursor::advance(&mut changes, delta, |i: usize| -> (r: Result<usize, ()>)
            ensures r == Ok(i),
        { Ok(i) });
        assert(result == Ok(Some(before(words@, pos) as usize)));
    }
    assert(changes == before(words@, (pos + 1) as usize));
    assert(changes <= total(words@));
}

// F58: collect the original ordinal and optional dense replacement index.
type Rows = Vec<(usize, Option<usize>)>;

fn original(i: usize) -> (r: Result<usize, ()>)
    ensures r == Ok(i),
{ Ok(i) }

fn collect(v: Rows, i: usize, k: Option<usize>) -> (r: Result<Rows, ()>)
    ensures r is Ok, (r->Ok_0)@ == v@.push((i, k)),
{
    let mut out = v;
    out.push((i, k));
    Ok(out)
}

spec fn clean(d: Seq<u64>, w: Seq<u64>, end: usize) -> bool {
    forall|i: usize| i < end ==> !(#[trigger] slot::present(d, i) && slot::present(w, i))
}

spec fn kept(d: Seq<u64>, w: Seq<u64>, end: usize) -> Seq<(usize, Option<usize>)>
    decreases end,
{
    if end == 0 { Seq::empty() }
    else {
        let i = (end - 1) as usize;
        let prior = kept(d, w, i);
        if slot::present(d, i) { prior }
        else { prior.push((i, if slot::present(w, i) { Some(before(w, i) as usize) } else { None })) }
    }
}

proof fn retained(d: Seq<u64>, w: Seq<u64>, end: usize, initial: Rows, out: Rows)
    requires initial@.len() == 0, base::prefix(d, w, end, original, collect, initial, out),
    ensures clean(d, w, end), out@ == kept(d, w, end),
    decreases end,
{
    if end == 0 { assert(out@ =~= Seq::empty()); }
    else {
        let i = (end - 1) as usize;
        if slot::present(d, i) {
            retained(d, w, i, initial, out);
        } else {
            let (prior, row) = choose|v: Rows, n: usize| base::prefix(d, w, i, original, collect, initial, v) &&
                original.ensures((i,), Ok(n)) && #[trigger] collect.ensures((v, n, base::update(w, i)), Ok(out));
            retained(d, w, i, initial, prior);
            bounds(w, i);
            assert(row == i);
            assert(out@ == prior@.push((i, base::update(w, i))));
        }
    }
}

fn expansion(d: &[u64], w: &[u64], bits: usize, len: usize)
    requires bits <= len, w@.len() == (bits + 63) / 64,
        bits % 64 == 0 || w@.last() >> (bits % 64) == 0,
{
    proof { padded(w, bits, len); }
    let n = rank::count(w);
    let initial = Vec::new();
    let result = base::scan(len, d, w, initial, original, collect);
    proof {
        match &result {
            Ok(Some((out, used))) => {
                retained(d@, w@, len, initial, *out);
                assert(clean(d@, w@, len) && *used == n && out@ == kept(d@, w@, len));
            },
            Ok(None) => {
                let i = choose|i: usize| i < len && #[trigger] base::failed(d@, w@, i, original, collect, initial, None);
                let prior = choose|v: Rows| #[trigger] base::prefix(d@, w@, i, original, collect, initial, v);
                retained(d@, w@, i, initial, prior);
                assert(clean(d@, w@, i) && slot::present(d@, i) && slot::present(w@, i));
                assert(!clean(d@, w@, len));
            },
            Err(_) => {
                let (i, e) = choose|i: usize, e: ()| i < len && #[trigger] base::failed(d@, w@, i, original, collect, initial, Some(e));
                assert(false);
            },
        }
    }
}
}
