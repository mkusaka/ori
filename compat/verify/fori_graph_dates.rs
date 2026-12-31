//! Commit-graph generation and corrected-date round trips at the decoded word boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/history/src/graph/parents.rs"]
mod parents;
#[path = "../../crates/fori/history/src/graph/dates.rs"]
mod dates;
mod graph_generation;
mod graph_frames;
mod graph_path;
mod graph_overflow;
use vstd::prelude::*;

verus! {
// CDAT's high word also holds the two most significant bits of the time.
fn fields(depth: u32, stamp: u64) -> (pair: (u64,u64))
    requires depth < 0x4000_0000,
    ensures pair.0 == stamp % 0x4_0000_0000, pair.1 == depth,
{
    let packed = dates::pack(depth, stamp);
    let time = dates::time(packed);
    let level = dates::level(packed);
    assert(level == (packed / 0x1_0000_0000) / 4);
    (time,level)
}

// A GDO2 diagnostic must agree with the actual byte-range check, including
// an incomplete last word. Direct offsets require no overflow storage.
fn diagnose(start: usize, end: usize, word: u32) -> (bad: bool)
    requires start <= end,
    ensures bad == (word >= 0x8000_0000 && start + 8*(word-0x8000_0000+1) > end),
{
    let bad = dates::missing(word,end-start);
    if let Some(i) = dates::index(word) {
        let span = bounds::row(&(start..end),i,8);
        assert(bad == span.is_none());
        if let Some(range) = span {
            assert(range.start == start + 8*(word-0x8000_0000));
            assert(range.end == range.start+8);
        }
    } else { assert(!bad); }
    bad
}

fn read(stamp: u64, word: u32, overflow: &[u64]) -> (date: Option<u64>)
    ensures word < 0x8000_0000 ==> date == dates::sum(stamp,word as u64),
        word >= 0x8000_0000 ==> date == if word-0x8000_0000 < overflow@.len() {
            dates::sum(stamp,overflow@[word-0x8000_0000])
        } else { None },
{
    let get = |i: usize| -> (r: Option<u64>)
        requires word >= 0x8000_0000, i == word-0x8000_0000,
        ensures r == if i < overflow@.len() { Some(overflow@[i as int]) } else { None },
    { if i < overflow.len() { Some(overflow[i]) } else { None } };
    dates::corrected(stamp,word,get)
}

// The cursor measures bytes remaining before this write, not after it.
fn emit(stamp: u64, date: u64, total: usize, wide: &mut Vec<u64>) -> (word: u32)
    requires old(wide)@.len() <= total < 0x8000_0000, total*8 <= usize::MAX,
        date >= stamp % 0x4_0000_0000,
        date - stamp % 0x4_0000_0000 >= 0x8000_0000 ==> old(wide)@.len() < total,
    ensures ({
        let d = date - stamp % 0x4_0000_0000;
        if d < 0x8000_0000 {
            word == d && final(wide)@ == old(wide)@
        } else {
            word == 0x8000_0000 + old(wide)@.len() && final(wide)@ == old(wide)@.push(d as u64)
        }
    }),
{
    let delta = dates::offset(stamp,date).unwrap();
    if dates::indirect(delta) {
        let remaining = (total-wide.len())*8;
        let pointer = dates::pointer(total,remaining).unwrap();
        wide.push(delta);
        pointer
    } else { delta as u32 }
}

// Any later overflow writes may extend the table without changing a previous row.
fn check(depth: u32, stamp: u64, date: u64, total: usize, mut wide: Vec<u64>, suffix: &[u64])
    -> (result: Option<u64>)
    requires depth < 0x4000_0000, total < 0x8000_0000, total*8 <= usize::MAX,
        date >= stamp % 0x4_0000_0000,
        total == wide@.len() + suffix@.len() + if date - stamp % 0x4_0000_0000 >= 0x8000_0000 { 1int } else { 0int },
    ensures result == Some(date),
{
    let (time,level) = fields(depth,stamp);
    assert(level == depth);
    let ghost before = wide@;
    let word = emit(stamp,date,total,&mut wide);
    wide.extend_from_slice(suffix);
    assert(wide@.len() == total);
    let bad = diagnose(0,total*8,word);
    assert(!bad);
    if word >= 0x8000_0000 {
        assert(wide@[before.len() as int] == date-time);
    }
    read(time,word,&wide)
}
}
