//! The prepared file replaces the old one in one operation, before cleanup.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
pub(super) trait Publication {
    type Error;
    fn replace(&mut self) -> Result<(), Self::Error>;
    fn cleanup(&mut self);
}

#[cfg(verus_only)]
verus! {
pub trait Publication {
    type Error;
    spec fn attempts(&self) -> nat;
    spec fn new_file(&self) -> bool;
    spec fn closed(&self) -> bool;
    fn replace(&mut self) -> (r: Result<(), Self::Error>)
        requires !old(self).closed(),
        ensures final(self).attempts() == old(self).attempts() + 1,
            final(self).new_file() == (old(self).new_file() || r.is_ok()), !final(self).closed();
    fn cleanup(&mut self)
        ensures final(self).attempts() == old(self).attempts(), final(self).closed(),
            final(self).new_file() == old(self).new_file();
}
}

#[cfg_attr(verus_only, verus_spec(r =>
    requires !old(tx).closed(), !old(tx).new_file(),
    ensures final(tx).attempts() == old(tx).attempts() + 1, final(tx).closed(),
        final(tx).new_file() == r.is_ok(),
))]
pub(super) fn finish<T: Publication>(tx: &mut T) -> Result<(), T::Error> {
    let result = tx.replace();
    tx.cleanup();
    result
}
