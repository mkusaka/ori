//! F227: two writers, two loose locks and a packed lock; one reader.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/refs/src/publish/order.rs"]
mod order;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
pub struct Pair<T> { pub a: T, pub b: T }

pub open spec fn pair<T>(f: spec_fn(bool) -> T) -> Pair<T> { Pair { a: f(false), b: f(true) } }

impl<T> Pair<T> {
    pub open spec fn at(self, key: bool) -> T { if key { self.b } else { self.a } }
    pub open spec fn put(self, key: bool, value: T) -> Self {
        if key { Pair { b: value, ..self } } else { Pair { a: value, ..self } }
    }
}

pub struct Cell {
    pub loose: Option<int>,
    pub packed: Option<int>,
    pub value: Option<int>,
    pub version: nat,
}

impl Cell {
    pub open spec fn visible(self) -> Option<int> {
        if self.loose is Some { self.loose } else { self.packed }
    }
}

pub struct Plan {
    pub writer: bool,
    pub before: Pair<Cell>,
    pub edits: Pair<Option<int>>,
    pub done: Pair<bool>,
    pub packed_done: bool,
}

impl Plan {
    pub open spec fn fresh(self, cell: Cell, k: bool) -> bool {
        &&& if self.done.at(k) {
            cell.version == self.before.at(k).version + 1 && cell.value == self.edits.at(k)
        } else {
            cell.version == self.before.at(k).version && cell.value == self.before.at(k).value
        }
        &&& (self.packed_done && self.edits.at(k) is None ==> cell.packed is None)
        &&& (self.done.at(k) && self.edits.at(k) is None ==> self.packed_done)
    }
}

pub open spec fn held(locks: Map<int, bool>, p: bool, edits: Pair<Option<int>>) -> bool {
    locks.dom().contains(0) && locks[0] == p && locks.dom().contains(1) && locks[1] == p
        && ((edits.a is None || edits.b is None) ==> locks.dom().contains(2) && locks[2] == p)
}

