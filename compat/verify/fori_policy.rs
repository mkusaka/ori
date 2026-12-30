//! F39: split writer admission and base selection.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/policy.rs"]
mod policy;
use vstd::prelude::*;

verus! {
fn admission(linked: bool, sparse: bool, null: bool) {
    let ok = policy::plain(linked,
        || -> (r: bool) requires !linked, ensures r == sparse, { sparse },
        || -> (r: bool) requires !linked && !sparse, ensures r == null, { null });
    assert(ok <==> !linked && !sparse && !null);
}

fn decide(base: Option<u64>, rows: usize, percent: u8, added: u32, error: Option<u8>) -> (r: Result<Option<u64>, u8>)
    requires rows <= u32::MAX, percent <= 100,
    ensures r == if percent == 0 || base is None { Ok(None) }
        else if error is Some { Err(error->Some_0) }
        else if added * 100 <= rows * percent { Ok(base) } else { Ok(None) },
{
    policy::select(base, rows, percent, |id: u64| -> (result: Result<(u64, u32), u8>)
        requires percent > 0 && base == Some(id),
        ensures result == match error { Some(e) => Err(e), None => Ok((id, added)) },
    { match error { Some(e) => Err(e), None => Ok((id, added)) } })
}

// A full reuse threshold cannot bypass admission. Conversely a forced fresh
// base does not inspect or depend on the discarded candidate.
fn candidate(id: u64, linked: bool, sparse: bool, null: bool, percent: u8)
    requires percent <= 100,
{
    let result = policy::select(Some(id), 0, percent, |base: u64| -> (r: Result<(u64, u32), ()>)
        requires percent != 0 && base == id,
        ensures r == if linked || sparse || null { Err(()) } else { Ok((id, 0)) },
    {
        if !policy::plain(linked,
            || -> (r: bool) ensures r == sparse, { sparse },
            || -> (r: bool) ensures r == null, { null }) {
            return Err(());
        }
        Ok((base, 0))
    });
    assert(result == Ok(None) <==> percent == 0);
    assert(result is Err <==> percent != 0 && (linked || sparse || null));
    assert(result == Ok(Some(id)) <==> percent != 0 && !linked && !sparse && !null);
}

fn endpoints(id: u64, rows: usize, added: u32)
    requires added <= rows <= u32::MAX,
{
    let zero = decide(Some(id), rows, 0, added, Some(1));
    assert(zero == Ok(None));
    let all = decide(Some(id), rows, 100, added, None);
    assert(all == Ok(Some(id)));
    let missing = decide(None, rows, 100, added, Some(1));
    assert(missing == Ok(None));
    let failed = decide(Some(id), rows, 100, added, Some(2));
    assert(failed == Err(2));
}

// The default 20% threshold counts new names, not the rest of the delta.
fn fifth(id: u64, rows: usize, added: u32, replacements: u32)
    requires rows <= u32::MAX, added + replacements <= rows,
{
    let result = decide(Some(id), rows, 20, added, None);
    assert(result == Ok(Some(id)) <==> added <= rows / 5);
    assert(added == 0 && replacements == rows ==> result == Ok(Some(id)));
}

fn monotone(id: u64, rows: usize, added: u32, low: u8, high: u8)
    requires rows <= u32::MAX, 0 < low <= high <= 100,
{
    let a = decide(Some(id), rows, low, added, None);
    let b = decide(Some(id), rows, high, added, None);
    assert(rows * low <= rows * high) by (nonlinear_arith) requires low <= high;
    assert(a == Ok(Some(id)) ==> b == a);
}

fn exact(id: u64, rows: usize, added: u32, percent: u8)
    requires rows <= u32::MAX, 0 < percent <= 100, added * 100 == rows * percent,
{
    let tied = decide(Some(id), rows, percent, added, None);
    assert(tied == Ok(Some(id)));
    if added < u32::MAX {
        let over = decide(Some(id), rows, percent, added + 1, None);
        assert(over == Ok(None));
    }
}
}
