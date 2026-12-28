//! M05, for R06 and R07 of docs/verification.md: repacking and pruning beside other programs. Run by run.py.
//!
//! The protocol is that of `git gc`: look which packs there are, mark all that is reachable and all that is new, write packs with it (and
//! with cruft packs or `-A` what else is new), remove the old packs, remove loose objects that are in a pack, and remove loose objects
//! that are neither marked nor new when they are looked at. Others meanwhile write objects, make objects that exist new again
//! (`freshen_*_object()`), and change references. "Reachable" is from references, reflogs, HEADs and indexes of all worktrees.
//!
//! What it guarantees, under the assumptions: at every moment, and in whatever state the disk is found, each reachable object is in a pack
//! or a loose file.
//!
//! What it does not:
//!
//! * **It is not safe without the assumptions**, as the notes of git-gc(1) say:
//!   **A5**: a program refers to an object within the time of `gc.pruneExpire` (two weeks) after it has written it or made it new, and one
//!   `gc` takes less than that. With `--prune=now` nothing else may run.
//!   **A6**: nobody begins to use an object that was unreachable and not new when `gc` marked. Such an object is made new without looking
//!   whether a `gc` is about to remove it.
//!   **A7**: one program at a time removes packs and objects. `gc.pid` keeps two `git gc` apart, not a `git repack` or `git prune` that is
//!   started otherwise.
//! * After the machine stopped it needs the files to be synchronized. For packs that is the default, for loose objects it is not. That
//!   nothing old is gone before the new is there rests on A1 in fs.rs.
//!
//! Marking is one step here. In fact it goes on while references change; an object that is only reached by a change in between is new, by
//! A5, or was reachable before.
//!
//! That packs and objects are complete when they have their names is M03.

#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {

pub struct Store {
    /// All that references and the like need.
    pub reachable: Set<int>,
    pub loose: Set<int>,
    pub packs: Map<int, Set<int>>,
}

impl Store {
    pub open spec fn in_pack(self, pack: int, object: int) -> bool {
        self.packs.dom().contains(pack) && self.packs[pack].contains(object)
    }

    pub open spec fn has(self, object: int) -> bool {
        self.loose.contains(object) || exists|pack: int| #[trigger] self.in_pack(pack, object)
    }

    /// It is there without the packs `old`.
    pub open spec fn has_beside(self, object: int, old: Set<int>) -> bool {
        self.loose.contains(object) || exists|pack: int| #[trigger] self.in_pack(pack, object) && !old.contains(pack)
    }
}

pub enum Gc {
    Idle,
    /// It knows the packs that are there; the second is what it has marked, if it has.
    Repacking(Set<int>, Option<Set<int>>),
    /// The new packs are there, and the old ones go.
    Removing(Set<int>, Set<int>),
    /// What was marked.
    Pruning(Set<int>),
}

impl Gc {
    /// The packs that are to go.
    pub open spec fn old(self) -> Set<int> {
        match self {
            Gc::Repacking(old, _) => old,
            Gc::Removing(old, _) => old,
            _ => Set::empty(),
        }
    }
}

/// Nothing goes away.
proof fn grows(a: Store, b: Store, old_a: Set<int>, old_b: Set<int>)
    requires
        a.loose.subset_of(b.loose),
        old_b.subset_of(old_a),
        forall|q: int| #[trigger] a.packs.dom().contains(q) ==> b.packs.dom().contains(q) && a.packs[q].subset_of(b.packs[q]),
    ensures
        forall|o: int| a.has(o) ==> #[trigger] b.has(o),
        forall|o: int| a.has_beside(o, old_a) ==> #[trigger] b.has_beside(o, old_b),
{
    assert forall|o: int| a.has(o) implies #[trigger] b.has(o) by {
        if !a.loose.contains(o) {
            let q = choose|q: int| #[trigger] a.in_pack(q, o);
            assert(b.in_pack(q, o));
        }
    }
    assert forall|o: int| a.has_beside(o, old_a) implies #[trigger] b.has_beside(o, old_b) by {
        if !a.loose.contains(o) {
            let q = choose|q: int| #[trigger] a.in_pack(q, o) && !old_a.contains(q);
            assert(b.in_pack(q, o));
        }
    }
}

