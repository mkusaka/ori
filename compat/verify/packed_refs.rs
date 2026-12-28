//! O08 and O09 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source
//! files.

#![feature(proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

#[path = "../../crates/gitcore/src/refs/packed_backend/records.rs"]
mod records;
#[path = "../../crates/gitcore/src/refs/packed_backend/merge.rs"]
mod packed_merge;
mod slices;
use slices::{number_order, slice_order, slice_order_equal, slice_order_reversed, slice_order_transitive};

verus! {

// O08

/// The rest of the line from `at` on, without the newline.
#[verifier::opaque]
pub open spec fn line_at(buf: Seq<u8>, at: int) -> Seq<u8>
    decreases buf.len() - at,
{
    if at < 0 || at >= buf.len() || buf[at] == 0x0a { Seq::empty() } else { seq![buf[at]] + line_at(buf, at + 1) }
}

/// The name of the record at `rec`.
pub open spec fn name_of(buf: Seq<u8>, hexsz: int, rec: int) -> Seq<u8> {
    line_at(buf, rec + hexsz + 1)
}

/// A record starts here, behind another line.
pub open spec fn starts_behind(buf: Seq<u8>, p: int) -> bool {
    0 < p < buf.len() && buf[p - 1] == 0x0a && buf[p] != 0x5e
}

/// A record of the file, whose first one is at `begin`.
pub open spec fn starts(buf: Seq<u8>, begin: int, p: int) -> bool {
    begin <= p < buf.len() && (p == begin || starts_behind(buf, p))
}

pub open spec fn boundary(buf: Seq<u8>, begin: int, p: int) -> bool {
    p == buf.len() || starts(buf, begin, p)
}

/// The names of the records ascend. The same name may come again.
pub open spec fn sorted(buf: Seq<u8>, begin: int, hexsz: int) -> bool {
    forall|p: int, q: int|
        p < q && #[trigger] starts(buf, begin, p) && #[trigger] starts(buf, begin, q)
            ==> slice_order(name_of(buf, hexsz, p), name_of(buf, hexsz, q)) != Ordering::Greater
}

/// The order of names, but that without `start` those that `refname` is a proper prefix of are less than it.
#[verifier::opaque]
pub open spec fn record_order(name: Seq<u8>, refname: Seq<u8>, start: bool) -> Ordering
    decreases name.len(),
{
    if name.len() == 0 || refname.len() == 0 {
        if name.len() > 0 && !start { Ordering::Less } else { number_order(name.len() as int, refname.len() as int) }
    } else if name[0] != refname[0] {
        number_order(name[0] as int, refname[0] as int)
    } else {
        record_order(name.drop_first(), refname.drop_first(), start)
    }
}

/// The records in front of `end` come before `refname`. Without `start`, it can be there itself.
pub open spec fn before(buf: Seq<u8>, begin: int, hexsz: int, end: int, refname: Seq<u8>, start: bool) -> bool {
    forall|p: int| p < end && #[trigger] starts(buf, begin, p) ==> {
        ||| record_order(name_of(buf, hexsz, p), refname, start) == Ordering::Less
        ||| !start && name_of(buf, hexsz, p) == refname
    }
}

/// The records from `from` on come after `refname`.
pub open spec fn after(buf: Seq<u8>, begin: int, hexsz: int, from: int, refname: Seq<u8>, start: bool) -> bool {
    forall|p: int| from <= p && #[trigger] starts(buf, begin, p)
        ==> record_order(name_of(buf, hexsz, p), refname, start) == Ordering::Greater
}

/// With `start` this is the order of names.
proof fn record_order_with_start(name: Seq<u8>, refname: Seq<u8>)
    ensures
        record_order(name, refname, true) == slice_order(name, refname),
    decreases name.len(),
{
    reveal(record_order);
    if name.len() > 0 && refname.len() > 0 {
        record_order_with_start(name.drop_first(), refname.drop_first());
    }
}

