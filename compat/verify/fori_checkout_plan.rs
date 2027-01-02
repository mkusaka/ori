#![allow(dead_code)]
#![feature(proc_macro_hygiene)]

#[path = "../../crates/fori/work/src/checkout/decision.rs"]
mod decision;
#[path = "../../crates/fori/work/src/checkout/order.rs"]
mod order;
#[path = "../../crates/fori/work/src/checkout/plan.rs"]
mod plan;

use order::{Disk, Mode, Refusal};
use plan::{removals_from, removes, writes, writes_from};
use vstd::prelude::*;

verus! {

fn replace<P: Copy, T: Copy>(
    removals: &mut Vec<P>, files: &mut Vec<(P, T)>, path: P,
    mode: Mode, disk: Disk, same: bool, next: Option<T>, rows: Ghost<Seq<(P, Disk, Option<T>)>>,
) -> (ret: Result<bool, Refusal>)
    requires removals_from(rows@, old(removals)@, mode), writes_from(rows@, old(files)@, mode),
    ensures
        ret != Ok(true) || mode is IndexOnly ==> final(removals)@ == old(removals)@ && final(files)@ == old(files)@,
        ret == Ok(true) && !(mode is IndexOnly) ==> {
            let new = rows@.push((path, disk, next));
            removals_from(new, final(removals)@, mode) && writes_from(new, final(files)@, mode)
        },
{
    let ret = order::admit(mode, disk, false, same, next.is_some());
    if matches!(ret, Ok(true)) && !matches!(mode, Mode::IndexOnly) {
        plan::record(removals, files, path, disk, next, Ghost(mode), rows);
    }
    ret
}

// With distinct path keys, a kept key has no admitted replacement row.
proof fn kept<P, T>(rows: Seq<(P, Disk, Option<T>)>, removals: Seq<P>, files: Seq<(P, T)>, mode: Mode, path: P)
    requires
        forall|j: int| 0 <= j < rows.len() ==> (#[trigger] rows[j]).0 != path,
        removals_from(rows, removals, mode), writes_from(rows, files, mode),
    ensures
        forall|i: int| 0 <= i < removals.len() ==> #[trigger] removals[i] != path,
        forall|i: int| 0 <= i < files.len() ==> (#[trigger] files[i]).0 != path,
{
    assert forall|i: int| 0 <= i < removals.len() implies #[trigger] removals[i] != path by {
        assert(removes(rows, removals[i], mode));
    }
    assert forall|i: int| 0 <= i < files.len() implies (#[trigger] files[i]).0 != path by {
        assert(writes(rows, files[i], mode));
    }
}

}
