//! F224: one target and two cooperative writers, identified by a boolean.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/refs/src/table/write/publication.rs"]
mod publication;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
// Abstract byte images; a partially written draft is not an image of the target.
pub enum Image { Part, Whole(int) }

pub struct Edit {
    pub read_at: nat,
    pub expected: int,
    pub value: int,
}

pub enum Phase { Taken, Read(nat), Decided(Edit), Written(Edit), Compared(Edit) }

pub open spec fn value(versions: Seq<Edit>, initial: int, n: int) -> int {
    if n == 0 { initial } else { versions[n - 1].value }
}

// Core's exclusive .lock creation is take, and the rename consumes the lock.
// Ref preparation reads under that lock, chooses a new list, then stages and
// seals the draft. Installed::check_tables compares the live list again.
state_machine!{ Replace {
    fields {
        pub initial: int,
        pub visible: Image,
        pub versions: Seq<Edit>,
        pub holders: Map<bool, Phase>,
        pub draft: Image,
        pub stopped: Set<bool>,
    }

    init!{ start(initial: int) {
        init initial = initial;
        init visible = Image::Whole(initial);
        init versions = Seq::empty();
        init holders = Map::empty();
        init draft = Image::Part;
        init stopped = Set::empty();
    } }

    transition!{ take(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().is_empty());
        update holders = pre.holders.insert(p, Phase::Taken);
        update draft = Image::Part;
    } }

    transition!{ read(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Taken);
        update holders = pre.holders.insert(p, Phase::Read(pre.versions.len()));
    } }

    transition!{ decide(p: bool, expected: int, new_value: int) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Read);
        let edit = Edit { read_at: pre.holders[p]->Read_0, expected, value: new_value };
        update holders = pre.holders.insert(p, Phase::Decided(edit));
    } }

    transition!{ write_part(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Decided);
        update draft = Image::Part;
    } }

    transition!{ seal(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Decided);
        let edit = pre.holders[p]->Decided_0;
        update draft = Image::Whole(edit.value);
        update holders = pre.holders.insert(p, Phase::Written(edit));
    } }

    transition!{ compare(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Written);
        let edit = pre.holders[p]->Written_0;
        require(pre.visible == Image::Whole(edit.expected));
        update holders = pre.holders.insert(p, Phase::Compared(edit));
    } }

    transition!{ rename(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p) && pre.holders[p] is Compared);
        update visible = pre.draft;
        update versions = pre.versions.push(pre.holders[p]->Compared_0);
        update holders = pre.holders.remove(p);
    } }

    transition!{ abort(p: bool) {
        require(!pre.stopped.contains(p) && pre.holders.dom().contains(p));
        update holders = pre.holders.remove(p);
    } }

    // A hard stop can leave the lock behind. A graceful abort may remove it.
    transition!{ stop(p: bool) {
        update stopped = pre.stopped.insert(p);
    } }

    #[invariant]
    pub open spec fn exclusive(&self) -> bool {
        !(self.holders.dom().contains(false) && self.holders.dom().contains(true))
    }

    #[invariant]
    pub open spec fn coherent(&self) -> bool {
        forall |p: bool| #[trigger] self.holders.dom().contains(p) ==> match self.holders[p] {
            Phase::Taken => true,
            Phase::Read(n) => n == self.versions.len(),
            Phase::Decided(edit) => edit.read_at == self.versions.len(),
            Phase::Written(edit) => edit.read_at == self.versions.len() && self.draft == Image::Whole(edit.value),
            Phase::Compared(edit) => edit.read_at == self.versions.len() && self.draft == Image::Whole(edit.value)
                && self.visible == Image::Whole(edit.expected),
        }
    }

    #[invariant]
    pub open spec fn only_complete_commits_visible(&self) -> bool {
        self.visible == Image::Whole(value(self.versions, self.initial, self.versions.len() as int))
    }

    // Every committed update used the immediately preceding generation and
    // compared against its value, including when the predecessor was a peer.
    #[invariant]
    pub open spec fn no_stale_commit(&self) -> bool {
        forall |i: int| 0 <= i < self.versions.len() ==> {
            let edit = #[trigger] self.versions[i];
            edit.read_at == i && edit.expected == value(self.versions, self.initial, i)
        }
    }

    #[inductive(start)] fn start_ok(post: Self, initial: int) { }
    #[inductive(take)] fn take_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(read)] fn read_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(decide)] fn decide_ok(pre: Self, post: Self, p: bool, expected: int, new_value: int) { }
    #[inductive(write_part)] fn write_part_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(seal)] fn seal_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(compare)] fn compare_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(rename)] fn rename_ok(pre: Self, post: Self, p: bool) {
        assert(pre.holders.dom().contains(p));
        assert(pre.coherent());
        assert forall |i: int| 0 <= i < post.versions.len() implies {
            let edit = #[trigger] post.versions[i];
            edit.read_at == i && edit.expected == value(post.versions, post.initial, i)
        } by {
            if i < pre.versions.len() {
                assert(pre.versions[i] == post.versions[i]);
            }
        }
    }
    #[inductive(abort)] fn abort_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(stop)] fn stop_ok(pre: Self, post: Self, p: bool) { }
} }

// The actual final dispatcher must not call the rename callback if the
// preceding comparison or the final draft-ownership check failed.
fn handoff(compare: Result<(), u8>, owns_draft: Result<(), u8>) -> (ret: Result<(), u8>)
    ensures ret is Ok <==> compare is Ok && owns_draft is Ok,
{
    publication::finish(compare, || -> (r: Result<(), u8>) ensures r == owns_draft { owns_draft },
        |e: u8| -> (r: u8) ensures r == e { e },
        || -> (r: Result<(), u8>)
            requires compare is Ok && owns_draft is Ok,
            ensures r == Ok(()),
        { Ok(()) })
}
}
