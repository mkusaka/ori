//! The queue drain in limit_list. The proof follows any positive-only path.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub enum Pop<T> {
    End,
    Error,
    Commit(T),
}

#[cfg(verus_only)]
verus! {
pub trait Limit {
    type Id: Copy;
    // Any path from a positive tip avoiding the negative closure.
    spec fn path() -> Seq<Self::Id>;
    spec fn queued(&self) -> Set<Self::Id>;
    spec fn output(&self) -> Set<Self::Id>;
    spec fn rank(&self) -> nat;
    fn process_next(&mut self) -> (r: Pop<Self::Id>)
        ensures final(self).output() == old(self).output(),
            match r {
                Pop::End => old(self).queued().is_empty(),
                Pop::Error => true,
                Pop::Commit(c) => {
                    &&& final(self).rank() < old(self).rank()
                    &&& old(self).queued().subset_of(final(self).queued().insert(c))
                    &&& forall|i: int| 0 <= i < Self::path().len() - 1 && #[trigger] Self::path()[i] == c
                        ==> final(self).queued().contains(Self::path()[i+1]) || final(self).output().contains(Self::path()[i+1]) || Self::path()[i+1] == c
                },
            };
    fn negative(&self, c: Self::Id) -> (r: bool)
        ensures r ==> !Self::path().contains(c);
    fn mark_and_check(&mut self, c: Self::Id) -> (more: bool)
        ensures final(self).rank() == old(self).rank(), final(self).output() == old(self).output(),
            final(self).queued() == old(self).queued(), !more ==> final(self).queued().disjoint(Self::path().to_set());
    fn filtered(&self, c: Self::Id) -> (r: bool)
        ensures r ==> !Self::path().contains(c);
    fn append(&mut self, c: Self::Id)
        ensures final(self).rank() == old(self).rank(), final(self).queued() == old(self).queued(),
            final(self).output() == old(self).output().insert(c);
}

pub open spec fn frontier<L: Limit>(w: L) -> bool {
    forall|i: int| 0 <= i < L::path().len() && (i == 0 || w.output().contains(L::path()[i-1]))
        ==> w.queued().contains(#[trigger] L::path()[i]) || w.output().contains(L::path()[i])
}

proof fn reached<L: Limit>(w: L, i: int)
    requires frontier(w), w.queued().disjoint(L::path().to_set()), 0 <= i < L::path().len(),
    ensures w.output().contains(L::path()[i]),
    decreases i,
{
    if i > 0 { reached(w, i - 1); }
    assert(L::path().to_set().contains(L::path()[i]));
}

proof fn finished<L: Limit>(w: L)
    requires frontier(w), w.queued().disjoint(L::path().to_set()),
    ensures L::path().to_set().subset_of(w.output()),
{
    assert forall|x| L::path().to_set().contains(x) implies w.output().contains(x) by {
        let i = choose|i: int| 0 <= i < L::path().len() && L::path()[i] == x;
        reached(w, i);
    }
}
}

#[cfg(not(verus_only))]
pub trait Limit {
    type Id: Copy;
    fn process_next(&mut self) -> Pop<Self::Id>;
    fn negative(&self, c: Self::Id) -> bool;
    fn mark_and_check(&mut self, c: Self::Id) -> bool;
    fn filtered(&self, c: Self::Id) -> bool;
    fn append(&mut self, c: Self::Id);
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires frontier(*old(w)),
    ensures ret ==> L::path().to_set().subset_of(final(w).output()),
))]
pub fn drain<L: Limit>(w: &mut L) -> bool {
    #[cfg_attr(verus_only, verus_spec(
        invariant frontier(*w),
        decreases w.rank(),
    ))]
    loop {
        #[cfg(verus_only)]
        proof_decl! { let ghost before = *w; }
        let c = match w.process_next() {
            Pop::Error => return false,
            Pop::End => {
                #[cfg(verus_only)]
                proof! { finished(before); }
                return true;
            }
            Pop::Commit(c) => c,
        };
        if w.negative(c) {
            if w.mark_and_check(c) {
                continue;
            }
            #[cfg(verus_only)]
            proof! { finished(*w); }
            return true;
        }
        if w.filtered(c) {
            continue;
        }
        w.append(c);
    }
}
