//! F230: the saved object, its receipt, and the captured path are independent.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/stash/cleanup.rs"]
mod cleanup;

use vstd::prelude::*;

verus! {
fn cleanup_path(stored: bool, referenced: bool, captured: u64, live: u64, replacement: u64) -> (out: u64)
    ensures out == if stored && referenced && live == captured { replacement } else { live },
{
    match cleanup::ready(
        if stored { Ok(()) } else { Err(1u8) },
        if referenced { Ok(()) } else { Err(2) },
        if live == captured { Ok(()) } else { Err(3) },
    ) {
        Ok(()) => replacement,
        Err(_) => live,
    }
}
}
