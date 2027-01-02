//! An existing, unsplit index with an optimistic writer and a locked reader-writer.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/commands/src/effects/index/order.rs"]
mod order;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
state_machine! { IndexLock {
    fields {
        pub lock: Option<bool>, // false: fori, true: Git
        pub stopped: Set<bool>,
        pub live: nat,
        pub planned: Option<nat>,
        pub observed: Option<nat>,
        pub checked: bool,
        pub complete: bool,
        pub flushed: bool,
        pub closed: bool,
        pub last_replaced: Option<nat>,
        pub last_checked: Option<nat>,
        pub live_complete: bool,
        pub live_flushed: bool,
        pub sync: bool,
        pub powered_off: bool,
    }
    init! { start(sync: bool) {
        init lock = None;
        init stopped = Set::empty();
        init live = 0;
        init planned = None;
        init observed = None;
        init checked = false;
        init complete = false;
        init flushed = false;
        init closed = false;
        init last_replaced = None;
        init last_checked = None;
        init live_complete = true;
        init live_flushed = true;
        init sync = sync;
        init powered_off = false;
    } }
    // A planned fori edit can precede the lock. Git reads its base with the lock.
    transition! { plan() {
        require(pre.lock is None && !pre.stopped.contains(false));
        update planned = Some(pre.live);
    } }
    transition! { create(p: bool) {
        require(pre.lock is None && !pre.stopped.contains(p));
        update lock = Some(p);
        update checked = false;
        update complete = false;
        update flushed = false;
        update closed = false;
        update observed = if p { None } else { pre.planned };
    } }
    transition! { git_read() {
        require(pre.lock == Some(true) && !pre.stopped.contains(true));
        update observed = Some(pre.live);
    } }
    transition! { write_last(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p) && !pre.closed);
        update complete = true;
    } }
    transition! { flush(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p) && pre.complete && !pre.closed);
        update flushed = true;
    } }
    transition! { close(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        update closed = true;
    } }
    transition! { compare(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p) && pre.closed);
        require(pre.observed == Some(pre.live));
        update checked = true;
    } }
    transition! { rename(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        require(pre.checked && pre.complete && pre.closed && (!pre.sync || pre.flushed));
        update last_replaced = Some(pre.live);
        update last_checked = pre.observed;
        update live = pre.live + 1;
        update live_complete = pre.complete;
        update live_flushed = pre.flushed;
        update lock = None;
        update checked = false;
        update observed = None;
    } }
    transition! { unlink_lock(p: bool) {
        require(pre.lock == Some(p) && !pre.stopped.contains(p));
        update lock = None;
        update checked = false;
        update observed = None;
    } }
    transition! { stop(p: bool) { update stopped = pre.stopped.insert(p); } }
    // Recover with the latest rename persisted but potentially without its data.
    transition! { power_loss() {
        update stopped = pre.stopped.insert(false).insert(true);
        update powered_off = true;
        update live_complete = pre.live_flushed;
    } }

    #[invariant]
    pub open spec fn comparison_stays_current(&self) -> bool {
        self.checked ==> self.lock is Some && self.observed == Some(self.live)
    }
    #[invariant]
    pub open spec fn did_not_replace_stale_base(&self) -> bool {
        self.last_replaced == self.last_checked
    }
    #[invariant]
    pub open spec fn no_torn_live_index(&self) -> bool {
        (self.sync || !self.powered_off) ==> self.live_complete
    }
    #[invariant]
    pub open spec fn synced_images(&self) -> bool { self.sync ==> self.live_flushed }

    #[inductive(start)] fn start_ok(post: Self, sync: bool) {}
    #[inductive(plan)] fn plan_ok(pre: Self, post: Self) {}
    #[inductive(create)] fn create_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(git_read)] fn read_ok(pre: Self, post: Self) {}
    #[inductive(write_last)] fn write_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(flush)] fn flush_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(close)] fn close_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(compare)] fn compare_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(rename)] fn rename_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(unlink_lock)] fn unlink_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(stop)] fn stop_ok(pre: Self, post: Self, p: bool) {}
    #[inductive(power_loss)] fn power_ok(pre: Self, post: Self) {}
} }

// The production barrier has the same admission rule as compare/rename above.
fn install(observed: bool) -> (renamed: Result<(), u8>)
    ensures renamed is Ok <==> observed,
{
    order::install(if observed { Ok(()) } else { Err(1u8) }, false,
        |absent: bool| -> (r: Result<(), u8>) ensures r is Ok { Ok(()) })
}
}