/// Without it only the names that go on behind `refname` have another place.
proof fn record_order_without_start(name: Seq<u8>, refname: Seq<u8>)
    ensures
        record_order(name, refname, false) == if refname.len() < name.len() && name.take(refname.len() as int) == refname {
            Ordering::Less
        } else {
            slice_order(name, refname)
        },
    decreases name.len(),
{
    reveal(record_order);
    let n = refname.len() as int;
    if name.len() > 0 && n > 0 {
        record_order_without_start(name.drop_first(), refname.drop_first());
        if n < name.len() {
            assert(name.take(n).drop_first() =~= name.drop_first().take(n - 1));
            assert(name.take(n)[0] == name[0]);
            if name[0] == refname[0] && name.drop_first().take(n - 1) == refname.drop_first() {
                assert forall|i: int| 0 <= i < n implies #[trigger] name.take(n)[i] == refname[i] by {
                    if i > 0 {
                        assert(name.drop_first().take(n - 1)[i - 1] == refname.drop_first()[i - 1]);
                    }
                }
                assert(name.take(n) =~= refname);
            }
        }
    } else if name.len() > 0 {
        assert(name.take(n) =~= refname);
    }
}

proof fn record_order_equal(name: Seq<u8>, refname: Seq<u8>, start: bool)
    ensures
        record_order(name, refname, start) == Ordering::Equal <==> name == refname,
{
    record_order_with_start(name, refname);
    record_order_without_start(name, refname);
    slice_order_equal(name, refname);
}

/// What the answer for one record says about a name `a` before and a name `b` behind it.
proof fn record_order_ascends(a: Seq<u8>, b: Seq<u8>, refname: Seq<u8>, start: bool)
    requires
        slice_order(a, b) != Ordering::Greater,
    ensures
        record_order(b, refname, start) == Ordering::Less ==> record_order(a, refname, start) == Ordering::Less || !start && a == refname,
        record_order(a, refname, start) == Ordering::Greater ==> record_order(b, refname, start) == Ordering::Greater,
    decreases a.len(),
{
    reveal(record_order);
    record_order_equal(a, refname, start);
    if a.len() > 0 && b.len() > 0 && refname.len() > 0 && a[0] == b[0] {
        record_order_ascends(a.drop_first(), b.drop_first(), refname.drop_first(), start);
        record_order_equal(a.drop_first(), refname.drop_first(), start);
    }
}

proof fn line_goes_on(buf: Seq<u8>, at: int)
    requires
        0 <= at,
    ensures
        line_at(buf, at).len() == 0 <==> at >= buf.len() || buf[at] == 0x0a,
        line_at(buf, at).len() > 0 ==> line_at(buf, at)[0] == buf[at] && line_at(buf, at).drop_first() == line_at(buf, at + 1),
{
    reveal(line_at);
    if at < buf.len() && buf[at] != 0x0a {
        assert(line_at(buf, at).drop_first() =~= line_at(buf, at + 1));
    }
}

/// One step of `cmp_packed_refname()`.
pub broadcast proof fn next_of_lines(r1: Seq<u8>, r2: Seq<u8>, i: int)
    requires
        0 <= i,
    ensures
        #![trigger slice_order(line_at(r1, i), line_at(r2, i)), r1[i]]
        ({
            let c1 = if i < r1.len() { r1[i] } else { 0x0a };
            let c2 = if i < r2.len() { r2[i] } else { 0x0a };
            slice_order(line_at(r1, i), line_at(r2, i)) == if c1 == 0x0a || c2 == 0x0a {
                number_order(if c1 == 0x0a { 0 } else { 1 }, if c2 == 0x0a { 0 } else { 1 })
            } else if c1 != c2 {
                number_order(c1 as int, c2 as int)
            } else {
                slice_order(line_at(r1, i + 1), line_at(r2, i + 1))
            }
        }),
{
    line_goes_on(r1, i);
    line_goes_on(r2, i);
}

