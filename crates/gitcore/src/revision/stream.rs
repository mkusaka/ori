//! One call of get_revision_1. The contract is for unrestricted streaming.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub trait Stream {
    type Id: Copy;
    type Mode: Copy;
    spec fn tips() -> Set<Self::Id>;
    spec fn parents(c: Self::Id) -> Set<Self::Id>;
    // Returned before this call; the caller extends it on Some.
    spec fn past(&self) -> Set<Self::Id>;
    spec fn queue(&self) -> Set<Self::Id>;
    spec fn rank(&self) -> nat;
    fn pop(&mut self, mode: Self::Mode) -> (r: Option<Self::Id>)
        ensures old(self).past() == final(self).past(),
            match r {
                None => old(self).queue().is_empty(),
                Some(c) => old(self).queue() == final(self).queue().insert(c) && final(self).rank() < old(self).rank(),
            };
    fn too_old(&self, mode: Self::Mode, c: Self::Id) -> (b: bool)
        ensures !b;
    fn expand(&mut self, mode: Self::Mode, c: Self::Id)
        ensures final(self).past() == old(self).past(),
            old(self).queue().subset_of(final(self).queue()),
            final(self).queue().subset_of(old(self).queue().union(Self::parents(c))),
            Self::parents(c).subset_of(final(self).queue().union(final(self).past()).insert(c)),
            old(self).past().contains(c) ==> final(self).rank() <= old(self).rank();
    fn show(&mut self, c: Self::Id) -> (r: bool)
        ensures r == !old(self).past().contains(c), final(self).past() == old(self).past(),
            final(self).queue() == old(self).queue(), final(self).rank() == old(self).rank();
}

pub open spec fn closed<S: Stream>(s: Set<S::Id>) -> bool {
    S::tips().subset_of(s) && forall|c| s.contains(c) ==> S::parents(c).subset_of(s)
}

pub open spec fn reachable<S: Stream>(c: S::Id) -> bool {
    forall|s: Set<S::Id>| closed::<S>(s) ==> s.contains(c)
}

pub open spec fn valid<S: Stream>(past: Set<S::Id>, queue: Set<S::Id>) -> bool {
    let known = past.union(queue);
    &&& S::tips().subset_of(known)
    &&& forall|c| past.contains(c) ==> S::parents(c).subset_of(known)
    &&& forall|c| known.contains(c) ==> reachable::<S>(c)
}

proof fn extend<S: Stream>(c: S::Id)
    requires reachable::<S>(c),
    ensures forall|p| S::parents(c).contains(p) ==> reachable::<S>(p),
{
    assert forall|s: Set<S::Id>| closed::<S>(s) implies S::parents(c).subset_of(s) by {
        assert(s.contains(c));
    }
}
}

#[cfg(not(verus_only))]
pub(super) trait Stream {
    type Id: Copy;
    type Mode: Copy;
    fn pop(&mut self, mode: Self::Mode) -> Option<Self::Id>;
    fn too_old(&self, mode: Self::Mode, c: Self::Id) -> bool;
    fn expand(&mut self, mode: Self::Mode, c: Self::Id);
    fn show(&mut self, c: Self::Id) -> bool;
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires valid::<S>(old(w).past(), old(w).queue()),
    ensures match ret {
        None => forall|c| old(w).past().contains(c) <==> reachable::<S>(c),
        Some(c) => !old(w).past().contains(c) && reachable::<S>(c)
            && valid::<S>(old(w).past().insert(c), final(w).queue()),
    },
))]
pub(super) fn get<S: Stream>(w: &mut S, mode: S::Mode) -> Option<S::Id> {
    #[cfg_attr(verus_only, verus_spec(
        invariant w.past() == old(w).past(), valid::<S>(w.past(), w.queue()),
        decreases w.rank(),
    ))]
    loop {
        #[cfg(verus_only)]
        proof_decl! { let ghost before = *w; }
        let c = match w.pop(mode) {
            None => {
                #[cfg(verus_only)]
                proof! { assert(closed::<S>(before.past())); }
                return None;
            }
            Some(c) => c,
        };
        if w.too_old(mode, c) {
            continue;
        }
        #[cfg(verus_only)]
        proof! {
            assert(before.past().union(before.queue()).contains(c));
            extend::<S>(c);
        }
        w.expand(mode, c);
        if w.show(c) {
            return Some(c);
        }
    }
}
