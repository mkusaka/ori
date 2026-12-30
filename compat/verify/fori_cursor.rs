//! F24: index cursor transitions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/cursor.rs"]
mod cursor;
use vstd::prelude::*;

verus! {
fn step(pos: &mut usize, count: usize, answer: Result<u64, u8>) -> (ret: Result<Option<u64>, u8>)
    requires *old(pos) <= count,
    ensures *final(pos) <= count,
        *old(pos) == count ==> ret == Ok(None) && *final(pos) == count,
        *old(pos) < count ==> match answer {
            Ok(x) => ret == Ok(Some(x)) && *final(pos) == *old(pos) + 1,
            Err(e) => ret == Err(e) && *final(pos) == *old(pos),
        },
{
    let prior = *pos;
    cursor::advance(pos, count, |i: usize| -> (r: Result<u64, u8>)
        requires i == prior, i < count,
        ensures r == answer,
    { answer })
}

fn retry(start: usize, count: usize, target: usize, error: u8, value: u64)
    requires start <= count,
{
    let mut pos = start;
    if !cursor::seek(&mut pos, count, target) {
        assert(target > count && pos == start);
        return;
    }
    let failed = step(&mut pos, count, Err(error));
    assert(pos == target);
    let again = step(&mut pos, count, Ok(value));
    if target == count {
        assert(failed == Ok(None) && again == Ok(None) && pos == count);
    } else {
        assert(failed == Err(error) && again == Ok(Some(value)) && pos == target + 1);
    }
}

fn matching(actual: u8, stage: u8, equal: bool) -> (ret: bool)
    ensures ret == (equal && actual == stage),
{
    cursor::exact(actual, stage, || -> (r: bool)
        requires actual == stage,
        ensures r == equal,
    { equal })
}

// Assume the caller selected the lower bound and supplied the path comparison.
fn candidate(at: usize, count: usize, actual: u8, stage: u8, equal: bool, id: u64)
    requires at <= count,
{
    let mut pos = at;
    let read = step(&mut pos, count, Ok(id));
    let found = match read {
        Ok(Some(value)) if matching(actual, stage, equal) => Some(value),
        _ => None,
    };
    assert(found == if at < count && equal && actual == stage { Some(id) } else { None });
    assert(pos == if at == count { count as int } else { at + 1 });
}

// A replacement prefix ends exactly where the additions cursor starts.
fn split(count: usize, replacements: usize, ordinal: usize)
    requires ordinal <= replacements <= count,
{
    let mut additions = 0usize;
    let valid = cursor::seek(&mut additions, count, replacements);
    assert(valid);
    let mut changes = ordinal;
    if ordinal < replacements {
        let row = step(&mut changes, count, Ok(1));
        assert(row == Ok(Some(1)) && changes <= additions);
    }
    let next = step(&mut additions, count, Ok(2));
    assert(next == if replacements < count { Ok(Some(2u64)) } else { Ok(None) });
    assert(changes <= replacements <= additions <= count);
}
}
