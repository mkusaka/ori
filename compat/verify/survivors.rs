//! F91: keep one pending addition across all surviving base rows.
use super::{Key, Rows, additions, decision, finish, range, read, step};
use std::cmp::Ordering;
use vstd::prelude::*;
verus! {

pub(super) struct Survivor<'a> {
    pub(super) keys: &'a [Key],
    pub(super) stage: u8,
}

pub(super) open spec fn compare(s: Survivor, i: usize) -> Result<bool, usize> {
    decision(s.keys@, s.stage, i)
}

// Only the named suffix participates. A stopped row excludes any smaller
// successor, and a consumed row stays before the next surviving base key.
pub(super) open spec fn monotone(base: Seq<Survivor>, start: usize, len: usize) -> bool {
    &&& forall|j: int| 0 <= j < base.len() ==> #[trigger] base[j].keys@.len() == len
    &&& forall|j: int, i: usize, k: usize| 0 <= j < base.len() && start <= i < k < len
        && #[trigger] compare(base[j], i) == Ok(false) ==> #[trigger] compare(base[j], k) == Ok(false)
    &&& forall|j: int, i: usize| 0 < j < base.len() && start <= i < len
        && compare(base[j-1], i) == Ok(true) ==> #[trigger] compare(base[j], i) == Ok(true)
}

// Path ranks preserve equality and byte order. Stage changes on replacements
// must be reflected in the survivor stream, not in the original base order.
type Rank = (usize, u8);

spec fn lt(a: Rank, b: Rank) -> bool {
    a.0 < b.0 || (a.0 == b.0 && a.1 < b.1)
}

spec fn reflects(s: Survivor, i: usize, added: Rank, kept: Rank) -> bool {
    let (order, stage) = s.keys@[i as int];
    &&& stage == added.1 && s.stage == kept.1
    &&& (order == Ordering::Less <==> added.0 < kept.0)
    &&& (order == Ordering::Equal <==> added.0 == kept.0)
}

proof fn ranks(base: Seq<Survivor>, kept: Seq<Rank>, added: Seq<Rank>, start: usize, len: usize)
    requires base.len() == kept.len(), start <= len == added.len(),
        forall|j: int| 0 <= j < base.len() ==> #[trigger] base[j].keys@.len() == len,
        forall|j: int, i: usize| 0 <= j < base.len() && start <= i < len ==>
            #[trigger] reflects(base[j], i, added[i as int], kept[j]),
        forall|j: int| 0 < j < kept.len() ==> lt(kept[j-1], #[trigger] kept[j]),
        forall|i: int, k: int| start <= i < k < added.len() ==> lt(#[trigger] added[i], #[trigger] added[k]),
    ensures monotone(base, start, len),
        distinct(base, start, len) <==> forall|j: int, i: int| 0 <= j < kept.len() && start <= i < len ==>
            #[trigger] kept[j] != #[trigger] added[i],
{
    assert forall|j: int, i: usize| 0 <= j < base.len() && start <= i < len implies {
        let result = #[trigger] compare(base[j], i);
        &&& result is Ok <==> kept[j] != added[i as int]
        &&& result == Ok(true) <==> lt(added[i as int], kept[j])
        &&& result == Ok(false) <==> lt(kept[j], added[i as int])
    } by {
        assert(reflects(base[j], i, added[i as int], kept[j]));
    }
    if distinct(base, start, len) {
        assert forall|j: int, i: int| 0 <= j < kept.len() && start <= i < len implies
            #[trigger] kept[j] != #[trigger] added[i] by {
            assert(compare(base[j], i as usize) is Ok);
        }
    }
}

pub(super) open spec fn cut(s: Survivor, start: usize, end: usize, len: usize) -> bool {
    start <= end <= len && forall|i: usize| start <= i < len ==>
        #[trigger] compare(s, i) == Ok(i < end)
}

pub(super) open spec fn layout(base: Seq<Survivor>, cuts: Seq<usize>, start: usize, len: usize) -> bool {
    &&& cuts.len() <= base.len()
    &&& forall|j: int| 0 <= j < cuts.len() ==> cut(base[j], start, #[trigger] cuts[j], len)
    &&& forall|j: int| 0 < j < cuts.len() ==> cuts[j-1] <= #[trigger] cuts[j]
}

pub(super) open spec fn distinct(base: Seq<Survivor>, start: usize, len: usize) -> bool {
    forall|j: int, i: usize| 0 <= j < base.len() && start <= i < len ==>
        #[trigger] compare(base[j], i) is Ok
}

pub(super) proof fn extend(base: Seq<Survivor>, cuts: Seq<usize>, start: usize, len: usize, old: usize, end: usize)
    requires monotone(base, start, len), layout(base, cuts, start, len), cuts.len() < base.len(),
        old == (if cuts.len() == 0 { start } else { cuts.last() }), start <= old <= end <= len,
        forall|i: usize| old <= i < end ==> #[trigger] compare(base[cuts.len() as int], i) == Ok(true),
        end < len ==> compare(base[cuts.len() as int], end) == Ok(false),
    ensures layout(base, cuts.push(end), start, len),
{
    let j = cuts.len() as int;
    assert forall|i: usize| start <= i < len implies #[trigger] compare(base[j], i) == Ok(i < end) by {
        if i < old {
            assert(cut(base[j-1], start, cuts[j-1], len));
            assert(compare(base[j-1], i) == Ok(true));
        }
    }
    assert(cut(base[j], start, end, len));
}

pub(super) proof fn complete(base: Seq<Survivor>, cuts: Seq<usize>, start: usize, len: usize)
    requires layout(base, cuts, start, len), cuts.len() == base.len(),
    ensures distinct(base, start, len),
{
    assert forall|j: int, i: usize| 0 <= j < base.len() && start <= i < len implies
        #[trigger] compare(base[j], i) is Ok by {
        assert(cut(base[j], start, cuts[j], len));
    }
}

