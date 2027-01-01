//! Worklist decisions, independent of object storage and parsing.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
// Every outgoing edge of an already processed object is accounted for.
pub(super) open spec fn covered<T>(edges: Set<(T, T)>, seen: Set<T>, frontier: Set<T>) -> bool {
    forall |from: T, to: T| #[trigger] edges.contains((from, to)) && seen.contains(from)
        ==> frontier.contains(to)
}
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) trait Walk<T, E> {
    #[cfg(verus_only)]
    verus! {
        uninterp spec fn seen(&self) -> Set<T>;
        uninterp spec fn edges(&self) -> Set<(T, T)>;
    }

    #[cfg_attr(verus_only, verus_spec(new =>
        ensures final(self).edges() == old(self).edges(), final(self).seen() == old(self).seen().insert(id),
            new == !old(self).seen().contains(id),
    ))]
    fn discover(&mut self, id: T) -> bool;

    // Account for every edge in seen or pending, never dropping queued work.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures final(self).edges() == old(self).edges(), final(self).seen() == old(self).seen(),
            ret is Ok ==> old(pending)@.to_set().subset_of(final(pending)@.to_set()),
            ret is Ok ==> (forall |to: T| #[trigger] final(self).edges().contains((id, to))
                ==> final(self).seen().contains(to) || final(pending)@.to_set().contains(to)),
    ))]
    fn links(&mut self, id: T, pending: &mut Vec<T>) -> Result<(), E>;
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires Set::<T>::full() is Some,
    ensures ret is Ok && covered(old(walk).edges(), old(walk).seen(), old(walk).seen())
            ==> covered(old(walk).edges(), final(walk).seen(), final(walk).seen()),
        ret is Ok ==> initial@.to_set().subset_of(final(walk).seen()),
        ret is Ok ==> old(walk).seen().subset_of(final(walk).seen()),
))]
pub(super) fn drain<T: Copy, E>(initial: Vec<T>, walk: &mut impl Walk<T, E>) -> Result<(), E> {
    #[cfg(verus_only)]
    let roots: Ghost<Set<T>> = verus_exec_expr!(Ghost(initial@.to_set()));
    let mut pending = initial;
    #[cfg(verus_only)]
    proof! {
        broadcast use vstd::set_lib::group_set_properties;
        assert(walk.seen().subset_of(Set::<T>::full()->Some_0));
        vstd::set_lib::lemma_len_subset(walk.seen(), Set::<T>::full()->Some_0);
    }
    #[cfg_attr(verus_only, verus_spec(
        invariant
            walk.edges() == old(walk).edges(), Set::<T>::full() is Some,
            walk.seen().len() <= Set::<T>::full()->Some_0.len(),
            old(walk).seen().subset_of(walk.seen()),
            roots@ == initial@.to_set(), roots@.subset_of(walk.seen() + pending@.to_set()),
            covered(old(walk).edges(), old(walk).seen(), old(walk).seen())
                ==> covered(walk.edges(), walk.seen(), walk.seen() + pending@.to_set()),
        decreases Set::<T>::full()->Some_0.len() - walk.seen().len(), pending@.len(),
    ))]
    loop {
        #[cfg(verus_only)]
        let before: Ghost<Seq<T>> = verus_exec_expr!(Ghost(pending@));
        #[cfg(verus_only)]
        let seen: Ghost<Set<T>> = verus_exec_expr!(Ghost(walk.seen()));
        let Some(id) = pending.pop() else {
            #[cfg(verus_only)]
            proof! {
                assert(before@ =~= Seq::empty());
                assert(before@.to_set() =~= Set::empty());
                assert((walk.seen() + before@.to_set()) =~= walk.seen());
                assert(roots@.subset_of(walk.seen()));
            }
            return Ok(());
        };
        #[cfg(verus_only)]
        proof! {
            assert forall |x: T| #[trigger] before@.to_set().contains(x) && x != id
                implies pending@.to_set().contains(x) by {
                let k = choose |k: int| 0 <= k < before@.len() && before@[k] == x;
                assert(before@[before@.len() - 1] == id);
                assert(pending@[k] == x);
            }
        }
        let new = walk.discover(id);
        #[cfg(verus_only)]
        proof! {
            broadcast use vstd::set_lib::group_set_properties;
            if new {
                assert(!seen@.contains(id));
                assert(walk.seen().len() == seen@.len() + 1);
            } else {
                assert(walk.seen() =~= seen@);
            }
        }
        if new {
            walk.links(id, &mut pending)?;
        }
        #[cfg(verus_only)]
        proof! {
            broadcast use vstd::set_lib::group_set_properties;
            let frontier = walk.seen() + pending@.to_set();
            assert(walk.seen().subset_of(Set::<T>::full()->Some_0));
            vstd::set_lib::lemma_len_subset(walk.seen(), Set::<T>::full()->Some_0);
            assert(walk.seen().len() > seen@.len() ||
                walk.seen().len() == seen@.len() && pending@.len() < before@.len());
            assert((seen@ + before@.to_set()).subset_of(frontier));
            if covered(old(walk).edges(), old(walk).seen(), old(walk).seen()) {
                assert forall |from: T, to: T| #[trigger] walk.edges().contains((from, to)) && walk.seen().contains(from)
                    implies frontier.contains(to) by {
                    if !seen@.contains(from) {
                        assert(from == id);
                    }
                }
            }
        }
    }
}

// No claimed type enters this decision (not even for a tree entry naming a blob).
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == !stored_blob,))]
#[inline]
pub(super) fn has_links(stored_blob: bool) -> bool {
    !stored_blob
}

// A link's declared kind describes its role only inside an actual commit.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (stored_commit && role),))]
#[inline]
pub(super) fn commit_edge(stored_commit: bool, role: bool) -> bool {
    stored_commit && role
}

// A type claim may reject a read, but it never supplies the type to traverse.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires actual is Ok && actual != Ok(expected) ==> mismatch.requires(()),
    ensures
        actual is Err ==> ret == Err(actual->Err_0),
        actual == Ok(expected) ==> ret == Ok(()),
        actual is Ok && actual != Ok(expected) ==> ret is Err && mismatch.ensures((), ret->Err_0),
))]
#[inline]
pub(super) fn checked_kind<E>(expected: u8, actual: Result<u8, E>, mismatch: impl FnOnce() -> E) -> Result<(), E> {
    if actual? != expected {
        return Err(mismatch());
    }
    Ok(())
}