/// Only an old pack goes away.
proof fn loses_a_pack(a: Store, b: Store, pack: int, old: Set<int>)
    requires a.loose == b.loose, b.packs == a.packs.remove(pack), old.contains(pack),
    ensures
        forall|o: int| a.has_beside(o, old) ==> #[trigger] b.has(o),
        forall|o: int| a.has_beside(o, old) ==> #[trigger] b.has_beside(o, old),
{
    assert forall|o: int| a.has_beside(o, old) implies #[trigger] b.has_beside(o, old) by {
        if !a.loose.contains(o) {
            let q = choose|q: int| #[trigger] a.in_pack(q, o) && !old.contains(q);
            assert(b.in_pack(q, o));
        }
    }
    assert forall|o: int| a.has_beside(o, old) implies #[trigger] b.has(o) by {
        assert(b.has_beside(o, old));
    }
}

/// Only a loose file goes away.
proof fn loses_a_file(a: Store, b: Store, object: int, old: Set<int>)
    requires a.packs == b.packs, b.loose == a.loose.remove(object),
    ensures
        forall|o: int| o != object && a.has(o) ==> #[trigger] b.has(o),
        forall|o: int| o != object && a.has_beside(o, old) ==> #[trigger] b.has_beside(o, old),
{
    assert forall|o: int| o != object && a.has(o) implies #[trigger] b.has(o) by {
        if !a.loose.contains(o) {
            let q = choose|q: int| #[trigger] a.in_pack(q, o);
            assert(b.in_pack(q, o));
        }
    }
    assert forall|o: int| o != object && a.has_beside(o, old) implies #[trigger] b.has_beside(o, old) by {
        if !a.loose.contains(o) {
            let q = choose|q: int| #[trigger] a.in_pack(q, o) && !old.contains(q);
            assert(b.in_pack(q, o));
        }
    }
}

