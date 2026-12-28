//! Discovery in the interesting-parent walk.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub enum Step<T> {
    End,
    Error,
    Skip,
    Visit(T),
}

#[cfg(verus_only)]
verus! {
pub trait Walk {
    type Id: Copy;
    spec fn left(&self) -> Set<Self::Id>;
    spec fn count(&self) -> nat;
    spec fn marked(&self) -> Set<Self::Id>;
    fn next(&mut self) -> (s: Step<Self::Id>)
        ensures final(self).marked() == old(self).marked(),
            match s {
                Step::End => old(self).left().is_empty(),
                Step::Error => true,
                Step::Skip => final(self).left() == old(self).left() && final(self).count() < old(self).count(),
                Step::Visit(x) => old(self).left() == final(self).left().insert(x) && final(self).count() < old(self).count(),
            };
    fn seen(&self, p: Self::Id) -> (b: bool)
        ensures b == self.marked().contains(p);
    fn enqueue(&mut self, p: Self::Id)
        requires !old(self).marked().contains(p),
        ensures final(self).left() == old(self).left(), final(self).count() == old(self).count(),
            final(self).marked() == old(self).marked().insert(p);
}
}

#[cfg(not(verus_only))]
pub trait Walk {
    type Id: Copy;
    fn next(&mut self) -> Step<Self::Id>;
    fn seen(&self, p: Self::Id) -> bool;
    fn enqueue(&mut self, p: Self::Id);
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret ==> final(w).marked() =~= old(w).marked().union(old(w).left()),
))]
pub fn discover<W: Walk>(w: &mut W) -> bool {
    #[cfg_attr(verus_only, verus_spec(
        invariant w.marked().union(w.left()) =~= old(w).marked().union(old(w).left()),
        decreases w.count(),
    ))]
    loop {
        match w.next() {
            Step::End => return true,
            Step::Error => return false,
            Step::Skip => continue,
            Step::Visit(p) => {
                if !w.seen(p) {
                    w.enqueue(p);
                }
            }
        }
    }
}
