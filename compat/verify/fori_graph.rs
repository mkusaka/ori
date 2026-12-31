//! Commit-graph chunk and page bounds.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/history/src/graph/parents.rs"]
mod parents;
mod graph_edges;
mod graph_admission;
mod graph_ordinals;
use vstd::prelude::*;
use std::ops::Range;
use bounds::{at, be, step, valid};

verus! {
// Checked witness for the native big-endian load in graph::wide.
fn read(s: &[u8]) -> (r: Option<u64>)
    requires s@.len() >= 8,
    ensures r is Some && r->Some_0 == be(s@, 0),
{
    proof { reveal(be); }
    Some(u64::from(s[0]) * 72057594037927936
        + u64::from(s[1]) * 281474976710656
        + u64::from(s[2]) * 1099511627776
        + u64::from(s[3]) * 4294967296
        + u64::from(s[4]) * 16777216
        + u64::from(s[5]) * 65536
        + u64::from(s[6]) * 256
        + u64::from(s[7]))
}

proof fn ordered(s: Seq<u8>, n: int, end: int, a: int, b: int)
    requires valid(s, n, end), -1 <= a <= b <= n,
    ensures at(s, a) <= at(s, b),
    decreases b-a,
{
    if a < b {
        ordered(s, n, end, a, b-1);
        assert(step(s, b, end));
    }
}

// A windows(24).step_by(12) pair from any nonterminal slot, even if the
// caller only fetched the directory and not the payload it describes.
fn select(bytes: &[u8], count: u8, end: usize, i: u8) -> (r: Option<Range<usize>>)
    requires i < count,
    ensures ({
        let n = 8 + 12 * (count as int + 1);
        let s = bytes@.subrange(8, n);
        &&& (r is Some <==> bytes@.len() >= n && valid(s, count as int, end as int))
        &&& r is Some ==> n <= r->Some_0.start <= r->Some_0.end <= end
        &&& r is Some ==> r->Some_0.start == at(s, i as int) && r->Some_0.end == at(s, i+1)
    }),
{
    let table = bounds::table(bytes, count, end, read)?;
    let (_, tail) = table.split_at(12 * usize::from(i));
    let (pair, _) = tail.split_at(24);
    proof {
        ordered(table@, count as int, end as int, -1, i as int);
        assert(step(table@, i+1, end as int));
        assert(be(pair@, 4) == at(table@, i as int)) by { reveal(be); }
        assert(be(pair@, 16) == at(table@, i+1)) by { reveal(be); }
    }
    bounds::span(pair, read)
}

proof fn product(a: int, b: int, w: int)
    requires 0 <= a <= b, w > 0,
    ensures 0 <= a*w <= b*w, a < b ==> a*w+w <= b*w,
        (a+1)*w == a*w+w,
{
    assert(0 <= a*w <= b*w && (a < b ==> a*w+w <= b*w) && (a+1)*w == a*w+w)
        by (nonlinear_arith) requires 0 <= a <= b, w > 0;
}

// At a fixed-width chunk of exactly n rows, every legal ordinal and only
// those ordinals fit. Invalid indices cannot wrap into another chunk.
fn lookup(bytes: &[u8], count: u8, end: usize, slot: u8, n: usize, index: usize, width: usize)
    requires slot < count, 0 < width <= 64,
{
    let Some(chunk) = select(bytes, count, end, slot) else { return };
    let Some(size) = n.checked_mul(width) else { return };
    if size != chunk.end - chunk.start { return; }
    let row = bounds::row(&chunk, index, width);
    proof {
        if index < n { product(index as int, n as int, width as int); }
        else { product(n as int, index as int, width as int); }
        assert(row is Some <==> index < n);
    }
    if let Some(row) = row {
        let limit = bounds::record_limit(row.start);
        assert(chunk.start <= row.start < row.end <= chunk.end <= end);
        assert(row.end - row.start == width <= limit);
    }
}

// The overlap may finish a row, never authorize a new row on the next page.
fn batch(chunk: &Range<usize>, first: usize, last: usize, i: usize, width: usize, paged: bool)
    requires first <= i <= last < usize::MAX, 0 < width <= 64,
{
    let view = bounds::window(chunk, first..last+1, width, paged);
    let a = bounds::row(chunk, first, width);
    let b = bounds::row(chunk, last, width);
    let row = bounds::row(chunk, i, width);
    proof {
        product(first as int, i as int, width as int);
        product(i as int, last as int, width as int);
        product(last as int, last as int, width as int);
        assert(view is Some <==> a is Some && b is Some &&
            (!paged || a->Some_0.start / 4096 == b->Some_0.start / 4096));
    }
    if let Some(view) = view {
        let row = row.unwrap();
        assert(view.start == a->Some_0.start && view.end == b->Some_0.end);
        assert(view.start <= row.start < row.end <= view.end <= chunk.end);
        assert(row.start - view.start == (i-first)*width) by (nonlinear_arith)
            requires row.start == chunk.start + i*width, view.start == chunk.start + first*width;
        if paged {
            let limit = bounds::record_limit(view.start);
            assert(view.start / 4096 == row.start / 4096);
            assert(view.end - view.start <= limit);
        }
    }
}
}
