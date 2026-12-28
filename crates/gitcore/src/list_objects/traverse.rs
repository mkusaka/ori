//! Scheduling commit trees, including the final batch.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub trait Traversal {
    type Commit: Copy;
    // Sets of commits: required by get_revision, covered by pending
    // roots, and covered by completed non-commit traversals.
    spec fn required(&self) -> Set<Self::Commit>;
    spec fn pending(&self) -> Set<Self::Commit>;
    spec fn complete(&self) -> Set<Self::Commit>;
    spec fn rank(&self) -> nat;
    fn next(&mut self) -> (r: Option<Self::Commit>)
        ensures old(self).pending().subset_of(final(self).pending()), old(self).complete().subset_of(final(self).complete()),
            match r {
                None => final(self).required() == old(self).required(),
                Some(c) => final(self).required() == old(self).required().insert(c) && final(self).rank() < old(self).rank(),
            };
    fn schedule(&mut self, c: Self::Commit) -> bool
        ensures old(self).pending().insert(c).subset_of(final(self).pending().union(final(self).complete())),
            old(self).complete().subset_of(final(self).complete()),
            final(self).required() == old(self).required(), final(self).rank() == old(self).rank();
    fn flush(&mut self, scratch: &mut Vec<u8>)
        ensures old(self).pending().union(old(self).complete()).subset_of(final(self).complete()),
            final(self).required() == old(self).required(), final(self).rank() == old(self).rank();
}
}

#[cfg(not(verus_only))]
pub trait Traversal {
    type Commit: Copy;
    fn next(&mut self) -> Option<Self::Commit>;
    fn schedule(&mut self, c: Self::Commit) -> bool;
    fn flush(&mut self, scratch: &mut Vec<u8>);
}

#[cfg_attr(verus_only, verus_spec(
    requires old(t).required().is_empty(),
    ensures final(t).required().subset_of(final(t).complete()),
))]
pub fn traverse<T: Traversal>(t: &mut T) {
    let mut csp = Vec::new(); // callee's scratch pad
    #[cfg_attr(verus_only, verus_spec(
        invariant t.required().subset_of(t.pending().union(t.complete())),
        ensures t.required().subset_of(t.pending().union(t.complete())),
        decreases t.rank(),
    ))]
    while let Some(commit) = t.next() {
        if t.schedule(commit) {
            t.flush(&mut csp);
        }
    }
    t.flush(&mut csp);
}
