//! F226: a failed read or incompatible type cannot admit an object to the walk.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune/walk.rs"]
mod walk;

use vstd::prelude::*;

verus! {
fn admission(expected: u8, read: Result<u8, u8>, wrong_type: u8) -> (ret: Result<(), u8>)
    ensures ret == match read {
        Err(error) => Err(error),
        Ok(actual) => if actual == expected { Ok(()) } else { Err(wrong_type) },
    },
{
    walk::checked_kind(expected, read, || -> (error: u8) ensures error == wrong_type { wrong_type })
}
}
