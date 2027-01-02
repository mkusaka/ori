#![allow(dead_code)]

#[path = "../../crates/fori/diff/src/merge/select.rs"]
mod select;

use vstd::prelude::*;

verus! {

fn choices(stages: [Option<u64>; 3]) -> (result: Option<Option<u64>>)
    ensures result == Some(None) ==> stages@[1] is None || stages@[2] is None,
        result is None ==> stages@[1] != stages@[2] && stages@[0] != stages@[1] && stages@[0] != stages@[2],
{
    select::select(stages, |a: Option<u64>, b: Option<u64>| -> (ret: bool)
        ensures ret <==> a == b
    {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    })
}

}
