//! F228: two writers and one reader of a reftable manifest, for an arbitrary reference.
#![feature(proc_macro_hygiene)]
#![allow(non_snake_case)]
#[path = "../../crates/fori/refs/src/publish/order.rs"]
mod order;
#[path = "../../crates/fori/refs/src/table/write/publication.rs"]
mod publication;

use verus_state_machines_macros::state_machine;
use vstd::prelude::*;

verus! {
// None is no row; Some(None) is a deletion. Compaction must preserve tombstones.
pub type Row = Option<Option<int>>;

pub open spec fn winner(rows: Seq<Row>) -> Row
    decreases rows.len(),
{
    if rows.len() == 0 { None }
    else if rows.last() is Some { rows.last() }
    else { winner(rows.drop_last()) }
}

proof fn join(left: Seq<Row>, right: Seq<Row>)
    ensures winner(left + right) == if winner(right) is Some { winner(right) } else { winner(left) },
    decreases right.len(),
{
    if right.len() == 0 {
        assert(left + right =~= left);
    } else {
        assert((left + right).last() == right.last());
        if right.last() is None {
            assert((left + right).drop_last() =~= left + right.drop_last());
            join(left, right.drop_last());
        }
    }
}

state_machine! { TableTx {
    fields {
        pub lock: Option<bool>,
        pub stopped: Set<bool>,
        pub live: Seq<Row>,
        pub committed: Row,
        pub snapshot: Option<Seq<Row>>,
        pub segments: Map<bool, Seq<Row>>,
        pub read_view: Option<Seq<Row>>,
        pub read_value: Row,
    }

    init!{ start() {
        init lock = None;
        init stopped = Set::empty();
        init live = Seq::empty();
        init committed = None;
        init snapshot = None;
        init segments = Map::empty();
        init read_view = None;
        init read_value = None;
    } }

    transition!{ take(p: bool) {
        require(!pre.stopped.contains(p) && pre.lock is None);
        update lock = Some(p);
    } }

    transition!{ read_locked(p: bool) {
        require(!pre.stopped.contains(p) && pre.lock == Some(p));
        update snapshot = Some(pre.live);
    } }

    transition!{ append(p: bool, expected: Row, update: Option<int>) {
        require(!pre.stopped.contains(p) && pre.lock == Some(p));
        require(pre.snapshot == Some(pre.live) && expected == pre.committed);
        update live = pre.live.push(Some(update));
        update committed = Some(update);
        update snapshot = None;
        update lock = None;
    } }

    // Member locks and immutable file generations are abstracted by the saved segment.
    transition!{ select(p: bool, start: int, end: int) {
        require(!pre.stopped.contains(p) && pre.lock == Some(p) && pre.snapshot == Some(pre.live));
        require(0 <= start < end <= pre.live.len());
        update segments = pre.segments.insert(p, pre.live.subrange(start, end));
        update snapshot = None;
        update lock = None;
    } }

    transition!{ compact(p: bool, start: int, end: int) {
        require(!pre.stopped.contains(p) && pre.lock == Some(p) && pre.snapshot == Some(pre.live));
        require(0 <= start < end <= pre.live.len() && pre.segments.dom().contains(p));
        let selected = pre.segments[p];
        require(pre.live.subrange(start, end) =~= selected);
        update live = pre.live.take(start).push(winner(selected)) + pre.live.skip(end);
        update snapshot = None;
        update lock = None;
        update segments = pre.segments.remove(p);
    } }

    transition!{ crash(p: bool) { update stopped = pre.stopped.insert(p); } }
    transition!{ abandon(p: bool) {
        require(!pre.stopped.contains(p) && pre.lock == Some(p));
        update snapshot = None;
        update lock = None;
    } }

    transition!{ reader_pin() {
        update read_view = Some(pre.live);
        update read_value = pre.committed;
    } }

    #[invariant]
    pub open spec fn last_publication(&self) -> bool { winner(self.live) == self.committed }

    #[invariant]
    pub open spec fn coherent_snapshot(&self) -> bool {
        self.snapshot is Some ==> self.lock is Some && self.snapshot == Some(self.live)
    }

    #[invariant]
    pub open spec fn coherent_read(&self) -> bool {
        self.read_view is Some ==> winner(self.read_view->Some_0) == self.read_value
    }

    #[inductive(start)] fn start_ok(post: Self) { }
    #[inductive(take)] fn take_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(read_locked)] fn read_locked_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(append)] fn append_ok(pre: Self, post: Self, p: bool, expected: Row, update: Option<int>) { }
    #[inductive(select)] fn select_ok(pre: Self, post: Self, p: bool, start: int, end: int) { }
    #[inductive(compact)] fn compact_ok(pre: Self, post: Self, p: bool, start: int, end: int) {
        let prefix = pre.live.take(start);
        let segment = pre.segments[p];
        let suffix = pre.live.skip(end);
        assert(pre.live =~= (prefix + segment) + suffix);
        let compacted = seq![winner(segment)];
        assert(post.live =~= (prefix + compacted) + suffix);
        join(prefix, segment);
        join(prefix, compacted);
        join(prefix + segment, suffix);
        join(prefix + compacted, suffix);
        assert(compacted.drop_last() =~= Seq::empty());
        reveal_with_fuel(winner, 2);
        assert(winner(compacted) == winner(segment));
    }
    #[inductive(crash)] fn crash_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(abandon)] fn abandon_ok(pre: Self, post: Self, p: bool) { }
    #[inductive(reader_pin)] fn reader_pin_ok(pre: Self, post: Self) { }
} }

fn splice(start: Option<usize>, count: usize, latest: usize, base: bool) -> (ret: Result<std::ops::Range<usize>, order::SegmentError>)
    ensures
        ret is Ok ==> ret->Ok_0.end <= latest && ret->Ok_0.end - ret->Ok_0.start == count,
        base && ret is Ok ==> ret->Ok_0.start == 0,
{
    order::segment(start, count, latest, base)
}

fn publish(compared: Result<(), u8>, owns: Result<(), u8>) -> (ret: Result<(), u8>)
    ensures ret is Ok <==> compared is Ok && owns is Ok,
{
    publication::finish(compared, || -> (r: Result<(), u8>) ensures r == owns { owns },
        |error: u8| -> (r: u8) ensures r == error { error },
        || -> (r: Result<(), u8>) requires compared is Ok && owns is Ok, ensures r == Ok(()) { Ok(()) })
}
}
