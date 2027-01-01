//! F229: one regular leaf and its private preimage, with a peer and stop.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/work/src/checkout/order.rs"]
mod order;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
pub enum Bytes { Original, Peer, Output }

state_machine!{ ReplaceLeaf {
    fields {
        pub path: Option<Bytes>,
        pub kept: Option<Bytes>,
        pub local: bool,
        pub indexed: bool,
        pub released: Option<Bytes>,
        pub original_owed: bool,
        pub peer_owed: bool,
        pub verified: bool,
        pub installed: bool,
        pub discarded: bool,
        pub published: bool,
        pub stopped: bool,
        pub reported: bool,
    }

    // Original is the generation observed at decision time. A local discard
    // or a clean raw match to the index authorizes that generation only.
    init!{ start(local: bool, indexed: bool) {
        init path = Some(Bytes::Original);
        init kept = None;
        init local = local;
        init indexed = indexed;
        init released = None;
        init original_owed = true;
        init peer_owed = false;
        init verified = false;
        init installed = false;
        init discarded = false;
        init published = false;
        init stopped = false;
        init reported = false;
    } }

    transition!{ move_aside() {
        require(!pre.stopped && pre.kept is None && !pre.installed && pre.path is Some);
        update path = None;
        update kept = pre.path;
        update verified = false;
    } }

    transition!{ verify_moved() {
        require(!pre.stopped && pre.kept == Some(Bytes::Original) && !pre.installed);
        update verified = true;
    } }

    transition!{ install() {
        require(!pre.stopped && pre.verified && !pre.installed && pre.path is None);
        update path = Some(Bytes::Output);
        update installed = true;
    } }

    transition!{ publish() {
        require(!pre.stopped && pre.installed);
        update published = true;
    } }

    // The final identity/size/times check and unlink are one modeled step.
    transition!{ release() {
        require(!pre.stopped && pre.installed && pre.kept is Some);
        require(pre.kept == Some(Bytes::Original));
        require((pre.local || pre.indexed) && (!pre.local || pre.published));
        update released = pre.kept;
        update kept = None;
    } }

    transition!{ discard_output() {
        require(!pre.stopped && pre.installed && pre.path == Some(Bytes::Output));
        update path = None;
        update discarded = true;
    } }

    transition!{ restore() {
        require(!pre.stopped && pre.kept is Some && pre.path is None);
        require(!pre.installed || pre.discarded);
        update path = pre.kept;
        update kept = None;
        update verified = false;
    } }

    // A peer may withdraw bytes it independently overwrites or removes.
    transition!{ peer_path(write: bool) {
        update original_owed = pre.original_owed && pre.path != Some(Bytes::Original);
        update peer_owed = write || (pre.peer_owed && pre.path != Some(Bytes::Peer));
        update path = if write { Some(Bytes::Peer) } else { None };
    } }

    // An already open descriptor can still address the moved inode.
    transition!{ peer_held() {
        require(pre.kept is Some);
        update original_owed = pre.original_owed && pre.kept != Some(Bytes::Original);
        update peer_owed = true;
        update kept = Some(Bytes::Peer);
        update verified = false;
    } }

    transition!{ refuse() {
        require(!pre.stopped && (pre.kept == Some(Bytes::Peer) || pre.path == Some(Bytes::Peer)));
        update reported = true;
        update stopped = true;
    } }

    transition!{ stop() { update stopped = true; } }

    #[invariant]
    pub open spec fn recoverable(&self) -> bool {
        (self.original_owed ==> self.released == Some(Bytes::Original) || self.path == Some(Bytes::Original)
            || self.kept == Some(Bytes::Original))
        && (self.peer_owed ==> self.path == Some(Bytes::Peer) || self.kept == Some(Bytes::Peer))
    }

    #[invariant]
    pub open spec fn authorized_release(&self) -> bool {
        self.released is Some ==> self.released == Some(Bytes::Original)
            && (self.local || self.indexed) && (!self.local || self.published)
    }

    #[invariant]
    pub open spec fn report_ends_replacement(&self) -> bool { self.reported ==> self.stopped }

    #[inductive(start)] fn start_ok(post: Self, local: bool, indexed: bool) {}
    #[inductive(move_aside)] fn move_ok(pre: Self, post: Self) {}
    #[inductive(verify_moved)] fn verify_ok(pre: Self, post: Self) {}
    #[inductive(install)] fn install_ok(pre: Self, post: Self) {}
    #[inductive(publish)] fn publish_ok(pre: Self, post: Self) {}
    #[inductive(release)] fn release_ok(pre: Self, post: Self) {}
    #[inductive(discard_output)] fn discard_ok(pre: Self, post: Self) {}
    #[inductive(restore)] fn restore_ok(pre: Self, post: Self) {}
    #[inductive(peer_path)] fn peer_path_ok(pre: Self, post: Self, write: bool) {}
    #[inductive(peer_held)] fn peer_held_ok(pre: Self, post: Self) {}
    #[inductive(refuse)] fn refuse_ok(pre: Self, post: Self) {}
    #[inductive(stop)] fn stop_ok(pre: Self, post: Self) {}
} }

fn dispatch(check: Result<(), u8>, effect: Result<(), u8>) -> (r: Result<(), u8>)
    ensures r == if check is Ok { effect } else { check },
{
    order::after(check, || -> (r: Result<(), u8>) ensures r == effect { effect })
}

fn local_release(published: bool, opened: bool, deletion: bool) -> (r: bool)
    ensures r ==> published && (opened || deletion),
{
    order::release(true, published, opened, deletion)
}
}
