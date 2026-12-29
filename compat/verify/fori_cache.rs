//! F12: invalidate one TREE level and validate a directory's cached row count.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/cache/decision.rs"]
mod decision;
use vstd::prelude::*;

verus! {
fn remove_directory(children: &mut Vec<u64>, row: usize)
    requires row < old(children)@.len(),
    ensures
        final(children)@.len() + 1 == old(children)@.len(),
        forall|i: int| 0 <= i < row ==> #[trigger] final(children)@[i] == old(children)@[i],
        forall|i: int| row <= i < final(children)@.len() ==> #[trigger] final(children)@[i] == old(children)@[i + 1],
{
    let mut valid = Some(1u64);
    let next = decision::invalidate(&mut valid, children, |_rows: &[u64]| -> (v: Option<(usize, Option<u8>)>)
        ensures v == Some((row, None)),
    { Some((row, None)) });
    assert(valid is None && next is None);
}

fn nested_edit(children: &mut Vec<u64>, row: Option<usize>, suffix: &[u8])
    requires row is Some ==> row->Some_0 < old(children)@.len(),
    ensures final(children)@ == old(children)@,
{
    let mut valid = Some(1u64);
    let next = decision::invalidate(&mut valid, children, |_rows: &[u64]| -> (v: Option<(usize, Option<&[u8]>)>)
        ensures v == match row { Some(i) => Some((i, Some(suffix))), None => None },
    { match row { Some(i) => Some((i, Some(suffix))), None => None } });
    assert(valid is None);
    assert(row is None ==> next is None);
    assert(row is Some ==> next == Some((row->Some_0, suffix)));
}

// The caller starts at the first row of a contiguous directory run [first, past).
fn directory(first: usize, past: usize, total: usize, count: usize)
    requires first <= past <= total,
{
    let reuse = decision::covers(first, count, total, |row: usize| -> (answer: Result<bool, ()>)
        requires first <= row < total,
        ensures answer == Ok(row < past),
    { Ok(row < past) });
    assert(reuse == Ok(count > 0 && first as int + count as int == past));
}

fn boundary_errors(first: usize, count: usize, total: usize, last: Result<bool, u8>, next: Result<bool, u8>)
    requires count > 0, first as int + (count as int) < total,
{
    let end = first + count;
    let reuse = decision::covers(first, count, total, |row: usize| -> (answer: Result<bool, u8>)
        requires row == end - 1 || (row == end && last == Ok(true)),
        ensures answer == if row == end - 1 { last } else { next },
    { if row == end - 1 { last } else { next } });
    assert(last is Err ==> reuse == last);
    assert(last == Ok(false) ==> reuse == Ok(false));
    assert(last == Ok(true) && next is Err ==> reuse == next);
}
}
