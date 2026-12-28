//! Order of effects for ordinary files transactions. The cursors in the
//! contracts count updates visited, including those needing no action.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
pub(super) trait Prepare {
    type Error;
    fn stage(&mut self) -> Result<(), Self::Error>;
    fn count(&self) -> usize;
    fn release(&mut self, index: usize);
    fn close(&mut self);
}

#[cfg(verus_only)]
verus! {
pub trait Prepare {
    type Error;
    spec fn total(&self) -> nat;
    spec fn released(&self) -> nat;
    // One use per update, even if several uses refer to one shared lock.
    spec fn held(&self) -> Set<int>;
    spec fn packed_locked(&self) -> bool;
    spec fn closed(&self) -> bool;
    spec fn published(&self) -> nat;
    fn stage(&mut self) -> Result<(), Self::Error>
        ensures final(self).released() == 0, final(self).published() == old(self).published(),
            forall|k: int| final(self).held().contains(k) ==> 0 <= k < final(self).total();
    fn count(&self) -> (n: usize) ensures n == self.total();
    fn release(&mut self, index: usize)
        requires index == old(self).released(), index < old(self).total(),
        ensures final(self).released() == index + 1, final(self).total() == old(self).total(),
            final(self).published() == old(self).published(), final(self).held() == old(self).held().remove(index as int);
    fn close(&mut self)
        requires old(self).released() == old(self).total(), old(self).held().is_empty(),
        ensures !final(self).packed_locked(), final(self).held() == old(self).held(),
            final(self).closed(), final(self).published() == old(self).published();
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures final(tx).published() == old(tx).published(), ret.is_err() ==> final(tx).closed(),
        ret.is_err() ==> final(tx).held().is_empty() && !final(tx).packed_locked(),
))]
pub(super) fn prepare<T: Prepare>(tx: &mut T) -> Result<(), T::Error> {
    if let Err(e) = tx.stage() {
        cleanup(tx);
        return Err(e);
    }
    Ok(())
}

#[cfg_attr(verus_only, verus_spec(
    requires old(tx).released() == 0,
        forall|k: int| old(tx).held().contains(k) ==> 0 <= k < old(tx).total(),
    ensures final(tx).held().is_empty(), !final(tx).packed_locked(), final(tx).closed(), final(tx).published() == old(tx).published(),
))]
pub(super) fn cleanup<T: Prepare>(tx: &mut T) {
    let n = tx.count();
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= n, n == tx.total(), i == tx.released(), tx.published() == old(tx).published(),
            forall|k: int| tx.held().contains(k) ==> i <= k < n,
        decreases n - i,
    ))]
    while i < n {
        tx.release(i);
        i += 1;
    }
    tx.close();
}

#[cfg(not(verus_only))]
pub(super) trait Finish {
    type Error;
    fn update(&mut self, index: usize, symlinks: bool) -> Result<(), Self::Error>;
    fn delete_reflogs(&mut self);
    fn packed(&mut self) -> Result<(), Self::Error>;
    fn count(&self) -> usize;
    fn loose(&mut self, index: usize) -> Result<(), Self::Error>;
}

#[cfg(verus_only)]
verus! {
pub trait Finish {
    type Error;
    spec fn updated(&self) -> nat;
    spec fn logs_done(&self) -> bool;
    fn update(&mut self, index: usize, symlinks: bool) -> (r: Result<(), Self::Error>)
        requires index == old(self).updated(), index < old(self).total(),
        ensures final(self).total() == old(self).total(),
            r.is_ok() ==> final(self).updated() == index + 1;
    fn delete_reflogs(&mut self)
        requires old(self).updated() == old(self).total(),
        ensures final(self).logs_done(), final(self).total() == old(self).total();
    spec fn safe(&self) -> bool;
    spec fn total(&self) -> nat;
    spec fn visited(&self) -> nat;
    fn packed(&mut self) -> (r: Result<(), Self::Error>)
        requires old(self).logs_done(),
        ensures r.is_ok() ==> final(self).safe(), final(self).visited() == 0,
            final(self).total() == old(self).total();
    fn count(&self) -> (n: usize) ensures n == self.total();
    fn loose(&mut self, index: usize) -> (r: Result<(), Self::Error>)
        requires old(self).safe(), index == old(self).visited(), index < old(self).total(),
        ensures final(self).safe(), final(self).total() == old(self).total(),
            r.is_ok() ==> final(self).visited() == index + 1;
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires old(tx).updated() == 0,
    ensures ret.is_ok() ==> final(tx).safe() && final(tx).visited() == old(tx).total(),
))]
pub(super) fn finish<T: Finish>(tx: &mut T, symlinks: bool) -> Result<(), T::Error> {
    // Perform updates first so live commits remain referenced.
    let n = tx.count();
    let mut j = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant j <= n, n == tx.total(), n == old(tx).total(), j == tx.updated(),
        decreases n - j,
    ))]
    while j < n {
        tx.update(j, symlinks)?;
        j += 1;
    }
    tx.delete_reflogs();
    // Retain the packed lock until after visiting the loose versions.
    tx.packed()?;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant tx.safe(), i <= n, n == tx.total(), n == old(tx).total(), i == tx.visited(),
        decreases n - i,
    ))]
    while i < n {
        tx.loose(i)?;
        i += 1;
    }
    Ok(())
}
