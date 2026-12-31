//! Source coordinates shared by the physical coverage and row replay proofs.
use super::cuts::Cut;
use vstd::prelude::*;

verus! {
pub(super) open spec fn untouched<T>(c: Seq<Cut<T>>, i: int, n: usize) -> bool
    decreases i,
{
    i <= 0 || (untouched(c, i-1, n) && !(c[i-1].range.start <= n < c[i-1].range.end))
}

pub(super) open spec fn ordered<T>(c: Seq<Cut<T>>, len: usize) -> bool {
    forall|i: int| 0 <= i < c.len() ==> {
        let cut = #[trigger] c[i];
        &&& cut.range.start <= cut.range.end <= len
        &&& cut.smudge ==> cut.range.end == cut.range.start + 1
        &&& i > 0 ==> c[i-1].range.start <= cut.range.start
    }
}
}
