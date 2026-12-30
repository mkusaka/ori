//! Route a comparison edit to its original slot and delta stream.
use super::{slot, walk::Edit};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Row<T> {
    Skip,
    Add(T),
    Replace(T),
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn marked(before: Seq<u64>, after: Seq<u64>, pos: usize) -> bool {
        &&& after.len() == pos / 64 + 1
        &&& forall|i: int| 0 <= i < pos / 64 ==> #[trigger] after[i] ==
            if i < before.len() { before[i] } else { 0u64 }
        &&& after.last() == ((if pos / 64 < before.len() { before.last() } else { 0u64 }) |
            (1u64 << (pos % 64)))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires match edit {
        Edit::Delete(i) => old(deleted)@.len() <= i / 64 + 1,
        Edit::Match(i, a, b) => old(replaced)@.len() <= i / 64 + 1 && changed.requires((a, b)),
        Edit::Add(_) => true,
    },
    ensures ret is Some, ({
        let d = old(deleted)@;
        let r = old(replaced)@;
        let x = final(deleted)@;
        let y = final(replaced)@;
        match edit {
            Edit::Delete(i) => marked(d, x, i) && y == r && ret == Some(Row::Skip),
            Edit::Add(b) => x == d && y == r && ret == Some(Row::Add(b)),
            Edit::Match(i, a, b) => x == d && (
                (changed.ensures((a, b), true) && marked(r, y, i) && ret == Some(Row::Replace(b))) ||
                (changed.ensures((a, b), false) && y == r && ret == Some(Row::Skip))
            ),
        }
    }),
))]
#[inline(always)]
pub(super) fn route<T: Copy>(
    deleted: &mut Vec<u64>,
    replaced: &mut Vec<u64>,
    edit: Edit<T>,
    changed: impl FnOnce(T, T) -> bool,
) -> Option<Row<T>> {
    match edit {
        Edit::Add(entry) => Some(Row::Add(entry)),
        Edit::Delete(pos) => {
            slot::mark(deleted, pos)?;
            Some(Row::Skip)
        }
        Edit::Match(pos, before, entry) => {
            if changed(before, entry) {
                slot::mark(replaced, pos)?;
                Some(Row::Replace(entry))
            } else {
                Some(Row::Skip)
            }
        }
    }
}
