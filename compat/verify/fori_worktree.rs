//! F04: worktree registration identity, pending pins, and lock override.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/effects/registration/ownership.rs"]
mod ownership;

use vstd::prelude::*;

verus! {
// A lock override is not a substitute for the registration's own directory pin.
fn permits<E: Copy>(path: Result<(u64, u64), E>, pin: Result<(u64, u64), E>,
                    force: u8, locked: Result<bool, E>) -> (ret: Result<bool, E>)
    ensures
        (ret == Ok(true)) == (path is Ok && path == pin && (force >= 2 || locked == Ok(false))),
        path is Ok && path == pin && force < 2 && locked is Err ==> ret == locked,
{
    let unchanged = ownership::same(&path, &pin, |pair: &(u64, u64)| -> (id: (u64, u64))
        ensures id == *pair,
    { *pair });
    Ok(unchanged && !ownership::blocked(force, || -> (answer: Result<bool, E>)
        ensures answer == locked,
    { locked })?)
}

fn all_pins(registration: bool, root: bool, lock: bool, link: bool) -> (ret: bool)
    ensures ret == (registration && root && lock && link),
{
    ownership::pending(registration, || -> (r: bool)
        ensures r == root,
    { root }, || -> (l: bool)
        ensures l == lock,
    { lock }, || -> (g: bool)
        ensures g == link,
    { link })
}
}
