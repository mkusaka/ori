//! Later extension headers cannot replace previously recorded ranges.
use super::{dispatch, dispatch::Extension, sections};
use vstd::prelude::*;

verus! {
pub(super) proof fn retained(prefix: Seq<Extension>, result: Seq<Extension>, s: Seq<u8>, body: usize)
    requires sections::parse(s, body, prefix) == Ok(result),
    ensures prefix.len() <= result.len(),
        forall|j: int| 0 <= j < prefix.len() ==> #[trigger] result[j] == prefix[j],
    decreases s.len(),
{
    reveal_with_fuel(sections::parse, 2);
    if s.len() > 0 {
        let tag = sections::tag(s);
        let start = body - s.len() + 8;
        let row = Extension { tag, payload: start as usize..(start + sections::length(s)) as usize };
        let next = if dispatch::known(tag) { prefix.push(row) } else { prefix };
        retained(next, result, s.skip(8 + sections::length(s)), body);
        assert forall|j: int| 0 <= j < prefix.len() implies #[trigger] result[j] == prefix[j] by {
            assert(next[j] == prefix[j]);
        }
    }
}
}
