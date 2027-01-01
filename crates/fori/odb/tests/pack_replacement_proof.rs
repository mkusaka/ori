//! Verify the production adoption gate. The model covers a completed file
//! barrier; a file barrier does not flush the containing directory entry.
#![forbid(unsafe_code)]
#![cfg(verus_only)]
#![feature(proc_macro_hygiene)]

#[path = "../src/receive/publish/order.rs"]
mod order;
#[path = "../../commands/src/repack/retirement.rs"]
mod retirement;

use vstd::prelude::*;

verus! {

/// The selected inode, not another inode holding equal bytes, must be flushed.
fn adopted(old: u64, selected: u64, flushed_inode: u64, current: bool) -> (r: Result<u64, u64>)
    ensures
        flushed_inode != selected || !current ==> r == Err(old),
        flushed_inode == selected && current ==> r == Ok(selected),
{
    order::after_replacement(
        old,
        |draft: &u64| -> (out: Result<u64, u64>)
            ensures out == if flushed_inode == selected && current { Ok(selected) } else { Err(*draft) },
        { if flushed_inode == selected && current { Ok(selected) } else { Err(*draft) } },
        |_draft: u64| -> (out: Result<(), u64>) ensures out == Ok(()) { Ok(()) },
    )
}

// install_index_files must return before ReplacementProof::current can
// certify a different pack. The entry's durability is a separate assumption.
fn retire(old: u64, selected: u64, flushed_inode: u64, current: bool, entry_kept: bool)
    -> (survives: bool)
    ensures entry_kept ==> survives,
{
    let ready = adopted(old, selected, flushed_inode, current).is_ok();
    let remove = retirement::replacement(old == selected, || -> (ok: bool) ensures ok == ready { ready });
    !remove || (entry_kept && flushed_inode == selected && current)
}

} // verus!