state_machine! { FilesTx {
    fields {
        pub locks: Map<int, bool>,
        pub stopped: Set<bool>,
        pub cells: Pair<Cell>,
        pub observed: Map<int, Cell>,
        pub plan: Option<Plan>,
        pub consistent_read: bool,
    }

    init!{ start(loose: Pair<Option<int>>, packed: Pair<Option<int>>) {
        init locks = Map::empty();
        init stopped = Set::empty();
        init cells = pair(|k: bool| Cell {
            loose: loose.at(k), packed: packed.at(k),
            value: if loose.at(k) is Some { loose.at(k) } else { packed.at(k) }, version: 0,
        });
        init observed = Map::empty();
        init plan = None;
        init consistent_read = true;
    } }

    transition!{ take(p: bool, lock: int) {
        require(!pre.stopped.contains(p) && 0 <= lock < 3 && !pre.locks.dom().contains(lock));
        update locks = pre.locks.insert(lock, p);
    } }

    // Preparation may read one ref before it has acquired its sibling lock.
    transition!{ observe(p: bool, k: bool) {
        let slot = if k { 1int } else { 0int };
        require(!pre.stopped.contains(p) && pre.plan is None);
        require(pre.locks.dom().contains(slot) && pre.locks[slot] == p);
        update observed = pre.observed.insert(slot, pre.cells.at(k));
    } }

    // Authorize only with the complete lock set and both observed old values.
    transition!{ check(p: bool, expected: Pair<Option<int>>, edits: Pair<Option<int>>) {
        require(!pre.stopped.contains(p) && pre.plan is None && held(pre.locks, p, edits));
        require(pre.observed.dom().contains(0) && pre.observed.dom().contains(1));
        assert(pre.observed[0] == pre.cells.a && pre.observed[1] == pre.cells.b);
        require(expected.a == pre.observed[0].value && expected.b == pre.observed[1].value);
        update plan = Some(Plan {
            writer: p, before: Pair { a: pre.observed[0], b: pre.observed[1] }, edits,
            done: Pair { a: false, b: false }, packed_done: false,
        });
        update observed = Map::empty();
    } }

    // Packed-only deletions take effect here. A loose value still masks the packed change.
    transition!{ remove_packed(p: bool) {
        require(!pre.stopped.contains(p) && pre.plan is Some);
        let plan = pre.plan->Some_0;
        require(plan.writer == p && !plan.packed_done);
        let deletes = |k: bool| plan.edits.at(k) is None;
        let completes = |k: bool| deletes(k) && pre.cells.at(k).loose is None;
        update cells = pair(|k: bool| {
            let old = pre.cells.at(k);
            Cell {
                packed: if deletes(k) { None } else { old.packed },
                value: if completes(k) { None } else { old.value },
                version: if completes(k) { (old.version + 1) as nat } else { old.version },
                ..old
            }
        });
        update plan = Some(Plan { done: pair(|k: bool| plan.done.at(k) || completes(k)), packed_done: true, ..plan });
    } }

    transition!{ publish_loose(p: bool, k: bool) {
        require(!pre.stopped.contains(p) && pre.plan is Some);
        let plan = pre.plan->Some_0;
        let value = plan.edits.at(k);
        require(plan.writer == p && !plan.done.at(k) && (value is Some || plan.packed_done));
        let old = pre.cells.at(k);
        update cells = pre.cells.put(k, Cell { loose: value, value, version: (old.version + 1) as nat, ..old });
        update plan = Some(Plan { done: plan.done.put(k, true), ..plan });
    } }

    transition!{ release(p: bool) {
        require(!pre.stopped.contains(p));
        update plan = if pre.plan is Some && pre.plan->Some_0.writer == p { None } else { pre.plan };
        update locks = Map::new(pre.locks.dom().filter(|n: int| pre.locks[n] != p), |n: int| pre.locks[n]);
        update observed = Map::new(pre.observed.dom().filter(|n: int| pre.locks[n] != p), |n: int| pre.observed[n]);
    } }

    transition!{ crash(p: bool) { update stopped = pre.stopped.insert(p); } }
    transition!{ read(k: bool) { update consistent_read = pre.cells.at(k).visible() == pre.cells.at(k).value; } }

    #[invariant]
    pub open spec fn reader_sees_publications(&self) -> bool {
        self.consistent_read && self.cells.a.visible() == self.cells.a.value && self.cells.b.visible() == self.cells.b.value
    }

    #[invariant]
    pub open spec fn checked_before_publish(&self) -> bool {
        self.plan is Some ==> held(self.locks, self.plan->Some_0.writer, self.plan->Some_0.edits)
    }

    #[invariant]
    pub open spec fn observations_hold_until_barrier(&self) -> bool {
        (self.plan is Some ==> self.observed.dom().is_empty())
        && forall |n: int| #[trigger] self.observed.dom().contains(n) ==> {
            self.locks.dom().contains(n) && (n == 0 || n == 1) && self.observed[n] == self.cells.at(n == 1)
        }
    }

    #[invariant]
    pub open spec fn no_stale_write(&self) -> bool {
        self.plan is Some ==> {
            let plan = self.plan->Some_0;
            plan.fresh(self.cells.a, false) && plan.fresh(self.cells.b, true)
        }
    }

    #[inductive(start)] fn start_ok(post: Self, loose: Pair<Option<int>>, packed: Pair<Option<int>>) { }
    #[inductive(take)] fn take_ok(pre: Self, post: Self, p: bool, lock: int) { }
    #[inductive(observe)] fn observe_ok(pre: Self, post: Self, p: bool, k: bool) { }
    #[inductive(check)] fn check_ok(pre: Self, post: Self, p: bool, expected: Pair<Option<int>>, edits: Pair<Option<int>>) {
        assert(pre.observed[0] == pre.cells.a && pre.observed[1] == pre.cells.b);
    }
    #[inductive(remove_packed)] fn remove_packed_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(publish_loose)] fn publish_loose_ok(pre: Self, post: Self, p: bool, k: bool) { }
    #[inductive(release)] fn release_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(crash)] fn crash_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(read)] fn read_ok(pre: Self, post: Self, k: bool) { }
} }

// Used by Prepared::commit for final checks and again for packed-before-loose deletion.
fn order(ready: Result<(), u8>, changed: Result<(), u8>) -> (ret: Result<(), u8>)
    ensures ret == if ready is Err { ready } else { changed },
{
    order::after(ready, || -> (r: Result<(), u8>) requires ready is Ok, ensures r == changed { changed })
}
}
