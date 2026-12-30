//! F36: complete index extension scan.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
use sections::{Failure, length, read, tag};
use vstd::prelude::*;

verus! {
// A truncated payload takes precedence even for an unknown mandatory tag.
fn refusal(input: &[u8], body: usize)
    requires 0 < input@.len() <= body,
        input@.len() < 8 || 8 + length(input@) > input@.len() ||
            (!dispatch::known(tag(input@)) && !(65 <= input@[0] <= 90)),
{
    let result = read(input, body);
    assert(result is Err);
    assert(result->Err_0 == Failure::Truncated <==>
        input@.len() < 8 || 8 + length(input@) > input@.len());
}

// Skipping an optional extension consumes its entire payload and no more.
fn optional(input: &[u8], body: usize)
    requires 8 <= input@.len() <= body, length(input@) <= input@.len() - 8,
        !dispatch::known(tag(input@)), 65 <= input@[0] <= 90,
{
    let result = read(input, body);
    let ghost tail = input@.skip(8 + length(input@));
    assert(match result {
        Ok(ref rows) => sections::parse(tail, body, Seq::empty()) == Ok(rows@),
        Err(e) => sections::parse(tail, body, Seq::empty()) == Err(e),
    });
}

// Two complete recognized headers retain both payloads, even across a
// duplicate. A partial third header invalidates the entire result.
fn pair(input: &[u8], body: usize)
    requires 8 <= input@.len() <= body, dispatch::known(tag(input@)),
        8 + length(input@) + 8 <= input@.len(),
        ({
            let tail = input@.skip(8 + length(input@));
            &&& dispatch::known(tag(tail))
            &&& 8 + length(tail) <= tail.len() < 16 + length(tail)
        }),
{
    let result = read(input, body);
    proof {
        let tail = input@.skip(8 + length(input@));
        reveal_with_fuel(sections::parse, 3);
        if tail.len() == 8 + length(tail) {
            assert(result is Ok);
            let rows = (result->Ok_0)@;
            assert(rows.len() == 2);
            assert(rows[0].tag == tag(input@) && rows[1].tag == tag(tail));
            assert(rows[0].payload.start == body - input@.len() + 8);
            assert(rows[0].payload.end == body - tail.len());
            assert(rows[1].payload.start == body - tail.len() + 8 && rows[1].payload.end == body);
        } else {
            assert(result is Err && result->Err_0 == Failure::Truncated);
        }
    }
}

fn lookup(input: &[u8], body: usize, key: &[u8; 4])
    requires input@.len() <= body,
{
    let Ok(rows) = read(input, body) else { return };
    let Some(row) = dispatch::first(rows.as_slice(), key) else { return };
    assert(body - input@.len() + 8 <= row.payload.start <= row.payload.end <= body);
    assert(dispatch::known(row.tag) && dispatch::same(row.tag, *key));
}
}
