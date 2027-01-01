//! Route observed roots without changing their order within either walk.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub(crate) enum Source {
    Reference,
    Head,
    LogOld,
    LogNew,
    Index,
    CacheTree,
    Operation,
    Recent,
    Kept,
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Roots<T> {
    pub(super) ordinary: Vec<T>,
    pub(super) operations: Vec<T>,
}

impl<T> Roots<T> {
    pub(super) fn empty() -> Self {
        Self { ordinary: Vec::new(), operations: Vec::new() }
    }

    // Operation-only reachability influences safety, not ordinary placement.
    #[cfg_attr(verus_only, verus_spec(
        ensures
            final(self).ordinary@ == if source is Operation { old(self).ordinary@ } else { old(self).ordinary@.push(id) },
            final(self).operations@ == if source is Operation { old(self).operations@.push(id) } else { old(self).operations@ },
    ))]
    pub(super) fn record(&mut self, source: Source, id: T) {
        if let Source::Operation = source {
            self.operations.push(id);
        } else {
            self.ordinary.push(id);
        }
    }

    // A failed scan can leave entries in the batch; never expose those entries.
    #[cfg_attr(verus_only, verus_spec(ret => ensures ret == match scan {
        Ok(()) => Ok(self), Err(error) => Err(error),
    },))]
    pub(super) fn finish<E>(self, scan: Result<(), E>) -> Result<Self, E> {
        scan?;
        Ok(self)
    }

    #[cfg_attr(verus_only, verus_spec(ret => ensures ret@ == self.ordinary@ + self.operations@,))]
    pub(super) fn into_all(mut self) -> Vec<T> {
        self.ordinary.append(&mut self.operations);
        self.ordinary
    }
}
