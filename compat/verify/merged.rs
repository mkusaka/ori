//! O13 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source files.

#![feature(proc_macro_hygiene)]

use std::cmp::Ordering;
use vstd::prelude::*;

mod heap_laws;
#[path = "../../crates/gitcore/src/reftable/error.rs"]
mod error;
#[path = "../../crates/gitcore/src/reftable/merge.rs"]
mod merge;
#[path = "../../crates/gitcore/src/reftable/pq.rs"]
mod pq;

use error::{Error, Result};
pub use heap_laws::*;
use merge::{Merge, MergedSubiter, Source};
use pq::{Keyed, PqEntry};

verus! {

#[verifier::external_type_specification]
pub struct ErrorOfReftable(error::Error);

/// The comparison of the records at hand is a total order: it does not fail, and records may only be equal in their keys.
pub open spec fn orders_kin<R: Keyed>() -> bool {
    &&& forall|a: R, b: R| a.kin() && b.kin() ==> #[trigger] R::compared(a, b) is Ok
    &&& forall|a: R, b: R|
        a.kin() && b.kin() ==> (#[trigger] R::compared(a, b) == Ok::<Ordering, Error>(Ordering::Less) <==> R::compared(b, a) == Ok::<
            Ordering,
            Error,
        >(Ordering::Greater))
    &&& forall|a: R, b: R, c: R|
        #![trigger R::compared(a, b), R::compared(b, c)]
        a.kin() && b.kin() && c.kin() && R::compared(a, b) != Ok::<Ordering, Error>(Ordering::Greater) && R::compared(b, c) != Ok::<
            Ordering,
            Error,
        >(Ordering::Greater) ==> R::compared(a, c) != Ok::<Ordering, Error>(Ordering::Greater)
}

pub open spec fn is_kin<R: Keyed>(e: PqEntry<R>) -> bool {
    (*e.rec).kin()
}

/// By key, and among equals the one from the newest table first. Entries that cannot be there come last.
pub open spec fn entry_order<R: Keyed>() -> Order<PqEntry<R>> {
    |a: PqEntry<R>, b: PqEntry<R>|
        if is_kin(a) && is_kin(b) {
            match R::compared(*a.rec, *b.rec) {
                Ok(Ordering::Equal) => if a.index > b.index {
                    Ordering::Less
                } else if a.index == b.index {
                    Ordering::Equal
                } else {
                    Ordering::Greater
                },
                Ok(c) => c,
                Err(_) => Ordering::Equal,
            }
        } else if is_kin(a) {
            Ordering::Less
        } else if is_kin(b) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
}

pub proof fn order_is_total<R: Keyed>()
    requires
        orders_kin::<R>(),
    ensures
        is_order(entry_order::<R>()),
{
    let by = entry_order::<R>();
    assert forall|a: PqEntry<R>, b: PqEntry<R>| #[trigger] by(a, b) == Ordering::Less <==> by(b, a) == Ordering::Greater by {
        if is_kin(a) && is_kin(b) {
            let _ = (R::compared(*a.rec, *b.rec), R::compared(*b.rec, *a.rec));
        }
    }
    assert forall|a: PqEntry<R>, b: PqEntry<R>, c: PqEntry<R>|
        #![trigger by(a, b), by(b, c)]
        not_after(by, a, b) && not_after(by, b, c) implies not_after(by, a, c) by {
        if is_kin(a) && is_kin(b) && is_kin(c) {
            let (x, y, z) = (*a.rec, *b.rec, *c.rec);
            let _ = (R::compared(x, y), R::compared(y, x), R::compared(y, z), R::compared(z, y), R::compared(x, z), R::compared(z, x));
        }
    }
}

