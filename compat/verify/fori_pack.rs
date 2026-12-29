//! F08: the optional pack prefix survives, and only the last entry is the index.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/odb/src/receive/publish/order.rs"]
mod order;
use vstd::prelude::*;

verus! {
fn plan(pack: bool, ages: bool, reverse: bool) {
    let mut files = Vec::<(u8, u8)>::new();
    if pack { files.push((0, 10)); }
    let consume_ages = order::sidecars(&mut files, ages.then_some(1), || -> (p: u8)
        requires ages,
        ensures p == 11,
    { 11 }, reverse.then_some(2), 12, 3, || -> (p: u8)
        ensures p == 13,
    { 13 });
    assert(consume_ages == ages);
    assert(files@.len() == (pack as int) + (ages as int) + (reverse as int) + 1);
    assert(pack ==> files@[0] == (0, 10));
    assert(consume_ages ==> files@[pack as int] == (1, 11));
    assert(reverse ==> files@[files@.len() - 2] == (2, 12));
    assert(files@.last() == (3, 13));
}

fn permission<E: Copy>(published: bool, explicit: bool, output: Result<bool, E>, canonical: Result<bool, E>) {
    let wait = order::wait(published, || -> (v: Result<bool, E>)
        requires !published,
        ensures v == output,
    { output });
    let keep = order::keep(explicit, published, || -> (v: Result<bool, E>)
        requires !explicit, published,
        ensures v == output,
    { output }, || -> (v: Result<bool, E>)
        requires !explicit, published, output == Ok(false),
        ensures v == canonical,
    { canonical });
    assert(wait == Ok(true) <==> !published && output == Ok(false));
    assert(keep == Ok(true) <==> explicit || (published && output == Ok(false) && canonical == Ok(false)));
    assert(!explicit && wait == Ok(true) ==> keep == Ok(false));
    assert(!published && output is Err ==> wait == output);
    assert(!explicit && published && output is Err ==> keep == output);
    assert(!explicit && published && output == Ok(false) && canonical is Err ==> keep == canonical);
}
}
