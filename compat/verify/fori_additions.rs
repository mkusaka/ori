//! F64: ordered split-index additions and the pending boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/additions.rs"]
mod additions;
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/index/src/split/base.rs"]
mod base;
mod origins;
mod streaming;
mod merged_bytes;
mod expanded_envelope;
mod reparsed;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
use dispatch::Extension;
use forward::{copy, kept, stale};
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
mod varint_inverse;
mod merged_reader;
#[path = "../../crates/fori/index/src/layout/arena.rs"]
mod arena;
#[path = "../../crates/fori/index/src/layout/storage.rs"]
mod storage;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
#[path = "../../crates/fori/index/src/layout/components.rs"]
mod components;
#[path = "../../crates/fori/index/src/layout/prefix.rs"]
mod prefix;
use components::walk;
mod component_check;
mod row_validation;
#[path = "../../crates/fori/index/src/layout/header.rs"]
mod header;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/row.rs"]
mod row;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/split/forward.rs"]
mod forward;
#[path = "../../crates/fori/index/src/split/expand.rs"]
mod split_expand;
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
mod merged_monitor;
use flags::Flags;
use stat::StatData;
mod survivors;
use std::cmp::Ordering;
use vstd::prelude::*;
verus! {
type Rows = Vec<usize>;
type Key = (Ordering, u8);

fn read(i: usize) -> (r: Result<usize, usize>)
    ensures r == Ok(i),
{ Ok(i) }

fn collect(rows: Rows, i: usize) -> (r: Result<Rows, usize>)
    ensures r is Ok, (r->Ok_0)@ == rows@.push(i),
{
    let mut v = rows;
    v.push(i);
    Ok(v)
}

spec fn decision(keys: Seq<Key>, stage: u8, i: usize) -> Result<bool, usize> {
    if i >= keys.len() { Ok(true) } else {
        let (order, added) = keys[i as int];
        if order == Ordering::Equal && added == stage { Err(i) }
        else { Ok(order == Ordering::Less || order == Ordering::Equal && added < stage) }
    }
}

spec fn range(start: usize, end: usize) -> Seq<usize> {
    Seq::new((end - start) as nat, |i: int| (start + i) as usize)
}

#[verifier::prophetic]
spec fn exact<B: Fn(usize) -> Result<bool, usize>>(before: B, keys: Seq<Key>, stage: u8) -> bool {
    forall|i: usize, r: Result<bool, usize>| #[trigger] before.ensures((i,), r) ==> r == decision(keys, stage, i)
}

proof fn prefix<B: Fn(usize) -> Result<bool, usize>>(start: usize, end: usize,
    before: B, keys: Seq<Key>, stage: u8, initial: Rows, out: Rows)
    requires start <= end, exact(before, keys, stage),
        additions::sent(start, end, read, before, collect, initial, out),
    ensures out@ == initial@ + range(start, end),
        forall|i: usize| start <= i < end ==> #[trigger] decision(keys, stage, i) == Ok(true),
    decreases end,
{
    if start == end {
        assert(initial@ + range(start, end) =~= initial@);
    } else {
        let i = (end - 1) as usize;
        let (prior, row) = choose|v: Rows, row: usize|
            additions::sent(start, i, read, before, collect, initial, v) &&
            read.ensures((i,), Ok(row)) && before.ensures((row,), Ok(true)) &&
            #[trigger] collect.ensures((v, row), Ok(out));
        prefix(start, i, before, keys, stage, initial, prior);
        assert(row == i);
        assert(decision(keys, stage, i) == Ok(true));
        assert(out@ == prior@.push(i));
        assert(range(start, end) =~= range(start, i).push(i));
        assert(out@ =~= initial@ + range(start, end));
    }
}

proof fn duplicate<B: Fn(usize) -> Result<bool, usize>>(start: usize, i: usize,
    before: B, keys: Seq<Key>, stage: u8, initial: Rows, e: usize)
    requires start <= i, exact(before, keys, stage),
        additions::failed(start, i, read, before, collect, initial, e),
    ensures e == i, decision(keys, stage, i) == Err(i),
        forall|j: usize| start <= j < i ==> #[trigger] decision(keys, stage, j) == Ok(true),
{
    let prior = choose|v: Rows| #[trigger] additions::sent(start, i, read, before, collect, initial, v) && (
        (start < i && read.ensures((i,), Err(e))) || exists|row: usize|
            #[trigger] read.ensures((i,), Ok(row)) && (before.ensures((row,), Err(e)) ||
                (before.ensures((row,), Ok(true)) && collect.ensures((v, row), Err(e)))));
    prefix(start, i, before, keys, stage, initial, prior);
    assert(!read.ensures((i,), Err(e)));
    assert(!collect.ensures((prior, i), Err(e)));
    assert(before.ensures((i,), Err(e)));
}