/// One step of `cmp_record_to_refname()`.
pub broadcast proof fn next_of_record(buf: Seq<u8>, at: int, refname: Seq<u8>, i: int, start: bool)
    requires
        0 <= at,
        0 <= i <= refname.len(),
    ensures
        #![trigger record_order(line_at(buf, at), refname.skip(i), start), buf[at]]
        record_order(line_at(buf, at), refname.skip(i), start) == if at >= buf.len() || buf[at] == 0x0a {
            if i < refname.len() { Ordering::Less } else { Ordering::Equal }
        } else if i == refname.len() {
            if start { Ordering::Greater } else { Ordering::Less }
        } else if buf[at] != refname[i] {
            number_order(buf[at] as int, refname[i] as int)
        } else {
            record_order(line_at(buf, at + 1), refname.skip(i + 1), start)
        },
{
    reveal(record_order);
    line_goes_on(buf, at);
    if i < refname.len() {
        assert(refname.skip(i).drop_first() =~= refname.skip(i + 1));
    }
}

pub broadcast proof fn whole_name(name: Seq<u8>, i: int)
    requires
        i == 0,
    ensures
        #[trigger] name.skip(i) == name,
{
    assert(name.skip(i) =~= name);
}

pub broadcast proof fn equal_is_found(buf: Seq<u8>, hexsz: int, rec: int, refname: Seq<u8>, start: bool)
    ensures
        #[trigger] record_order(name_of(buf, hexsz, rec), refname, start) == Ordering::Equal <==> name_of(buf, hexsz, rec) == refname,
{
    record_order_equal(name_of(buf, hexsz, rec), refname, start);
}

/// The search can go on behind the record at `rec`.
pub broadcast proof fn all_before(buf: Seq<u8>, begin: int, hexsz: int, rec: int, end: int, refname: Seq<u8>, start: bool)
    requires
        sorted(buf, begin, hexsz),
        starts(buf, begin, rec),
        #[trigger] record_order(name_of(buf, hexsz, rec), refname, start) == Ordering::Less,
        forall|q: int| rec < q < end ==> !starts_behind(buf, q),
    ensures
        #[trigger] before(buf, begin, hexsz, end, refname, start),
{
    assert forall|p: int| p < end && #[trigger] starts(buf, begin, p) implies {
        ||| record_order(name_of(buf, hexsz, p), refname, start) == Ordering::Less
        ||| !start && name_of(buf, hexsz, p) == refname
    } by {
        assert(p <= rec);
        if p < rec {
            record_order_ascends(name_of(buf, hexsz, p), name_of(buf, hexsz, rec), refname, start);
        }
    }
}

/// The search can go on in front of the record at `rec`.
pub broadcast proof fn all_after(buf: Seq<u8>, begin: int, hexsz: int, rec: int, refname: Seq<u8>, start: bool)
    requires
        sorted(buf, begin, hexsz),
        starts(buf, begin, rec),
        record_order(name_of(buf, hexsz, rec), refname, start) == Ordering::Greater,
    ensures
        #[trigger] after(buf, begin, hexsz, rec, refname, start),
{
    assert forall|p: int| rec <= p && #[trigger] starts(buf, begin, p) implies record_order(name_of(buf, hexsz, p), refname, start)
        == Ordering::Greater by {
        if rec < p {
            record_order_ascends(name_of(buf, hexsz, rec), name_of(buf, hexsz, p), refname, start);
        }
    }
}

pub broadcast group line_laws {
    next_of_lines,
    next_of_record,
    whole_name,
}

pub broadcast group search_laws {
    equal_is_found,
    all_before,
    all_after,
}

