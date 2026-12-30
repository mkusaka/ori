//! Directory hits use stored row ranges. A table insertion index is not a row index.
use super::stack::Directory;
use std::ops::Range;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn hit(dirs: Seq<Directory>, found: Result<usize, usize>) -> bool {
        found is Ok && found->Ok_0 < dirs.len()
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        !hit(dirs@, found) ==> lower.requires(()),
        !hit(dirs@, found) && dirs@.len() == 0 ==> forall|at: usize|
            #[trigger] lower.ensures((), at) ==> width.requires((at,)),
        !hit(dirs@, found) && dirs@.len() == 0 ==> forall|at: usize, n: usize|
            lower.ensures((), at) && #[trigger] width.ensures((at,), n) ==> at + n <= usize::MAX,
    ensures
        hit(dirs@, found) ==> {
            let d = dirs@[found->Ok_0 as int];
            ret.start == d.first && ret.end == d.end
        },
        !hit(dirs@, found) ==> lower.ensures((), ret.start) &&
            (if dirs@.len() == 0 { ret.start <= ret.end && width.ensures((ret.start,), (ret.end - ret.start) as usize) }
             else { ret.end == ret.start }),
))]
#[inline]
pub(super) fn range(
    dirs: &[Directory],
    found: Result<usize, usize>,
    lower: impl FnOnce() -> usize,
    width: impl FnOnce(usize) -> usize,
) -> Range<usize> {
    let record = match found {
        Ok(i) => dirs.get(i),
        Err(_) => None,
    };
    if let Some(d) = record {
        return d.first as usize..d.end as usize;
    }
    let at = lower();
    if dirs.is_empty() {
        return at..at + width(at);
    }
    at..at
}
