//! Root enumeration before choosing either traversal. The trace records
//! calls, not the number of objects contributed by each source.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
pub(super) trait Roots {
    type Store;
    fn indexes(&mut self);
    fn store(&self) -> Self::Store;
    fn refs(&mut self, store: &Self::Store);
    fn head(&mut self, store: Self::Store);
    fn other_heads(&mut self);
    fn rebase(&mut self);
    fn reflogs(&mut self);
}

#[cfg(verus_only)]
verus! {
pub trait Roots {
    type Store;
    spec fn calls(&self) -> Seq<int>;
    fn indexes(&mut self) ensures final(self).calls() == old(self).calls().push(0);
    fn store(&self) -> Self::Store;
    fn refs(&mut self, store: &Self::Store) ensures final(self).calls() == old(self).calls().push(1);
    fn head(&mut self, store: Self::Store) ensures final(self).calls() == old(self).calls().push(2);
    fn other_heads(&mut self) ensures final(self).calls() == old(self).calls().push(3);
    fn rebase(&mut self) ensures final(self).calls() == old(self).calls().push(4);
    fn reflogs(&mut self) ensures final(self).calls() == old(self).calls().push(5);
}
}

#[cfg_attr(verus_only, verus_spec(
    ensures ({
        let base = old(roots).calls().push(0).push(1).push(2).push(3).push(4);
        final(roots).calls() == if mark_reflog { base.push(5) } else { base }
    }),
))]
pub(super) fn collect<R: Roots>(roots: &mut R, mark_reflog: bool) {
    roots.indexes();
    let store = roots.store();
    roots.refs(&store);
    roots.head(store);
    roots.other_heads();
    roots.rebase();
    if mark_reflog {
        roots.reflogs();
    }
}