/// `cmp_packed_refname()` is a total order on names: equal only for the same name, one of two different ones is less, and transitive.
proof fn names_have_a_total_order(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    ensures
        slice_order(a, b) == Ordering::Equal <==> a == b,
        slice_order(a, b) == Ordering::Less <==> slice_order(b, a) == Ordering::Greater,
        slice_order(a, b) == Ordering::Less && slice_order(b, c) == Ordering::Less ==> slice_order(a, c) == Ordering::Less,
{
    slice_order_equal(a, b);
    slice_order_reversed(a, b);
    if slice_order(a, b) == Ordering::Less && slice_order(b, c) == Ordering::Less {
        slice_order_transitive(a, b, c);
    }
}

/// `find_location()` with `start` finds a record exactly if there is one: if it says where the name would be, no record has it, and all
/// others are on the side where they belong.
proof fn not_found_is_not_there(buf: Seq<u8>, begin: int, hexsz: int, pos: int, refname: Seq<u8>)
    requires
        before(buf, begin, hexsz, pos, refname, true),
        after(buf, begin, hexsz, pos, refname, true),
    ensures
        forall|p: int| #[trigger] starts(buf, begin, p) ==> {
            &&& name_of(buf, hexsz, p) != refname
            &&& slice_order(name_of(buf, hexsz, p), refname) == if p < pos { Ordering::Less } else { Ordering::Greater }
        },
{
    assert forall|p: int| #[trigger] starts(buf, begin, p) implies {
        &&& name_of(buf, hexsz, p) != refname
        &&& slice_order(name_of(buf, hexsz, p), refname) == if p < pos { Ordering::Less } else { Ordering::Greater }
    } by {
        record_order_with_start(name_of(buf, hexsz, p), refname);
        slice_order_equal(name_of(buf, hexsz, p), refname);
    }
}

// O09

/// A name and the bytes of its record behind it: the value and what it peels to.
pub type Record = (Seq<u8>, Seq<u8>);

/// An update that is not rejected.
pub struct Update {
    pub name: Seq<u8>,
    /// Without this it only checks the old value.
    pub changes: bool,
    /// `None` if the reference is deleted.
    pub value: Option<Seq<u8>>,
}

/// What a [`packed_merge::Merge`] stands for.
pub struct Records {
    /// The records of the present file that are still to come.
    pub old: Seq<Record>,
    pub updates: Seq<Update>,
    pub written: Seq<Record>,
}

pub uninterp spec fn state<S: ?Sized>(s: &S) -> Records;

pub open spec fn less(a: Seq<u8>, b: Seq<u8>) -> bool {
    slice_order(a, b) == Ordering::Less
}