fn step(keys: &[Key], stage: u8, pending: &mut additions::Pending<usize>, initial: Rows)
    -> (result: Result<Rows, usize>)
    requires additions::ready(*old(pending), keys.len(), read),
    ensures result is Ok ==> {
        let end = final(pending).pos;
        &&& old(pending).pos <= end <= keys.len() && additions::ready(*final(pending), keys.len(), read)
        &&& (result->Ok_0)@ == initial@ + range(old(pending).pos, end)
        &&& forall|i: usize| old(pending).pos <= i < end ==> #[trigger] decision(keys@, stage, i) == Ok(true)
        &&& end < keys.len() ==> decision(keys@, stage, end) == Ok(false)
    }, result is Err ==> {
        let e = result->Err_0;
        &&& old(pending).pos <= e < keys.len() && keys@[e as int] == (Ordering::Equal, stage)
        &&& forall|i: usize| old(pending).pos <= i < e ==> #[trigger] decision(keys@, stage, i) == Ok(true)
    },
{
    let start = pending.pos;
    let len = keys.len();
    let before = |i: usize| -> (r: Result<bool, usize>)
        ensures r == decision(keys@, stage, i),
    {
        if i >= keys.len() { Ok(true) } else {
            let (order, added) = keys[i];
            merge::addition_first(order, added, stage).ok_or(i)
        }
    };
    let result = additions::drain(pending, len, initial, read, before, collect);
    assert(exact(before, keys@, stage));
    let sent = match result {
        Err(e) => {
            proof {
                let i = choose|i: usize| start <= i < len &&
                    #[trigger] additions::failed(start, i, read, before, collect, initial, e);
                duplicate(start, i, before, keys@, stage, initial, e);
                assert(start <= e < len && keys@[e as int] == (Ordering::Equal, stage));
            }
            return Err(e);
        }
        Ok(sent) => sent,
    };
    proof {
        prefix(start, pending.pos, before, keys@, stage, initial, sent);
        if pending.pos < len {
            assert(pending.row == Some(pending.pos));
            assert(decision(keys@, stage, pending.pos) == Ok(false));
        }
    }
    Ok(sent)
}

fn finish(mut pending: additions::Pending<usize>, len: usize, sent: Rows) -> (out: Rows)
    requires additions::ready(pending, len, read),
    ensures out@ == sent@ + range(pending.pos, len),
{
    let stage = 0u8;
    let all = |_: usize| -> (r: Result<bool, usize>) ensures r == Ok(true), { Ok(true) };
    let mid = pending.pos;
    let tail = additions::drain(&mut pending, len, sent, read, all, collect);
    proof {
        assert(exact(all, Seq::empty(), stage));
        if tail is Err {
            let e = tail->Err_0;
            let i = choose|i: usize| mid <= i < len &&
                #[trigger] additions::failed(mid, i, read, all, collect, sent, e);
            duplicate(mid, i, all, Seq::empty(), stage, sent, e);
            assert(false);
        }
        let rows = tail->Ok_0;
        assert(pending.row is None && pending.pos == len);
        prefix(mid, len, all, Seq::empty(), stage, sent, rows);
    }
    tail.unwrap()
}

fn check(keys: &[Key], start: usize, stage: u8)
    requires start <= keys.len(),
{
    let len = keys.len();
    let mut pending = additions::load(start, len, read).unwrap();
    let Ok(sent) = step(keys, stage, &mut pending, Vec::new()) else { return; };
    let rows = finish(pending, len, sent);
    assert(rows@ =~= range(start, len));
}
}