state_machine!{ Collecting {
    fields {
        pub stores: Seq<Store>,
        /// Objects whose file or pack is not older than the limit.
        pub new: Set<int>,
        pub gc: Gc,
    }

    init!{ start() {
        init stores = Seq::empty().push(Store { reachable: Set::empty(), loose: Set::empty(), packs: Map::empty() });
        init new = Set::empty();
        init gc = Gc::Idle;
    } }

    // Others

    transition!{ write_loose(object: int) {
        require(!pre.stores.last().has(object));
        update stores = pre.stores.push(Store { loose: pre.stores.last().loose.insert(object), ..pre.stores.last() });
        update new = pre.new.insert(object);
    } }

    /// By `fetch`, for example. A pack with the name of one that `gc` is about to remove falls under A6.
    transition!{ write_pack(pack: int, objects: Set<int>) {
        require(!pre.stores.last().packs.dom().contains(pack));
        require(pre.gc is Repacking ==> !pre.gc->Repacking_0.contains(pack));
        require(pre.gc is Removing ==> !pre.gc->Removing_0.contains(pack));
        update stores = pre.stores.push(Store { packs: pre.stores.last().packs.insert(pack, objects), ..pre.stores.last() });
        update new = pre.new.union(objects);
    } }

    transition!{ freshen(object: int) {
        require(pre.stores.last().has(object));
        // A6
        require(match pre.gc {
            Gc::Idle => true,
            Gc::Repacking(_, None) => true,
            Gc::Repacking(_, Some(marked)) => marked.contains(object) || pre.new.contains(object),
            Gc::Removing(_, marked) => marked.contains(object) || pre.new.contains(object),
            Gc::Pruning(marked) => marked.contains(object) || pre.new.contains(object),
        });
        update new = pre.new.insert(object);
    } }

    /// A5: what was not reachable before is new.
    transition!{ change_references(reachable: Set<int>) {
        require(reachable.subset_of(pre.stores.last().reachable.union(pre.new)));
        update stores = pre.stores.push(Store { reachable, ..pre.stores.last() });
    } }

    /// A5: not while a `gc` runs.
    transition!{ grow_old(object: int) {
        require(pre.gc is Idle);
        update new = pre.new.remove(object);
    } }

    // gc

    transition!{ list_packs() {
        require(pre.gc is Idle);
        update gc = Gc::Repacking(pre.stores.last().packs.dom(), None);
    } }

    transition!{ mark() {
        require(pre.gc is Repacking && pre.gc->Repacking_1.is_none());
        update gc = Gc::Repacking(pre.gc->Repacking_0, Some(pre.stores.last().reachable.union(pre.new)));
    } }

    /// A pack of its own; it may have the name of an old one, which then stays.
    transition!{ write_new_pack(pack: int, objects: Set<int>) {
        require(pre.gc is Repacking && pre.gc->Repacking_1.is_some());
        require(pre.stores.last().packs.dom().contains(pack) ==> pre.stores.last().packs[pack] =~= objects);
        update stores = pre.stores.push(Store { packs: pre.stores.last().packs.insert(pack, objects), ..pre.stores.last() });
        update gc = Gc::Repacking(pre.gc->Repacking_0.remove(pack), pre.gc->Repacking_1);
    } }

    /// `-A` without cruft packs makes loose files of the new ones that are not reachable.
    transition!{ loosen(object: int) {
        require(pre.gc is Repacking && pre.stores.last().has(object));
        update stores = pre.stores.push(Store { loose: pre.stores.last().loose.insert(object), ..pre.stores.last() });
    } }

    /// `pack-objects` has ended without an error: all that was marked is in the new packs, in packs that stay, or loose.
    transition!{ begin_removal() {
        require(pre.gc is Repacking && pre.gc->Repacking_1.is_some());
        let old = pre.gc->Repacking_0;
        let marked = pre.gc->Repacking_1.unwrap();
        require(forall|o: int| #[trigger] marked.contains(o) ==> pre.stores.last().has_beside(o, old));
        update gc = Gc::Removing(old, marked);
    } }

    transition!{ remove_pack(pack: int) {
        require(pre.gc is Removing && pre.gc->Removing_0.contains(pack));
        update stores = pre.stores.push(Store { packs: pre.stores.last().packs.remove(pack), ..pre.stores.last() });
    } }

    /// `git prune-packed`, after the old packs are gone or when no `repack` runs.
    transition!{ prune_packed(object: int, pack: int) {
        require(pre.gc is Idle || pre.gc is Removing && !pre.gc->Removing_0.contains(pack));
        require(pre.stores.last().in_pack(pack, object));
        update stores = pre.stores.push(Store { loose: pre.stores.last().loose.remove(object), ..pre.stores.last() });
    } }

    /// Also if it ends early or is stopped.
    transition!{ end() {
        update gc = Gc::Idle;
    } }

    /// `git prune`.
    transition!{ mark_for_pruning() {
        require(pre.gc is Idle);
        update gc = Gc::Pruning(pre.stores.last().reachable.union(pre.new));
    } }

    transition!{ prune(object: int) {
        require(pre.gc is Pruning && !pre.gc->Pruning_0.contains(object));
        // It looks at the time of the file just before.
        require(!pre.new.contains(object));
        update stores = pre.stores.push(Store { loose: pre.stores.last().loose.remove(object), ..pre.stores.last() });
    } }

    transition!{ crash(k: int) {
        require(0 <= k < pre.stores.len());
        update stores = Seq::empty().push(pre.stores[k]);
        update new = Set::empty();
        update gc = Gc::Idle;
    } }

    /// R07, and the first half of R06.
    #[invariant]
    pub open spec fn nothing_is_missing(&self) -> bool {
        &&& self.stores.len() > 0
        &&& forall|k: int, o: int| 0 <= k < self.stores.len() && #[trigger] self.stores[k].reachable.contains(o) ==> self.stores[k].has(o)
        &&& forall|o: int| #[trigger] self.new.contains(o) ==> self.stores.last().has(o)
    }

    /// What is used is marked, or came after the marking and is not in an old pack only.
    #[invariant]
    pub open spec fn gc_keeps_what_is_used(&self) -> bool {
        &&& forall|o: int| #[trigger] self.stores.last().reachable.contains(o) ==> self.keeps(o)
        &&& forall|o: int| #[trigger] self.new.contains(o) ==> self.keeps(o)
        &&& self.gc is Removing ==> forall|o: int| #[trigger] self.gc->Removing_1.contains(o) ==> self.stores.last().has_beside(o, self.gc.old())
    }

    pub open spec fn keeps(&self, object: int) -> bool {
        match self.gc {
            Gc::Repacking(old, Some(marked)) => marked.contains(object) || self.stores.last().has_beside(object, old),
            Gc::Removing(old, _) => self.stores.last().has_beside(object, old),
            Gc::Pruning(marked) => marked.contains(object) || self.new.contains(object),
            _ => true,
        }
    }

    #[inductive(start)] fn start_holds(post: Self) { }
    #[inductive(write_loose)] fn write_loose_holds(pre: Self, post: Self, object: int) {
        grows(pre.stores.last(), post.stores.last(), pre.gc.old(), post.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(write_pack)] fn write_pack_holds(pre: Self, post: Self, pack: int, objects: Set<int>) {
        grows(pre.stores.last(), post.stores.last(), pre.gc.old(), post.gc.old());
        assert forall|o: int| #[trigger] objects.contains(o) implies post.stores.last().has(o) && post.stores.last().has_beside(o, post.gc.old()) by {
            assert(post.stores.last().in_pack(pack, o));
        }
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(freshen)] fn freshen_holds(pre: Self, post: Self, object: int) {
        assert forall|o: int| #[trigger] pre.new.insert(object).contains(o) implies o == object || pre.new.contains(o) by { }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(change_references)] fn change_references_holds(pre: Self, post: Self, reachable: Set<int>) {
        grows(pre.stores.last(), post.stores.last(), pre.gc.old(), post.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(grow_old)] fn grow_old_holds(pre: Self, post: Self, object: int) { }
    #[inductive(list_packs)] fn list_packs_holds(pre: Self, post: Self) { }
    #[inductive(mark)] fn mark_holds(pre: Self, post: Self) { }
    #[inductive(write_new_pack)] fn write_new_pack_holds(pre: Self, post: Self, pack: int, objects: Set<int>) {
        grows(pre.stores.last(), post.stores.last(), pre.gc.old(), post.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(loosen)] fn loosen_holds(pre: Self, post: Self, object: int) {
        grows(pre.stores.last(), post.stores.last(), pre.gc.old(), post.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(begin_removal)] fn begin_removal_holds(pre: Self, post: Self) {
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(remove_pack)] fn remove_pack_holds(pre: Self, post: Self, pack: int) {
        loses_a_pack(pre.stores.last(), post.stores.last(), pack, pre.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(prune_packed)] fn prune_packed_holds(pre: Self, post: Self, object: int, pack: int) {
        loses_a_file(pre.stores.last(), post.stores.last(), object, pre.gc.old());
        assert(post.stores.last().in_pack(pack, object));
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(end)] fn end_holds(pre: Self, post: Self) { }
    #[inductive(mark_for_pruning)] fn mark_for_pruning_holds(pre: Self, post: Self) { }
    #[inductive(prune)] fn prune_holds(pre: Self, post: Self, object: int) {
        loses_a_file(pre.stores.last(), post.stores.last(), object, pre.gc.old());
        assert forall|k: int, o: int| 0 <= k < post.stores.len() && #[trigger] post.stores[k].reachable.contains(o) implies post.stores[k].has(o) by {
            if k < pre.stores.len() {
                assert(pre.stores[k].reachable.contains(o));
            } else {
                assert(pre.stores.last().reachable.contains(o) || pre.new.contains(o));
                assert(post.stores.last().has(o));
            }
        }
        assert forall|o: int| #[trigger] post.new.contains(o) implies post.keeps(o) by {
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
        assert forall|o: int| #[trigger] post.stores.last().reachable.contains(o) implies post.keeps(o) by {
            assert(pre.stores.last().reachable.contains(o) ==> pre.keeps(o));
            assert(pre.new.contains(o) ==> pre.keeps(o));
        }
    }
    #[inductive(crash)] fn crash_holds(pre: Self, post: Self, k: int) { }
}}

}
