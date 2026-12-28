//! Publish the whole batch before retiring any source of objects.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
pub(super) trait Batch {
    fn count(&self) -> usize;
    fn install(&mut self, i: usize);
    fn refresh(&mut self) -> i32;
    fn retire(&mut self);
    fn prune(&mut self);
}

#[cfg(verus_only)]
verus! {
pub trait Batch {
    spec fn total(&self) -> nat;
    spec fn installed(&self) -> nat;
    spec fn refreshed(&self) -> bool;
    spec fn retired(&self) -> bool;
    spec fn pruned(&self) -> bool;
    fn count(&self) -> (n: usize) ensures n == self.total();
    fn install(&mut self, i: usize)
        requires i == old(self).installed(), i < old(self).total(),
        ensures final(self).installed() == i + 1, final(self).total() == old(self).total(),
            !final(self).retired(), !final(self).pruned();
    fn refresh(&mut self) -> (r: i32)
        requires old(self).installed() == old(self).total(),
        ensures final(self).refreshed() == (r == 0), !final(self).retired(), !final(self).pruned(),
            final(self).installed() == old(self).installed(), final(self).total() == old(self).total();
    fn retire(&mut self)
        requires old(self).installed() == old(self).total(), old(self).refreshed(),
        ensures final(self).retired(), final(self).installed() == old(self).installed(), final(self).total() == old(self).total();
    fn prune(&mut self)
        requires old(self).installed() == old(self).total(), old(self).retired(),
        ensures final(self).pruned(), final(self).retired();
}
}

#[cfg_attr(verus_only, verus_spec(r =>
    requires old(batch).installed() == 0,
    ensures final(batch).pruned() == (r == 0 && remove), final(batch).retired() == (r == 0 && remove),
))]
pub(super) fn publish<B: Batch>(batch: &mut B, remove: bool) -> i32 {
    let n = batch.count();
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= n, n == batch.total(), i == batch.installed(),
        decreases n - i,
    ))]
    while i < n {
        batch.install(i);
        i += 1;
    }
    let ret = batch.refresh();
    if ret == 0 && remove {
        batch.retire();
        batch.prune();
    }
    ret
}
