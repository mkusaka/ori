//! F221–F223: eligibility on observations, not filesystem operations.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/deletion.rs"]
mod deletion;

use deletion::TemporaryKind;
use vstd::prelude::*;

verus! {
// remove_temporary_files + prune_tmp_file: a tmp_ entry at or below the cutoff.
// This client keeps disabled expiry, protected staging areas and unsafe files.
fn temporary(cutoff: u64, old: bool, kind: TemporaryKind) -> (ret: bool)
    ensures
        cutoff == 0 || !old ==> !ret,
        cutoff > 0 && old ==> match kind {
            TemporaryKind::Staging { owned } => ret != owned,
            TemporaryKind::Other { regular, links, size, reserved } =>
                ret == !(reserved || !regular || links != 1 || size > 16_777_216),
        },
{
    deletion::temporary(cutoff, old, kind)
}

// delete_branches + check_branch_commit: the caller supplies ancestry against
// upstream or HEAD. Expected-old equality follows update-ref's old-value rule.
fn branch(occupied: bool, same: bool, merge: Option<bool>) -> (ret: bool)
    ensures ret == (if occupied || !same { false } else { merge == None || merge == Some(true) }),
{
    assert(merge == None || merge == Some(true) || merge == Some(false)) by {
        match merge { None => (), Some(true) => (), Some(false) => () };
    }
    deletion::branch(occupied, same, merge)
}

// should_prune_worktree, restricted to unlocked, verified registrations with
// a readable backlink: only a missing target with no index or an old index.
fn registration(missing: bool, index: Option<bool>) -> (ret: bool)
    ensures ret == (if missing { index == None || index == Some(true) } else { false }),
{
    deletion::registration(missing, index)
}
}
