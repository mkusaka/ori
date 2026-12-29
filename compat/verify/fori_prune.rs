//! F02: loose duplicate eligibility and the distinct uses of pack verification.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune_packed/decision.rs"]
mod decision;

use decision::Verification;
use vstd::prelude::*;

verus! {
// Combine the two decisions for a candidate reaching the final pack check.
// Other caller guards can refuse deletion even when both checks succeed.
fn eligible(seconds: i64, expiry: u64, live: bool, state: Verification, unchanged: bool) -> (ret: bool)
    ensures ret == ((seconds <= expiry || live) && unchanged &&
        (state == Verification::Full || state == Verification::RepackOutput)),
{
    decision::candidate(seconds, expiry, || -> (marked: bool)
        ensures marked == live,
    { live }) && state.verified(|| -> (same: bool)
        ensures same == unchanged,
    { unchanged })
}

fn can_supply_bytes(state: Verification, checked: bool) -> (ret: bool)
    ensures ret == (state == Verification::Full || state == Verification::RepackSource ||
        (state == Verification::Prepared && checked)),
{
    state.source(|| -> (complete: bool)
        ensures complete == checked,
    { checked })
}
}