/// Strictly, so that each name is there once.
pub open spec fn records_sorted(records: Seq<Record>) -> bool {
    forall|i: int, j: int| 0 <= i < j < records.len() ==> less(#[trigger] records[i].0, #[trigger] records[j].0)
}

pub open spec fn updates_sorted(updates: Seq<Update>) -> bool {
    forall|i: int, j: int| 0 <= i < j < updates.len() ==> less(#[trigger] updates[i].name, #[trigger] updates[j].name)
}

impl Records {
    pub open spec fn sorted(self) -> bool {
        &&& records_sorted(self.old)
        &&& updates_sorted(self.updates)
        &&& forall|i: int| 0 <= i < self.updates.len() && !(#[trigger] self.updates[i]).changes ==> self.updates[i].value is None
    }
}

/// One of the first `end` updates gives the reference a value or deletes it.
pub open spec fn changed(updates: Seq<Update>, end: int, name: Seq<u8>) -> bool {
    exists|i: int| 0 <= i < end && (#[trigger] updates[i]).changes && updates[i].name == name
}

/// One of the first `end` updates gives the reference this value.
pub open spec fn updated(updates: Seq<Update>, end: int, record: Record) -> bool {
    exists|i: int| 0 <= i < end && (#[trigger] updates[i]).name == record.0 && updates[i].value == Some(record.1)
}

/// What the file has to have when it is written.
pub open spec fn merged(first: Records, last: Records) -> bool {
    // Strictly sorted, so that each name occurs once
    &&& records_sorted(last.written)
    // The updates that were not rejected
    &&& forall|i: int| 0 <= i < last.updates.len() ==> first.updates.contains(#[trigger] last.updates[i])
    // The new value of each name that has one, and the old value of each other name without a change
    &&& forall|record: Record| #[trigger] last.written.contains(record) <==> {
        ||| updated(last.updates, last.updates.len() as int, record)
        ||| first.old.contains(record) && !changed(last.updates, last.updates.len() as int, record.0)
    }
}

/// Between two steps of `merge()`: what is written is right for the records and updates that are done, and all that is to come has names
/// behind them. `i` is the next update.
pub open spec fn merging(first: Records, now: Records, i: int) -> bool {
    let done = first.old.len() - now.old.len();
    &&& first.sorted()
    &&& 0 <= done
    &&& now.old == first.old.skip(done)
    &&& 0 <= i <= now.updates.len()
    &&& now.sorted()
    &&& forall|k: int| 0 <= k < now.updates.len() ==> first.updates.contains(#[trigger] now.updates[k])
    &&& records_sorted(now.written)
    &&& forall|w: int, r: int| 0 <= w < now.written.len() && done <= r < first.old.len()
        ==> less(#[trigger] now.written[w].0, #[trigger] first.old[r].0)
    &&& forall|w: int, k: int| 0 <= w < now.written.len() && i <= k < now.updates.len()
        ==> less(#[trigger] now.written[w].0, #[trigger] now.updates[k].name)
    &&& forall|r: int, k: int| 0 <= r < done && i <= k < now.updates.len() ==> less(#[trigger] first.old[r].0, #[trigger] now.updates[k].name)
    &&& forall|k: int, r: int| 0 <= k < i && done <= r < first.old.len() ==> less(#[trigger] now.updates[k].name, #[trigger] first.old[r].0)
    &&& forall|record: Record| #[trigger] now.written.contains(record) <==> right(first, now.updates, done, i, record)
}

/// The record is one that has to be in the file after `done` records and `i` updates.
pub open spec fn right(first: Records, updates: Seq<Update>, done: int, i: int, record: Record) -> bool {
    updated(updates, i, record) || in_front(first.old, done, record) && !changed(updates, i, record.0)
}

pub open spec fn in_front(records: Seq<Record>, end: int, record: Record) -> bool {
    exists|r: int| 0 <= r < end && #[trigger] records[r] == record
}

pub open spec fn rejected(now: Records, next: Records, i: int, j: int) -> bool {
    i < now.updates.len() && j == i && next == (Records { updates: now.updates.remove(i), ..now })
}

/// The current record is written. An update for it changes nothing.
pub open spec fn kept(now: Records, next: Records, i: int, j: int) -> bool {
    &&& now.old.len() > 0
    &&& next == (Records { old: now.old.drop_first(), written: now.written.push(now.old[0]), ..now })
    &&& if i < now.updates.len() && now.old[0].0 == now.updates[i].name {
        j == i + 1 && !now.updates[i].changes
    } else {
        j == i && (i < now.updates.len() ==> less(now.old[0].0, now.updates[i].name))
    }
}

/// The new value is written, if there is one, and the current record is left out if it has the same name.
pub open spec fn replaced(now: Records, next: Records, i: int, j: int) -> bool {
    &&& i < now.updates.len()
    &&& j == i + 1
    &&& next.updates == now.updates
    &&& next.written == match now.updates[i].value {
        Some(value) => now.written.push((now.updates[i].name, value)),
        None => now.written,
    }
    &&& if now.old.len() > 0 && now.old[0].0 == now.updates[i].name {
        next.old == now.old.drop_first() && now.updates[i].changes
    } else {
        next.old == now.old && (now.old.len() > 0 ==> less(now.updates[i].name, now.old[0].0))
    }
}

pub broadcast proof fn merge_begins(first: Records)
    requires
        first.sorted(),
        first.written.len() == 0,
    ensures
        #[trigger] merging(first, first, 0),
{
    assert(first.old.skip(0) =~= first.old);
    assert forall|record: Record| !#[trigger] first.written.contains(record) by {}
}

pub broadcast proof fn merge_ends(first: Records, last: Records, i: int)
    requires
        #[trigger] merging(first, last, i),
        last.old.len() == 0,
        i == last.updates.len(),
    ensures
        #[trigger] merged(first, last),
{
    assert forall|record: Record| in_front(first.old, first.old.len() as int, record) == #[trigger] first.old.contains(record) by {}
    assert forall|record: Record| #[trigger] last.written.contains(record) <==> {
        ||| updated(last.updates, i, record)
        ||| first.old.contains(record) && !changed(last.updates, i, record.0)
    } by {
        assert(right(first, last.updates, first.old.len() as int, i, record) == last.written.contains(record));
    }
}

pub broadcast proof fn merge_goes_on(first: Records, now: Records, i: int, next: Records, j: int)
    requires
        #[trigger] merging(first, now, i),
        rejected(now, next, i, j) || kept(now, next, i, j) || replaced(now, next, i, j),
    ensures
        #[trigger] merging(first, next, j),
{
    if rejected(now, next, i, j) {
        goes_on_without(first, now, i, next);
    } else if kept(now, next, i, j) {
        goes_on_with_old(first, now, i, next, j);
    } else {
        goes_on_with_new(first, now, i, next);
    }
}

proof fn goes_on_without(first: Records, now: Records, i: int, next: Records)
    requires
        merging(first, now, i),
        rejected(now, next, i, i),
    ensures
        merging(first, next, i),
{
    let done = first.old.len() - now.old.len();
    assert forall|k: int| 0 <= k < next.updates.len() implies #[trigger] next.updates[k] == now.updates[if k < i { k } else { k + 1 }] by {}
    assert forall|record: Record| #[trigger] next.written.contains(record) <==> right(first, next.updates, done, i, record) by {
        same_updates(now.updates, next.updates, i, record);
    }
}

/// Only the first `end` updates count.
proof fn same_updates(a: Seq<Update>, b: Seq<Update>, end: int, record: Record)
    requires
        forall|k: int| 0 <= k < end ==> #[trigger] a[k] == b[k],
    ensures
        updated(a, end, record) == updated(b, end, record),
        changed(a, end, record.0) == changed(b, end, record.0),
{
    if updated(a, end, record) {
        let k = choose|k: int| 0 <= k < end && (#[trigger] a[k]).name == record.0 && a[k].value == Some(record.1);
        assert(b[k].name == record.0);
    }
    if updated(b, end, record) {
        let k = choose|k: int| 0 <= k < end && (#[trigger] b[k]).name == record.0 && b[k].value == Some(record.1);
        assert(a[k].name == record.0);
    }
    if changed(a, end, record.0) {
        let k = choose|k: int| 0 <= k < end && (#[trigger] a[k]).changes && a[k].name == record.0;
        assert(b[k].name == record.0);
    }
    if changed(b, end, record.0) {
        let k = choose|k: int| 0 <= k < end && (#[trigger] b[k]).changes && b[k].name == record.0;
        assert(a[k].name == record.0);
    }
}

/// One update more.
proof fn one_more_update(updates: Seq<Update>, i: int, record: Record)
    requires
        0 <= i < updates.len(),
    ensures
        updated(updates, i + 1, record) <==> updated(updates, i, record) || updates[i].name == record.0 && updates[i].value == Some(record.1),
        changed(updates, i + 1, record.0) <==> changed(updates, i, record.0) || updates[i].changes && updates[i].name == record.0,
{
    if updated(updates, i, record) {
        let k = choose|k: int| 0 <= k < i && (#[trigger] updates[k]).name == record.0 && updates[k].value == Some(record.1);
        assert(updates[k].name == record.0 && k < i + 1);
    }
    if changed(updates, i, record.0) {
        let k = choose|k: int| 0 <= k < i && (#[trigger] updates[k]).changes && updates[k].name == record.0;
        assert(updates[k].name == record.0 && k < i + 1);
    }
}

proof fn one_more_record(records: Seq<Record>, end: int, record: Record)
    requires
        0 <= end < records.len(),
    ensures
        in_front(records, end + 1, record) <==> in_front(records, end, record) || records[end] == record,
{
    if in_front(records, end, record) {
        let r = choose|r: int| 0 <= r < end && #[trigger] records[r] == record;
        assert(records[r] == record && r < end + 1);
    }
}

proof fn contains_after_push(records: Seq<Record>, last: Record, record: Record)
    ensures
        records.push(last).contains(record) <==> records.contains(record) || record == last,
{
    let all = records.push(last);
    if records.contains(record) {
        let k = choose|k: int| 0 <= k < records.len() && records[k] == record;
        assert(all[k] == record);
    }
    assert(all[records.len() as int] == last);
}

broadcast proof fn less_is_transitive(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires
        #[trigger] less(a, b),
        #[trigger] less(b, c),
    ensures
        less(a, c),
{
    slice_order_transitive(a, b, c);
}

broadcast proof fn less_is_strict(a: Seq<u8>, b: Seq<u8>)
    ensures
        #[trigger] less(a, b) ==> a != b,
{
    slice_order_equal(a, b);
}

proof fn goes_on_with_old(first: Records, now: Records, i: int, next: Records, j: int)
    requires
        merging(first, now, i),
        kept(now, next, i, j),
    ensures
        merging(first, next, j),
{
    broadcast use {less_is_transitive, less_is_strict};

    let done = first.old.len() - now.old.len();
    let record = first.old[done];
    assert(now.old[0] == record);
    assert(next.old =~= first.old.skip(done + 1));
    assert forall|a: int, b: int| 0 <= a < b < next.written.len() implies less(#[trigger] next.written[a].0, #[trigger] next.written[b].0) by {
        assert(next.written[a] == now.written[a]);
        if b < now.written.len() {
            assert(less(now.written[a].0, now.written[b].0));
        } else {
            assert(less(now.written[a].0, record.0));
        }
    }
    assert forall|k: int| j <= k < next.updates.len() implies less(record.0, #[trigger] next.updates[k].name) by {
        if k > i {
            assert(less(now.updates[i].name, now.updates[k].name));
        }
    }
    assert forall|w: int, r: int| 0 <= w < next.written.len() && done + 1 <= r < first.old.len() implies less(
        #[trigger] next.written[w].0,
        #[trigger] first.old[r].0,
    ) by {
        if w < now.written.len() {
            assert(less(now.written[w].0, first.old[r].0));
        } else {
            assert(less(first.old[done].0, first.old[r].0));
        }
    }
    assert forall|w: int, k: int| 0 <= w < next.written.len() && j <= k < next.updates.len() implies less(
        #[trigger] next.written[w].0,
        #[trigger] next.updates[k].name,
    ) by {
        if w < now.written.len() {
            assert(less(now.written[w].0, now.updates[k].name));
        }
    }
    assert forall|k: int, r: int| 0 <= k < j && done + 1 <= r < first.old.len() implies less(
        #[trigger] next.updates[k].name,
        #[trigger] first.old[r].0,
    ) by {
        if k == i {
            assert(less(first.old[done].0, first.old[r].0));
        }
    }
    assert forall|x: Record| #[trigger] next.written.contains(x) <==> right(first, next.updates, done + 1, j, x) by {
        contains_after_push(now.written, record, x);
        one_more_record(first.old, done, x);
        assert(now.written.contains(x) <==> right(first, now.updates, done, i, x));
        if j == i + 1 {
            one_more_update(now.updates, i, x);
        }
        if x == record && changed(now.updates, i, x.0) {
            let k = choose|k: int| 0 <= k < i && (#[trigger] now.updates[k]).changes && now.updates[k].name == x.0;
            assert(less(now.updates[k].name, first.old[done].0));
        }
    }
}

proof fn goes_on_with_new(first: Records, now: Records, i: int, next: Records)
    requires
        merging(first, now, i),
        replaced(now, next, i, i + 1),
    ensures
        merging(first, next, i + 1),
{
    broadcast use {less_is_transitive, less_is_strict};

    let done = first.old.len() - now.old.len();
    let done2 = first.old.len() - next.old.len();
    let update = now.updates[i];
    if now.old.len() > 0 {
        assert(now.old[0] == first.old[done]);
    }
    if done2 > done {
        assert(next.old =~= first.old.skip(done + 1));
    }
    assert forall|r: int| done2 <= r < first.old.len() implies less(update.name, #[trigger] first.old[r].0) by {
        if r > done {
            assert(less(first.old[done].0, first.old[r].0));
        }
    }
    assert forall|k: int| i < k < now.updates.len() implies less(update.name, #[trigger] now.updates[k].name) by {
        assert(less(now.updates[i].name, now.updates[k].name));
    }
    assert forall|w: int| 0 <= w < next.written.len() implies {
        ||| w < now.written.len() && next.written[w] == now.written[w]
        ||| w == now.written.len() && #[trigger] next.written[w].0 == update.name
    } by {}
    assert forall|a: int, b: int| 0 <= a < b < next.written.len() implies less(#[trigger] next.written[a].0, #[trigger] next.written[b].0) by {
        assert(next.written[a] == now.written[a]);
        if b < now.written.len() {
            assert(less(now.written[a].0, now.written[b].0));
        } else {
            assert(less(now.written[a].0, now.updates[i].name));
        }
    }
    assert forall|w: int, r: int| 0 <= w < next.written.len() && done2 <= r < first.old.len() implies less(
        #[trigger] next.written[w].0,
        #[trigger] first.old[r].0,
    ) by {
        if w < now.written.len() {
            assert(less(now.written[w].0, first.old[r].0));
        }
    }
    assert forall|w: int, k: int| 0 <= w < next.written.len() && i + 1 <= k < next.updates.len() implies less(
        #[trigger] next.written[w].0,
        #[trigger] next.updates[k].name,
    ) by {
        if w < now.written.len() {
            assert(less(now.written[w].0, now.updates[k].name));
        }
    }
    assert forall|x: Record| #[trigger] next.written.contains(x) <==> right(first, next.updates, done2, i + 1, x) by {
        if update.value is Some {
            contains_after_push(now.written, (update.name, update.value.unwrap()), x);
        }
        if done2 > done {
            one_more_record(first.old, done, x);
        }
        one_more_update(now.updates, i, x);
        assert(now.written.contains(x) <==> right(first, now.updates, done, i, x));
        // No record that is done has the name of this update.
        if in_front(first.old, done, x) {
            let r = choose|r: int| 0 <= r < done && #[trigger] first.old[r] == x;
            assert(less(first.old[r].0, now.updates[i].name));
        }
    }
}

/// What the comparison of two names says.
pub broadcast proof fn comparison_of_names(a: Seq<u8>, b: Seq<u8>)
    ensures
        #![trigger slice_order(a, b)]
        slice_order(a, b) == Ordering::Less <==> less(a, b),
        slice_order(a, b) == Ordering::Equal <==> a == b,
        slice_order(a, b) == Ordering::Greater <==> less(b, a),
{
    slice_order_equal(a, b);
    slice_order_reversed(b, a);
}

pub broadcast group merge_laws {
    merge_begins,
    merge_goes_on,
    merge_ends,
    comparison_of_names,
}

} // verus!
