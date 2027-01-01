//! F231: one pinned reader and a staged writer, allowing a prior peer update.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/commands/src/effects/index/order.rs"]
mod order;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
pub enum Image { Whole(u8), Partial }

state_machine!{ Index {
    fields {
        pub live: Image,
        pub base: Option<Image>,
        pub draft: Image,
        pub replaced: Option<Image>,
        pub pinned: Option<Image>,
        pub head: Option<Image>,
        pub tail: Option<Image>,
    }

    init!{ start() {
        init live = Image::Whole(0);
        init base = None;
        init draft = Image::Partial;
        init replaced = None;
        init pinned = None;
        init head = None;
        init tail = None;
    } }

    transition!{ plan() {
        require(pre.base is None);
        update base = Some(pre.live);
    } }

    transition!{ peer() {
        require(pre.live == Image::Whole(0));
        update live = Image::Whole(1);
    } }

    transition!{ seal() {
        require(pre.base is Some);
        update draft = Image::Whole(2);
    } }

    // Under .lock: compare the captured generation and atomically rename.
    transition!{ publish() {
        require(pre.replaced is None && pre.base == Some(pre.live) && pre.draft is Whole);
        update replaced = Some(pre.live);
        update live = pre.draft;
    } }

    transition!{ open() {
        require(pre.pinned is None);
        update pinned = Some(pre.live);
    } }

    transition!{ read_head() {
        require(pre.pinned is Some && pre.head is None);
        update head = pre.pinned;
    } }

    transition!{ read_tail() {
        require(pre.head is Some && pre.tail is None);
        update tail = pre.pinned;
    } }

    #[invariant]
    pub open spec fn only_complete_images(&self) -> bool {
        self.live is Whole && (self.pinned is Some ==> self.pinned->Some_0 is Whole)
    }

    #[invariant]
    pub open spec fn one_generation(&self) -> bool {
        (self.head is Some ==> self.head == self.pinned) &&
        (self.tail is Some ==> self.tail == self.head && self.tail == self.pinned)
    }

    #[invariant]
    pub open spec fn no_stale_publish(&self) -> bool {
        self.replaced is Some ==> self.replaced == self.base
    }

    #[inductive(start)] fn start_ok(post: Self) {}
    #[inductive(plan)] fn plan_ok(pre: Self, post: Self) {}
    #[inductive(peer)] fn peer_ok(pre: Self, post: Self) {}
    #[inductive(seal)] fn seal_ok(pre: Self, post: Self) {}
    #[inductive(publish)] fn publish_ok(pre: Self, post: Self) {}
    #[inductive(open)] fn open_ok(pre: Self, post: Self) {}
    #[inductive(read_head)] fn head_ok(pre: Self, post: Self) {}
    #[inductive(read_tail)] fn tail_ok(pre: Self, post: Self) {}
} }

fn dispatch(check: Result<(), u8>, absent: bool) -> (r: Result<(), u8>)
    ensures r == if check is Err { check } else if absent { Ok(()) } else { Err(1) },
{
    order::install(check, absent, |a: bool| -> (r: Result<(), u8>) ensures r == if a { Ok(()) } else { Err(1u8) } {
        if a { Ok(()) } else { Err(1u8) }
    })
}

fn read(complete: bool, stable: bool, detached: bool) -> (r: bool)
    ensures
        r ==> complete && (stable || detached),
        complete && detached ==> r,
{
    order::readable(complete, stable, detached)
}
}