/// The record of the table `i` that is in the queue.
pub open spec fn queued<R>(entries: Seq<PqEntry<R>>, i: int) -> Option<R> {
    if exists|a: int| 0 <= a < entries.len() && (#[trigger] entries[a]).index == i {
        Some(*entries[choose|a: int| 0 <= a < entries.len() && (#[trigger] entries[a]).index == i].rec)
    } else {
        None
    }
}

/// At most one record of each of `n` tables.
pub open spec fn one_of_each<R>(entries: Seq<PqEntry<R>>, n: int) -> bool {
    &&& forall|a: int| 0 <= a < entries.len() ==> (#[trigger] entries[a]).index < n
    &&& forall|a: int, b: int| 0 <= a < b < entries.len() ==> (#[trigger] entries[a]).index != (#[trigger] entries[b]).index
}

pub open spec fn queue_is_sound<R: Keyed>(entries: Seq<PqEntry<R>>, n: int) -> bool {
    &&& orders_kin::<R>()
    &&& heap(entries, entry_order::<R>())
    &&& entries.all(|e| is_kin(e))
    &&& one_of_each(entries, n)
}

/// Records with increasing keys: what the iterator over one table returns (O11, O12).
pub open spec fn ordered<R: Keyed>(s: Seq<R>) -> bool {
    &&& forall|a: int| 0 <= a < s.len() ==> (#[trigger] s[a]).kin()
    &&& forall|a: int, b: int| 0 <= a < b < s.len() ==> is_less(#[trigger] s[a], #[trigger] s[b])
}

pub open spec fn is_less<R: Keyed>(a: R, b: R) -> bool {
    R::compared(a, b) == Ok::<Ordering, Error>(Ordering::Less)
}

pub open spec fn same_key<R: Keyed>(a: R, b: R) -> bool {
    R::compared(a, b) == Ok::<Ordering, Error>(Ordering::Equal)
}

/// The records of the table `i` that have not been returned: the one in the queue, and those behind it.
pub open spec fn remaining<S: Source>(m: Merge<S>, i: int) -> Seq<S::Record> {
    match queued(m.pq.heap@, i) {
        Some(rec) => seq![rec] + m.subiters@[i].iter.left(),
        None => m.subiters@[i].iter.left(),
    }
}

/// How many records there are.
pub open spec fn size_to<S: Source>(subiters: Seq<MergedSubiter<S>>, n: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { size_to(subiters, n - 1) + subiters[n - 1].iter.left().len() }
}

pub open spec fn size<S: Source>(m: Merge<S>) -> int {
    size_to(m.subiters@, m.subiters@.len() as int) + m.pq.heap@.len()
}

/// Between two calls.
pub open spec fn is_sound<S: Source>(m: Merge<S>) -> bool {
    &&& m.subiters@.len() <= usize::MAX / 2
    &&& queue_is_sound(m.pq.heap@, m.subiters@.len() as int)
    &&& forall|i: int| 0 <= i < m.subiters@.len() ==> ordered(#[trigger] remaining(m, i))
    &&& match m.advance_index {
        Some(i) => i < m.subiters@.len() && queued(m.pq.heap@, i as int) is None && m.pq.heap@.len() < m.subiters@.len(),
        None => m.pq.heap@.len() <= m.subiters@.len(),
    }
    &&& forall|i: int| 0 <= i < m.subiters@.len() && m.advance_index != Some(i as usize) && #[trigger] queued(m.pq.heap@, i) is None
        ==> m.subiters@[i].iter.left().len() == 0
}

pub open spec fn at_end<S: Source>(m: Merge<S>) -> bool {
    forall|i: int| 0 <= i < m.subiters@.len() ==> (#[trigger] remaining(m, i)).len() == 0
}

/// `rec` is the first of the records of the table `n`. No table has a lesser key, and no newer one has the same.
pub open spec fn is_newest<S: Source>(m: Merge<S>, n: int, rec: S::Record) -> bool {
    &&& 0 <= n < m.subiters@.len()
    &&& remaining(m, n).len() > 0 && remaining(m, n)[0] == rec
    &&& forall|i: int| 0 <= i < m.subiters@.len() && (#[trigger] remaining(m, i)).len() > 0
        ==> is_less(rec, remaining(m, i)[0]) || same_key(rec, remaining(m, i)[0]) && i <= n
}

pub open spec fn without<R: Keyed>(s: Seq<R>, rec: R) -> Seq<R> {
    if s.len() > 0 && same_key(rec, s[0]) { s.skip(1) } else { s }
}

/// The property, for one step from `m` to `t`: `rec` has the least key of all that remain, and is from the newest table that has it. The
/// records with this key are gone from all tables, all others are still there, and their keys are greater. So a sequence of steps
/// returns each key once, in order.
pub open spec fn yields<S: Source>(m: Merge<S>, t: Merge<S>, rec: S::Record) -> bool {
    &&& t.subiters@.len() == m.subiters@.len()
    &&& exists|n: int| #[trigger] is_newest(m, n, rec)
    &&& forall|i: int| 0 <= i < m.subiters@.len() ==> #[trigger] remaining(t, i) == without(remaining(m, i), rec)
    &&& forall|i: int, a: int| 0 <= i < m.subiters@.len() && 0 <= a < remaining(t, i).len() ==> is_less(rec, #[trigger] remaining(t, i)[a])
}

/// The first record of the table `index` is in the queue, if there is one.
pub open spec fn advanced<S: Source>(m: Merge<S>, t: Merge<S>, index: int) -> bool {
    &&& queue_is_sound(t.pq.heap@, t.subiters@.len() as int)
    &&& forall|i: int| 0 <= i < t.subiters@.len() ==> #[trigger] remaining(t, i) == remaining(m, i)
    &&& forall|i: int| 0 <= i < t.subiters@.len() && i != index ==>
        #[trigger] queued(t.pq.heap@, i) == queued(m.pq.heap@, i) && t.subiters@[i].iter == m.subiters@[i].iter
    &&& queued(t.pq.heap@, index) is None ==> t.subiters@[index].iter.left().len() == 0
    &&& t.pq.heap@.len() <= m.pq.heap@.len() + 1
    &&& size(t) == size(m)
}

/// While the records with the key of `entry` are passed, which is the first one in `m`.
pub open spec fn passing<S: Source>(m: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>) -> bool {
    let n = entry.index as int;
    &&& is_sound(m)
    &&& t.subiters@.len() == m.subiters@.len()
    &&& queue_is_sound(t.pq.heap@, t.subiters@.len() as int)
    &&& t.pq.heap@.len() < t.subiters@.len()
    &&& n < t.subiters@.len() && queued(t.pq.heap@, n) is None
    &&& is_newest(m, n, *entry.rec)
    &&& size(t) < size(m)
    &&& remaining(t, n) == remaining(m, n).skip(1)
    &&& forall|i: int| 0 <= i < t.subiters@.len() && i != n ==> #[trigger] remaining(t, i) == remaining(m, i)
        || remaining(m, i).len() > 0 && same_key(*entry.rec, remaining(m, i)[0]) && remaining(t, i) == remaining(m, i).skip(1)
    &&& forall|i: int| 0 <= i < t.subiters@.len() && i != n && #[trigger] queued(t.pq.heap@, i) is None ==> t.subiters@[i].iter.left().len() == 0
}

/// What `seek()` needs.
pub open spec fn can_seek<S: Source>(m: Merge<S>, want: S::Want) -> bool {
    &&& orders_kin::<S::Record>()
    &&& m.subiters@.len() <= usize::MAX / 2
    &&& forall|a: int| 0 <= a < m.pq.heap@.len() ==> (#[trigger] m.pq.heap@[a]).index < m.subiters@.len()
    &&& forall|i: int| 0 <= i < m.subiters@.len() ==> ordered((#[trigger] m.subiters@[i]).iter.sought(want))
}

/// All that the tables have from the wanted record on is to come.
pub open spec fn starts<S: Source>(m: Merge<S>, t: Merge<S>, want: S::Want) -> bool {
    &&& t.subiters@.len() == m.subiters@.len()
    &&& forall|i: int| 0 <= i < m.subiters@.len() ==> #[trigger] remaining(t, i) == m.subiters@[i].iter.sought(want)
}

/// Several steps, from the first to the last of these states, each of which returned a deletion.
pub open spec fn all_deletions<S: Source>(states: Seq<Merge<S>>) -> bool {
    states.len() > 0 && forall|i: int| 0 < i < states.len() ==> one_deletion(states[i - 1], #[trigger] states[i])
}

pub open spec fn one_deletion<S: Source>(m: Merge<S>, t: Merge<S>) -> bool {
    exists|rec: S::Record| #[trigger] yields(m, t, rec) && rec.deletes()
}

// The proofs

/// `seek()` of the table `i`, after which it was advanced unless it has nothing.
pub proof fn one_table<S: Source>(before: Merge<S>, middle: Merge<S>, t: Merge<S>, i: int)
    requires
        0 <= i < before.subiters@.len(),
        middle.pq == before.pq,
        middle.subiters@.len() == before.subiters@.len(),
        t.subiters@.len() == before.subiters@.len(),
        queued(before.pq.heap@, i) is None,
        forall|j: int| 0 <= j < before.subiters@.len() && j != i ==> #[trigger] middle.subiters@[j] == before.subiters@[j],
        advanced(middle, t, i) || t == middle && middle.subiters@[i].iter.left().len() == 0,
    ensures
        remaining(t, i) == middle.subiters@[i].iter.left(),
        queued(t.pq.heap@, i) is None ==> t.subiters@[i].iter.left().len() == 0,
        forall|j: int| 0 <= j < before.subiters@.len() && j != i ==> #[trigger] remaining(t, j) == remaining(before, j),
        forall|j: int| 0 <= j < before.subiters@.len() && j != i ==> #[trigger] queued(t.pq.heap@, j) == queued(before.pq.heap@, j)
            && t.subiters@[j].iter == before.subiters@[j].iter,
{
    assert(remaining(middle, i) == middle.subiters@[i].iter.left());
    if t != middle {
        assert(remaining(t, i) == remaining(middle, i));
    }
    assert forall|j: int| 0 <= j < before.subiters@.len() && j != i implies #[trigger] remaining(t, j) == remaining(before, j) by {
        assert(middle.subiters@[j] == before.subiters@[j]);
        assert(remaining(middle, j) == remaining(before, j));
        if t != middle {
            assert(remaining(t, j) == remaining(middle, j));
        }
    }
    assert forall|j: int| 0 <= j < before.subiters@.len() && j != i implies #[trigger] queued(t.pq.heap@, j) == queued(before.pq.heap@, j)
        && t.subiters@[j].iter == before.subiters@[j].iter by {
        assert(middle.subiters@[j] == before.subiters@[j]);
    }
}

pub proof fn all_started<S: Source>(m: Merge<S>, t: Merge<S>, want: S::Want)
    requires
        can_seek(m, want),
        starts(m, t, want),
        t.advance_index is None,
        queue_is_sound(t.pq.heap@, t.subiters@.len() as int),
        t.pq.heap@.len() <= t.subiters@.len(),
        forall|j: int| 0 <= j < t.subiters@.len() && #[trigger] queued(t.pq.heap@, j) is None ==> t.subiters@[j].iter.left().len() == 0,
    ensures
        is_sound(t),
{
    assert forall|i: int| 0 <= i < t.subiters@.len() implies ordered(#[trigger] remaining(t, i)) by {
        assert(ordered(m.subiters@[i].iter.sought(want)));
    }
}

proof fn queued_is_there<R>(p: Seq<PqEntry<R>>, n: int, a: int)
    requires
        one_of_each(p, n),
        0 <= a < p.len(),
    ensures
        queued(p, p[a].index as int) == Some(*p[a].rec),
{
    let b = choose|b: int| 0 <= b < p.len() && (#[trigger] p[b]).index == p[a].index as int;
    assert(p[a].index == p[a].index as int);
    assert(a == b);
}

/// Where another sequence with the same elements has one of them.
proof fn same_elements<T>(s: Seq<T>, t: Seq<T>, a: int) -> (b: int)
    requires
        s.to_multiset() == t.to_multiset(),
        0 <= a < s.len(),
    ensures
        0 <= b < t.len(),
        t[b] == s[a],
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    assert(s.contains(s[a]));
    assert(s.to_multiset().count(s[a]) > 0);
    assert(t.contains(s[a]));
    choose|b: int| 0 <= b < t.len() && t[b] == s[a]
}

proof fn twice<T>(s: Seq<T>, a: int, b: int)
    requires
        0 <= a < b < s.len(),
        s[a] == s[b],
    ensures
        s.to_multiset().count(s[a]) >= 2,
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    let t = s.remove(b);
    assert(t[a] == s[a]);
    assert(t.contains(s[a]));
    assert(t.insert(b, s[b]) =~= s);
    assert(s.to_multiset() =~= t.to_multiset().insert(s[b]));
}

proof fn once<R>(p: Seq<PqEntry<R>>, n: int, a: int)
    requires
        one_of_each(p, n),
        0 <= a < p.len(),
    ensures
        p.to_multiset().count(p[a]) == 1,
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    let t = p.remove(a);
    let e = p[a];
    if t.contains(e) {
        let b = choose|b: int| 0 <= b < t.len() && t[b] == e;
        let c = if b < a { b } else { b + 1 };
        assert(p[c] == e);
    }
    assert(t.insert(a, e) =~= p);
    assert(p.to_multiset() =~= t.to_multiset().insert(e));
}

/// What is queued only depends on the elements, not on their places.
proof fn places_do_not_count<R>(p: Seq<PqEntry<R>>, q: Seq<PqEntry<R>>, n: int)
    requires
        p.to_multiset() == q.to_multiset(),
        one_of_each(p, n),
    ensures
        one_of_each(q, n),
        forall|i: int| #[trigger] queued(q, i) == queued(p, i),
{
    assert forall|a: int| 0 <= a < q.len() implies (#[trigger] q[a]).index < n by {
        let b = same_elements(q, p, a);
    }
    assert forall|a: int, b: int| 0 <= a < b < q.len() implies (#[trigger] q[a]).index != (#[trigger] q[b]).index by {
        if q[a].index == q[b].index {
            let c = same_elements(q, p, a);
            let d = same_elements(q, p, b);
            assert(c == d);
            twice(q, a, b);
            once(p, n, c);
        }
    }
    assert forall|i: int| #[trigger] queued(q, i) == queued(p, i) by {
        if exists|a: int| 0 <= a < p.len() && (#[trigger] p[a]).index == i {
            let a = choose|a: int| 0 <= a < p.len() && (#[trigger] p[a]).index == i;
            let b = same_elements(p, q, a);
            queued_is_there(p, n, a);
            queued_is_there(q, n, b);
        } else if exists|a: int| 0 <= a < q.len() && (#[trigger] q[a]).index == i {
            let a = choose|a: int| 0 <= a < q.len() && (#[trigger] q[a]).index == i;
            let b = same_elements(q, p, a);
            assert(p[b].index == i);
        }
    }
}

/// `s` is `p` with `e` behind it.
proof fn one_behind<R>(p: Seq<PqEntry<R>>, e: PqEntry<R>, n: int)
    requires
        one_of_each(p.push(e), n) || one_of_each(p, n) && queued(p, e.index as int) is None && e.index < n,
    ensures
        one_of_each(p, n),
        one_of_each(p.push(e), n),
        queued(p, e.index as int) is None,
        queued(p.push(e), e.index as int) == Some(*e.rec),
        forall|i: int| i != e.index ==> #[trigger] queued(p.push(e), i) == queued(p, i),
{
    let s = p.push(e);
    assert(s[p.len() as int] == e);
    assert forall|a: int| 0 <= a < p.len() implies #[trigger] p[a] == s[a] by {}
    if one_of_each(s, n) {
        assert forall|a: int| 0 <= a < p.len() implies (#[trigger] p[a]).index < n && p[a].index != e.index by {
            assert(s[a].index != s[p.len() as int].index);
        }
        assert forall|a: int, b: int| 0 <= a < b < p.len() implies (#[trigger] p[a]).index != (#[trigger] p[b]).index by {
            assert(s[a].index != s[b].index);
        }
    } else {
        assert forall|a: int| 0 <= a < p.len() implies (#[trigger] p[a]).index != e.index by {
            assert(p[a].index as int != e.index as int);
        }
        assert forall|a: int| 0 <= a < s.len() implies (#[trigger] s[a]).index < n by {
            if a < p.len() {
                assert(p[a].index < n);
            }
        }
        assert forall|a: int, b: int| 0 <= a < b < s.len() implies (#[trigger] s[a]).index != (#[trigger] s[b]).index by {
            assert(p[a].index < n);
            if b < p.len() {
                assert(p[b].index != p[a].index);
            }
        }
    }
    queued_is_there(s, n, p.len() as int);
    assert forall|i: int| i != e.index implies #[trigger] queued(s, i) == queued(p, i) by {
        if exists|a: int| 0 <= a < p.len() && (#[trigger] p[a]).index == i {
            let a = choose|a: int| 0 <= a < p.len() && (#[trigger] p[a]).index == i;
            queued_is_there(p, n, a);
            queued_is_there(s, n, a);
        } else if exists|a: int| 0 <= a < s.len() && (#[trigger] s[a]).index == i {
            let a = choose|a: int| 0 <= a < s.len() && (#[trigger] s[a]).index == i;
            assert(p[a].index == i);
        }
    }
}

/// An entry was added.
proof fn put<R>(p: Seq<PqEntry<R>>, q: Seq<PqEntry<R>>, e: PqEntry<R>, n: int)
    requires
        q.to_multiset() == p.to_multiset().insert(e),
        one_of_each(p, n),
        queued(p, e.index as int) is None,
        e.index < n,
    ensures
        one_of_each(q, n),
        queued(q, e.index as int) == Some(*e.rec),
        forall|i: int| i != e.index ==> #[trigger] queued(q, i) == queued(p, i),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    one_behind(p, e, n);
    assert(p.push(e).to_multiset() =~= q.to_multiset());
    places_do_not_count(p.push(e), q, n);
    assert forall|i: int| i != e.index implies #[trigger] queued(q, i) == queued(p, i) by {
        assert(queued(p.push(e), i) == queued(p, i));
    }
}

/// An entry was removed.
pub proof fn taken<R>(p: Seq<PqEntry<R>>, q: Seq<PqEntry<R>>, e: PqEntry<R>, n: int)
    requires
        q.to_multiset().insert(e) == p.to_multiset(),
        one_of_each(p, n),
    ensures
        one_of_each(q, n),
        e.index < n,
        queued(p, e.index as int) == Some(*e.rec),
        queued(q, e.index as int) is None,
        forall|i: int| i != e.index ==> #[trigger] queued(q, i) == queued(p, i),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;

    assert(q.push(e).to_multiset() =~= p.to_multiset());
    places_do_not_count(p, q.push(e), n);
    assert(q.push(e)[q.len() as int] == e);
    one_behind(q, e, n);
    assert forall|i: int| i != e.index implies #[trigger] queued(q, i) == queued(p, i) by {
        assert(queued(q.push(e), i) == queued(p, i));
    }
}

proof fn size_of_same<S: Source>(s: Seq<MergedSubiter<S>>, t: Seq<MergedSubiter<S>>, n: int, i: int)
    requires
        0 <= n <= s.len() == t.len(),
        forall|j: int| 0 <= j < n && j != i ==> (#[trigger] t[j]).iter.left().len() == s[j].iter.left().len(),
    ensures
        size_to(t, n) == size_to(s, n) + if 0 <= i < n { t[i].iter.left().len() - s[i].iter.left().len() } else { 0 },
        size_to(t, n) >= 0,
    decreases n,
{
    if n > 0 {
        size_of_same(s, t, n - 1, i);
        assert(n - 1 != i ==> t[n - 1].iter.left().len() == s[n - 1].iter.left().len());
    }
}

/// After `advance_subiter()`.
pub proof fn advances<S: Source>(m: Merge<S>, t: Merge<S>, index: int, more: bool)
    requires
        0 <= index < m.subiters@.len(),
        t.subiters@.len() == m.subiters@.len(),
        queue_is_sound(m.pq.heap@, m.subiters@.len() as int),
        queued(m.pq.heap@, index) is None,
        forall|i: int| 0 <= i < t.subiters@.len() && i != index ==> (#[trigger] t.subiters@[i]).iter == m.subiters@[i].iter,
        more ==> {
            &&& m.subiters@[index].iter.left().len() > 0
            &&& t.subiters@[index].iter.left() == m.subiters@[index].iter.left().skip(1)
            &&& heap(t.pq.heap@, entry_order::<S::Record>())
            &&& t.pq.heap@.all(|e| is_kin(e))
            &&& t.pq.heap@.len() == m.pq.heap@.len() + 1
            &&& exists|e: PqEntry<S::Record>| #[trigger] m.pq.heap@.to_multiset().insert(e) == t.pq.heap@.to_multiset()
                && e.index == index && *e.rec == m.subiters@[index].iter.left()[0]
        },
        !more ==> {
            &&& t.pq == m.pq
            &&& m.subiters@[index].iter.left().len() == 0
            &&& t.subiters@[index].iter.left() == m.subiters@[index].iter.left()
        },
    ensures
        advanced(m, t, index),
{
    size_of_same(m.subiters@, t.subiters@, m.subiters@.len() as int, index);
    if more {
        let e = choose|e: PqEntry<S::Record>| #[trigger] m.pq.heap@.to_multiset().insert(e) == t.pq.heap@.to_multiset()
            && e.index == index && *e.rec == m.subiters@[index].iter.left()[0];
        put(m.pq.heap@, t.pq.heap@, e, m.subiters@.len() as int);
        let left = m.subiters@[index].iter.left();
        assert(seq![left[0]] + left.skip(1) =~= left);
        assert(remaining(t, index) == remaining(m, index));
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() implies #[trigger] remaining(t, i) == remaining(m, i) by {
        if i != index {
            assert(queued(t.pq.heap@, i) == queued(m.pq.heap@, i));
            assert(t.subiters@[i].iter.left() == m.subiters@[i].iter.left());
        }
    }
}

/// A key is the same as itself.
proof fn same_as_itself<R: Keyed>(a: R)
    requires
        orders_kin::<R>(),
        a.kin(),
    ensures
        same_key(a, a),
{
    assert(R::compared(a, a) is Ok);
    assert(is_less(a, a) <==> R::compared(a, a) == Ok::<Ordering, Error>(Ordering::Greater));
    match R::compared(a, a) {
        Ok(Ordering::Less) | Ok(Ordering::Greater) | Ok(Ordering::Equal) => {},
        Err(_) => {},
    }
}

proof fn less_than_all<R: Keyed>(a: R, b: R, c: R)
    requires
        orders_kin::<R>(),
        a.kin(),
        b.kin(),
        c.kin(),
        is_less(a, b) && !is_less(c, b) || !is_less(b, a) && is_less(b, c),
    ensures
        is_less(a, c),
{
    let _ = (R::compared(a, b), R::compared(b, a), R::compared(b, c), R::compared(c, b), R::compared(a, c), R::compared(c, a));
    if !is_less(a, c) {
        assert(R::compared(c, a) != Ok::<Ordering, Error>(Ordering::Greater));
        if is_less(a, b) {
            // c <= a and b <= c
            assert(R::compared(b, a) != Ok::<Ordering, Error>(Ordering::Greater));
        } else {
            // c <= a and a <= b
            assert(R::compared(c, b) != Ok::<Ordering, Error>(Ordering::Greater));
        }
    }
}

/// The last table, without a queue.
pub proof fn only_one<S: Source>(m: Merge<S>, t: Merge<S>, index: int, rec: S::Record, more: bool)
    requires
        is_sound(m),
        m.advance_index == Some(index as usize),
        0 <= index < m.subiters@.len(),
        m.pq.heap@.len() == 0,
        t.pq == m.pq,
        t.advance_index == m.advance_index,
        t.subiters@.len() == m.subiters@.len(),
        forall|i: int| 0 <= i < t.subiters@.len() && i != index ==> (#[trigger] t.subiters@[i]).iter.left() == m.subiters@[i].iter.left(),
        more ==> {
            &&& m.subiters@[index].iter.left().len() > 0
            &&& rec == m.subiters@[index].iter.left()[0]
            &&& t.subiters@[index].iter.left() == m.subiters@[index].iter.left().skip(1)
        },
        !more ==> m.subiters@[index].iter.left().len() == 0 && t.subiters@[index].iter.left() == m.subiters@[index].iter.left(),
    ensures
        is_sound(t),
        more ==> yields(m, t, rec),
        !more ==> at_end(m) && at_end(t),
        more ==> 0 <= size(t) < size(m),
{
    size_of_same(m.subiters@, t.subiters@, m.subiters@.len() as int, index);
    assert forall|i: int| 0 <= i < m.subiters@.len() implies {
        &&& #[trigger] remaining(m, i) == m.subiters@[i].iter.left()
        &&& remaining(t, i) == t.subiters@[i].iter.left()
        &&& i != index ==> remaining(m, i).len() == 0 && remaining(t, i).len() == 0
    } by {
        assert(queued(m.pq.heap@, i) is None);
        assert(t.subiters@[i] == t.subiters@[i]);
    }
    assert(ordered(remaining(m, index)));
    if more {
        same_as_itself(rec);
        assert(is_newest(m, index, rec));
        assert forall|i: int, a: int| 0 <= i < m.subiters@.len() && 0 <= a < remaining(t, i).len() implies is_less(
            rec,
            #[trigger] remaining(t, i)[a],
        ) by {
            assert(remaining(m, i)[a + 1] == remaining(t, i)[a]);
        }
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() implies ordered(#[trigger] remaining(t, i)) by {
        assert(ordered(remaining(m, i)));
        if i == index && more {
            rest_is_ordered(remaining(m, i));
        }
    }
}

proof fn rest_is_ordered<R: Keyed>(s: Seq<R>)
    requires
        ordered(s),
        s.len() > 0,
    ensures
        ordered(s.skip(1)),
{
    let t = s.skip(1);
    assert forall|a: int| 0 <= a < t.len() implies (#[trigger] t[a]).kin() by {
        assert(t[a] == s[a + 1]);
    }
    assert forall|a: int, b: int| 0 <= a < b < t.len() implies is_less(#[trigger] t[a], #[trigger] t[b]) by {
        assert(t[a] == s[a + 1] && t[b] == s[b + 1]);
    }
}

/// All tables with records have one in the queue. `t` is `m` after the last table was advanced.
pub open spec fn is_queued<S: Source>(m: Merge<S>, t: Merge<S>) -> bool {
    &&& is_sound(m)
    &&& is_sound(t)
    &&& t.advance_index is None
    &&& t.subiters@.len() == m.subiters@.len()
    &&& size(t) == size(m)
    &&& forall|i: int| 0 <= i < m.subiters@.len() ==> #[trigger] remaining(t, i) == remaining(m, i)
}

pub proof fn all_queued<S: Source>(m: Merge<S>, moved: Merge<S>, t: Merge<S>)
    requires
        is_sound(m),
        t.pq == moved.pq,
        t.subiters == moved.subiters,
        t.advance_index is None,
        t.subiters@.len() == m.subiters@.len(),
        match m.advance_index {
            Some(i) => advanced(m, moved, i as int),
            None => t == m,
        },
    ensures
        is_queued(m, t),
{
    if let Some(index) = m.advance_index {
        assert forall|i: int| 0 <= i < t.subiters@.len() && #[trigger] queued(t.pq.heap@, i) is None implies t.subiters@[i].iter.left().len()
            == 0 by {
            if i != index {
                assert(queued(m.pq.heap@, i) is None);
            }
        }
        assert forall|i: int| 0 <= i < t.subiters@.len() implies ordered(#[trigger] remaining(t, i)) by {
            assert(remaining(t, i) == remaining(moved, i));
        }
        assert forall|i: int| 0 <= i < t.subiters@.len() implies #[trigger] remaining(t, i) == remaining(m, i) by {
            assert(remaining(t, i) == remaining(moved, i));
        }
    }
}

pub proof fn nothing_queued<S: Source>(m: Merge<S>, t: Merge<S>)
    requires
        is_queued(m, t),
        t.pq.heap@.len() == 0,
    ensures
        at_end(m),
        at_end(t),
{
    assert forall|i: int| 0 <= i < m.subiters@.len() implies (#[trigger] remaining(m, i)).len() == 0 by {
        assert(queued(t.pq.heap@, i) is None);
        assert(remaining(t, i) == remaining(m, i));
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() implies (#[trigger] remaining(t, i)).len() == 0 by {
        assert(remaining(t, i) == remaining(m, i));
    }
}

/// The first entry was removed.
pub proof fn begins<S: Source>(m: Merge<S>, start: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>)
    requires
        is_queued(m, start),
        start.pq.heap@.len() > 0,
        entry == start.pq.heap@[0],
        t.subiters == start.subiters,
        t.pq.heap@.to_multiset().insert(entry) == start.pq.heap@.to_multiset(),
        t.pq.heap@.len() == start.pq.heap@.len() - 1,
        heap(t.pq.heap@, entry_order::<S::Record>()),
        t.pq.heap@.all(|e| is_kin(e)),
    ensures
        passing(m, t, entry),
{
    let n = entry.index as int;
    let order = entry_order::<S::Record>();
    let count = m.subiters@.len() as int;
    taken(start.pq.heap@, t.pq.heap@, entry, count);
    order_is_total::<S::Record>();
    root_is_least(start.pq.heap@, order);
    assert(least_first(start.pq.heap@, order));
    assert(remaining(start, n) == seq![*entry.rec] + t.subiters@[n].iter.left());
    assert(remaining(m, n) == remaining(start, n));
    assert(remaining(m, n).skip(1) =~= t.subiters@[n].iter.left());
    assert forall|i: int| 0 <= i < m.subiters@.len() && (#[trigger] remaining(m, i)).len() > 0 implies is_less(*entry.rec, remaining(m, i)[0])
        || same_key(*entry.rec, remaining(m, i)[0]) && i <= n by {
        assert(remaining(start, i) == remaining(m, i));
        assert(queued(start.pq.heap@, i) is Some);
        let a = choose|a: int| 0 <= a < start.pq.heap@.len() && (#[trigger] start.pq.heap@[a]).index == i;
        queued_is_there(start.pq.heap@, count, a);
        assert(not_after(order, start.pq.heap@[0], start.pq.heap@[a]));
        assert(is_kin(start.pq.heap@[a]) && is_kin(entry));
    }
    assert(is_newest(m, n, *entry.rec));
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n implies #[trigger] remaining(t, i) == remaining(m, i) by {
        assert(queued(t.pq.heap@, i) == queued(start.pq.heap@, i));
        assert(remaining(start, i) == remaining(m, i));
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n && #[trigger] queued(t.pq.heap@, i) is None implies t.subiters@[i].iter.left().len()
        == 0 by {
        assert(queued(start.pq.heap@, i) is None);
    }
}

/// Another entry with the same key was removed, and its table is to be advanced.
pub proof fn passes<S: Source>(m: Merge<S>, before: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>, top: PqEntry<S::Record>)
    requires
        passing(m, before, entry),
        before.pq.heap@.len() > 0,
        top == before.pq.heap@[0],
        S::Record::compared(*top.rec, *entry.rec) != Ok::<Ordering, Error>(Ordering::Greater),
        t.subiters@.len() == before.subiters@.len(),
        forall|i: int| 0 <= i < t.subiters@.len() ==> (#[trigger] t.subiters@[i]).iter == before.subiters@[i].iter,
        t.pq.heap@.to_multiset().insert(top) == before.pq.heap@.to_multiset(),
        t.pq.heap@.len() == before.pq.heap@.len() - 1,
        heap(t.pq.heap@, entry_order::<S::Record>()),
        t.pq.heap@.all(|e| is_kin(e)),
    ensures
        passing_but(m, t, entry, top.index as int),
        0 <= size(t) < size(before),
{
    let count = m.subiters@.len() as int;
    let (n, k) = (entry.index as int, top.index as int);
    taken(before.pq.heap@, t.pq.heap@, top, count);
    assert(k != n);
    size_of_same(before.subiters@, t.subiters@, count, -1);
    assert(t.subiters@[k].iter == before.subiters@[k].iter);
    assert(t.subiters@[n].iter == before.subiters@[n].iter);
    assert(remaining(before, k) == seq![*top.rec] + t.subiters@[k].iter.left());
    assert(remaining(before, k).skip(1) =~= remaining(t, k));
    assert(ordered(remaining(m, k)));
    assert(is_kin(top));
    let (x, y) = (*entry.rec, *top.rec);
    assert(x.kin()) by {
        assert(ordered(remaining(m, n)));
    }
    assert(!is_less(x, y)) by {
        let _ = S::Record::compared(y, x);
    }
    if remaining(before, k) != remaining(m, k) {
        // This would be the second one of the table.
        let s = remaining(m, k);
        assert(remaining(before, k) == s.skip(1));
        assert(remaining(before, k)[0] == y);
        assert(s.skip(1)[0] == s[1]);
        assert(is_less(s[0], s[1]));
        less_than_all(x, s[0], y);
        assert(false);
    }
    assert(remaining(m, k)[0] == y);
    assert(same_key(x, y));
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n && i != k implies #[trigger] remaining(t, i) == remaining(before, i) by {
        assert(queued(t.pq.heap@, i) == queued(before.pq.heap@, i));
        assert(t.subiters@[i].iter == before.subiters@[i].iter);
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n && i != k && #[trigger] queued(t.pq.heap@, i) is None implies
        t.subiters@[i].iter.left().len() == 0 by {
        assert(queued(before.pq.heap@, i) is None);
        assert(t.subiters@[i].iter == before.subiters@[i].iter);
    }
}

/// `passing()`, but nothing of the table `k` is in the queue.
pub open spec fn passing_but<S: Source>(m: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>, k: int) -> bool {
    let n = entry.index as int;
    &&& is_sound(m)
    &&& t.subiters@.len() == m.subiters@.len()
    &&& queue_is_sound(t.pq.heap@, t.subiters@.len() as int)
    &&& t.pq.heap@.len() + 1 < t.subiters@.len()
    &&& n < t.subiters@.len() && queued(t.pq.heap@, n) is None
    &&& 0 <= k < t.subiters@.len() && k != n && queued(t.pq.heap@, k) is None
    &&& ordered(t.subiters@[k].iter.left())
    &&& is_newest(m, n, *entry.rec)
    &&& size(t) < size(m)
    &&& remaining(t, n) == remaining(m, n).skip(1)
    &&& forall|i: int| 0 <= i < t.subiters@.len() && i != n ==> #[trigger] remaining(t, i) == remaining(m, i)
        || remaining(m, i).len() > 0 && same_key(*entry.rec, remaining(m, i)[0]) && remaining(t, i) == remaining(m, i).skip(1)
    &&& forall|i: int| 0 <= i < t.subiters@.len() && i != n && i != k && #[trigger] queued(t.pq.heap@, i) is None
        ==> t.subiters@[i].iter.left().len() == 0
}

pub proof fn passed<S: Source>(m: Merge<S>, middle: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>, k: int)
    requires
        passing_but(m, middle, entry, k),
        t.subiters@.len() == middle.subiters@.len(),
        advanced(middle, t, k),
    ensures
        passing(m, t, entry),
{
    let n = entry.index as int;
    assert(queued(t.pq.heap@, n) == queued(middle.pq.heap@, n));
    assert(remaining(t, n) == remaining(middle, n));
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n implies #[trigger] remaining(t, i) == remaining(m, i)
        || remaining(m, i).len() > 0 && same_key(*entry.rec, remaining(m, i)[0]) && remaining(t, i) == remaining(m, i).skip(1) by {
        assert(remaining(t, i) == remaining(middle, i));
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() && i != n && #[trigger] queued(t.pq.heap@, i) is None implies t.subiters@[i].iter.left().len()
        == 0 by {
        if i != k {
            assert(queued(middle.pq.heap@, i) is None);
        }
    }
}

/// All others have greater keys.
pub proof fn found<S: Source>(m: Merge<S>, last: Merge<S>, t: Merge<S>, entry: PqEntry<S::Record>)
    requires
        passing(m, last, entry),
        last.pq.heap@.len() > 0 ==> S::Record::compared(*last.pq.heap@[0].rec, *entry.rec) == Ok::<Ordering, Error>(Ordering::Greater),
        t.pq == last.pq,
        t.advance_index == Some(entry.index),
        t.subiters@.len() == last.subiters@.len(),
        forall|i: int| 0 <= i < t.subiters@.len() ==> (#[trigger] t.subiters@[i]).iter == last.subiters@[i].iter,
    ensures
        is_sound(t),
        yields(m, t, *entry.rec),
        0 <= size(t) < size(m),
{
    size_of_same(last.subiters@, t.subiters@, m.subiters@.len() as int, -1);
    let n = entry.index as int;
    let rec = *entry.rec;
    let entries = last.pq.heap@;
    let order = entry_order::<S::Record>();
    order_is_total::<S::Record>();
    root_is_least(entries, order);
    assert(least_first(entries, order));
    assert(ordered(remaining(m, n)));
    same_as_itself(rec);
    assert forall|i: int| 0 <= i < t.subiters@.len() implies {
        &&& #[trigger] remaining(t, i) == without(remaining(m, i), rec)
        &&& ordered(remaining(t, i))
        &&& forall|a: int| 0 <= a < remaining(t, i).len() ==> is_less(rec, #[trigger] remaining(t, i)[a])
    } by {
        assert(t.subiters@[i].iter == last.subiters@[i].iter);
        assert(remaining(t, i) == remaining(last, i));
        let s = remaining(m, i);
        assert(ordered(s));
        if remaining(t, i) == s && i != n {
            if s.len() > 0 {
                assert(queued(entries, i) is Some);
                let a = choose|a: int| 0 <= a < entries.len() && (#[trigger] entries[a]).index == i;
                queued_is_there(entries, m.subiters@.len() as int, a);
                assert(not_after(order, entries[0], entries[a]));
                assert(is_kin(entries[0]) && is_kin(entries[a]));
                assert(is_less(rec, *entries[0].rec));
                assert(!is_less(*entries[a].rec, *entries[0].rec)) by {
                    let _ = S::Record::compared(*entries[0].rec, *entries[a].rec);
                }
                less_than_all(rec, *entries[0].rec, s[0]);
                assert forall|a: int| 0 <= a < s.len() implies is_less(rec, #[trigger] s[a]) by {
                    if a > 0 {
                        assert(is_less(s[0], s[a]));
                        assert(!is_less(s[0], rec)) by {
                            let _ = S::Record::compared(rec, s[0]);
                        }
                        less_than_all(rec, s[0], s[a]);
                    }
                }
            }
        } else {
            rest_is_ordered(s);
            assert forall|a: int| 0 <= a < s.skip(1).len() implies is_less(rec, #[trigger] s.skip(1)[a]) by {
                assert(is_less(s[0], s[a + 1]));
                assert(!is_less(s[0], rec)) by {
                    let _ = S::Record::compared(rec, s[0]);
                }
                less_than_all(rec, s[0], s[a + 1]);
            }
        }
    }
    assert forall|i: int| 0 <= i < t.subiters@.len() && t.advance_index != Some(i as usize) && #[trigger] queued(t.pq.heap@, i) is None implies
        t.subiters@[i].iter.left().len() == 0 by {
        assert(i != n);
        assert(t.subiters@[i].iter == last.subiters@[i].iter);
    }
}

} // verus!
