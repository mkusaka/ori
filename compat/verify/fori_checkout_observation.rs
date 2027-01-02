#![allow(dead_code)]
#![feature(proc_macro_hygiene)]

#[path = "../../crates/fori/work/src/checkout/decision.rs"]
mod decision;
#[path = "../../crates/fori/work/src/checkout/order.rs"]
mod order;
#[path = "../../crates/fori/work/src/checkout/plan.rs"]
mod plan;

use decision::Trees;
use order::{Disk, Mode, Refusal, allowed};
use vstd::prelude::*;

verus! {

fn observe(trees: Trees<u64>, index: Option<u64>, target: Option<u64>, mode: Mode, disk: Disk)
    -> (ret: Result<Option<Option<u64>>, Refusal>)
    ensures
        ret is Ok && ret->Ok_0 is Some ==> !(mode is IndexOnly) && allowed(mode, disk),
        mode is Protect && (disk is Modified || disk is Untracked) ==> !(ret is Ok && ret->Ok_0 is Some),
        mode == (Mode::Protect { overwrite_ignored: false }) && disk is Ignored ==> !(ret is Ok && ret->Ok_0 is Some),
{
    let same = |a: Option<u64>, b: Option<u64>| -> (r: bool) ensures r <==> a == b {
        match (a, b) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            _ => false,
        }
    };
    let change = decision::decide(trees, index, target, mode, disk, same)?;
    Ok(plan::worktree(mode, change))
}

}