// cuts[j] is the first addition not emitted before survivor j. Equal cuts
// are intentional: a pending row can pass several consecutive survivors.
pub(super) fn walk(base: &[Survivor], start: usize, len: usize) -> (r: Result<(Rows, Rows), (usize, usize)>)
    requires start <= len, monotone(base@, start, len),
    ensures r is Ok <==> distinct(base@, start, len),
        r is Ok ==> {
            let (rows, cuts) = r->Ok_0;
            &&& rows@ == range(start, len)
            &&& cuts@.len() == base@.len() && layout(base@, cuts@, start, len)
        },
        r is Err ==> {
            let (j, i) = r->Err_0;
            &&& j < base@.len() && start <= i < len && compare(base@[j as int], i) == Err(i)
            &&& forall|k: int, p: usize| 0 <= k < j && start <= p < len ==> #[trigger] compare(base@[k], p) is Ok
            &&& forall|p: usize| start <= p < i ==> #[trigger] compare(base@[j as int], p) == Ok(true)
        },
{
    let mut pending = additions::load(start, len, read).unwrap();
    let mut rows = Vec::<usize>::new();
    let mut cuts = Vec::<usize>::new();
    assert(rows@ =~= range(start, start));
    let mut j = 0usize;
    while j < base.len()
        invariant j == cuts@.len(), j <= base@.len(),
            start <= pending.pos <= len, additions::ready(pending, len, read),
            monotone(base@, start, len),
            layout(base@, cuts@, start, len), rows@ == range(start, pending.pos),
            pending.pos == (if j == 0 { start } else { cuts@.last() }),
        decreases base.len() - j,
    {
        let old = pending.pos;
        let s = &base[j];
        let result = step(s.keys, s.stage, &mut pending, rows);
        match result {
            Err(i) => {
                proof {
                    assert(compare(*s, i) == Err(i));
                    assert forall|k: int, p: usize| 0 <= k < j && start <= p < len implies
                        #[trigger] compare(base@[k], p) is Ok by {
                        assert(cut(base@[k], start, cuts@[k], len));
                    }
                    assert forall|p: usize| start <= p < i implies #[trigger] compare(*s, p) == Ok(true) by {
                        if p < old {
                            assert(cut(base@[j-1], start, cuts@[j-1], len));
                            assert(compare(base@[j-1], p) == Ok(true));
                        }
                    }
                }
                return Err((j, i));
            }
            Ok(out) => {
                proof {
                    extend(base@, cuts@, start, len, old, pending.pos);
                    assert(out@ =~= range(start, pending.pos));
                }
                rows = out;
            }
        }
        cuts.push(pending.pos);
        j += 1;
    }
    proof { complete(base@, cuts@, start, len); }
    let all = finish(pending, len, rows);
    assert(all@ =~= range(start, len));
    Ok((all, cuts))
}
}
