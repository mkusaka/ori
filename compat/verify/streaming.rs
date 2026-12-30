//! F107: drain named additions inside the original-slot callback.
use super::{Rows, additions, base, finish, range, read, slot, step};
use super::origins::{Entry, Original, Origin, clean, selected, effective, projected};
use super::survivors::{Survivor, compare, complete, distinct, extend, layout, monotone};
use vstd::prelude::*;
verus! {

struct State<'a> {
    original: &'a [Original<'a>],
    delta: &'a [Entry<'a>],
    pending: additions::Pending<usize>,
    sent: Rows,
    cuts: Rows,
    sources: Vec<Origin>,
}

spec fn keys<'a>(s: State<'a>, slots: Seq<Origin>) -> Seq<Survivor<'a>> {
    projected(s.original@, s.delta@, slots)
}

#[verifier::prophetic]
spec fn callable(s: State, i: usize, k: Option<usize>) -> bool {
    &&& additions::ready(s.pending, s.delta.len(), read)
    &&& i < s.original.len() && s.original@[i as int].comparisons.len() == s.delta.len()
    &&& k is Some ==> k->Some_0 < s.delta.len() && s.delta@[k->Some_0 as int].path.len() == 0
}

// The generic driver can call this with arbitrary arguments. The prefix
// induction rules out every guard failure for the admitted streams.
fn emit<'a>(mut s: State<'a>, i: usize, k: Option<usize>) -> (r: Result<State<'a>, usize>)
    ensures callable(s, i, k) ==> {
        let key = effective(s.original@, s.delta@, (i, k));
        let start = s.pending.pos;
        let len = s.delta.len();
        match r {
            Ok(t) => {
                let end = t.pending.pos;
                &&& t.original == s.original && t.delta == s.delta
                &&& start <= end <= len && additions::ready(t.pending, len, read)
                &&& t.sent@ == s.sent@ + range(start, end)
                &&& t.cuts@ == s.cuts@.push(end) && t.sources@ == s.sources@.push((i, k))
                &&& forall|p: usize| start <= p < end ==> #[trigger] compare(key, p) == Ok(true)
                &&& end < len ==> compare(key, end) == Ok(false)
            },
            Err(e) => start <= e < len && compare(key, e) == Err(e) &&
                forall|p: usize| start <= p < e ==> #[trigger] compare(key, p) == Ok(true),
        }
    },
{
    let len = s.delta.len();
    if i >= s.original.len() { return Err(len); }
    let b = &s.original[i];
    if b.comparisons.len() != len { return Err(len); }
    let stage = match k {
        None => b.entry.stage,
        Some(j) => {
            if j >= len { return Err(len); }
            let change = &s.delta[j];
            if slot::inherited(b.entry.path, change.path).is_none() { return Err(len); }
            change.stage
        },
    };
    match s.pending.row {
        None => if s.pending.pos != len { return Err(len); },
        Some(p) => if p != s.pending.pos || p >= len { return Err(len); },
    }
    s.sent = step(b.comparisons, stage, &mut s.pending, s.sent)?;
    s.cuts.push(s.pending.pos);
    s.sources.push((i, k));
    Ok(s)
}

#[verifier::prophetic]
spec fn admitted(d: Seq<u64>, w: Seq<u64>, s: State, start: usize) -> bool {
    let n = s.original.len();
    &&& clean(d, w, n) && start == base::rank(w, n) && start <= s.delta.len()
    &&& forall|j: int| 0 <= j < start ==> #[trigger] s.delta@[j].path.len() == 0
    &&& forall|j: int| 0 <= j < n ==> #[trigger] s.original@[j].comparisons.len() == s.delta.len()
    &&& monotone(keys(s, selected(d, w, n)), start, s.delta.len())
    &&& s.sources.len() == 0 && s.sent.len() == 0 && s.cuts.len() == 0
    &&& s.pending.pos == start && additions::ready(s.pending, s.delta.len(), read)
}

proof fn subset(d: Seq<u64>, w: Seq<u64>, i: usize, n: usize)
    requires i <= n,
    ensures 0 <= base::rank(w, i) <= base::rank(w, n) <= n,
        selected(d, w, i).len() <= selected(d, w, n).len(),
        selected(d, w, n).take(selected(d, w, i).len() as int) == selected(d, w, i),
    decreases n,
{
    if i == n {
        assert(selected(d, w, n).take(selected(d, w, i).len() as int) =~= selected(d, w, i));
        if n > 0 { subset(d, w, (n-1) as usize, (n-1) as usize); }
    } else {
        subset(d, w, i, (n-1) as usize);
        assert(selected(d, w, n).take(selected(d, w, i).len() as int) =~= selected(d, w, i));
    }
}

proof fn next(d: Seq<u64>, w: Seq<u64>, s: State, start: usize, i: usize, t: State)
    requires admitted(d, w, s, start), i < s.original.len(), !slot::present(d, i),
        t.original == s.original, t.delta == s.delta, additions::ready(t.pending, t.delta.len(), read),
    ensures callable(t, i, base::update(w, i)),
        selected(d, w, i).len() < selected(d, w, s.original.len()).len(),
        keys(s, selected(d, w, s.original.len()))[selected(d, w, i).len() as int] ==
            effective(t.original@, t.delta@, (i, base::update(w, i))),
{
    subset(d, w, (i+1) as usize, s.original.len());
    assert(s.original@[i as int].comparisons.len() == t.delta.len());
    if slot::present(w, i) {
        subset(d, w, i, (i+1) as usize);
        assert(base::rank(w, i) < start);
        assert(s.delta@[base::rank(w, i)].path.len() == 0);
    }
    let prev = selected(d, w, i);
    let slots = selected(d, w, s.original.len());
    let end = prev.len() as int + 1;
    assert(slots.take(end) == prev.push((i, base::update(w, i))));
    assert(slots.take(end)[prev.len() as int] == (i, base::update(w, i)));
}

proof fn trace(d: Seq<u64>, w: Seq<u64>, n: usize, s: State, start: usize, t: State)
    requires admitted(d, w, s, start), n <= s.original.len(), base::prefix(d, w, n, read, emit, s, t),
    ensures t.original == s.original, t.delta == s.delta,
        additions::ready(t.pending, t.delta.len(), read), start <= t.pending.pos <= t.delta.len(),
        t.sent@ == range(start, t.pending.pos), t.sources@ == selected(d, w, n),
        t.cuts.len() == t.sources.len(), t.pending.pos == (if t.cuts.len() == 0 { start } else { t.cuts@.last() }),
        layout(keys(s, selected(d, w, s.original.len())), t.cuts@, start, s.delta.len()),
    decreases n,
{
    if n == 0 {
        assert(t.sent@ =~= range(start, start));
        assert(t.sources@ =~= Seq::<Origin>::empty());
        return;
    }
    let i = (n-1) as usize;
    if slot::present(d, i) {
        trace(d, w, i, s, start, t);
    } else {
        let (prev, row) = choose|v: State, j: usize| base::prefix(d, w, i, read, emit, s, v) &&
            read.ensures((i,), Ok(j)) && #[trigger] emit.ensures((v, j, base::update(w, i)), Ok(t));
        trace(d, w, i, s, start, prev);
        assert(row == i);
        next(d, w, s, start, i, prev);
        let all = keys(s, selected(d, w, s.original.len()));
        let key = effective(prev.original@, prev.delta@, (i, base::update(w, i)));
        assert(all[prev.cuts.len() as int] == key);
        assert(prev.pending.pos <= t.pending.pos <= s.delta.len());
        extend(all, prev.cuts@, start, s.delta.len(), prev.pending.pos, t.pending.pos);
        assert(t.sent@ =~= range(start, t.pending.pos));
    }
}

spec fn conflict(all: Seq<Survivor>, start: usize, len: usize, j: int, e: usize) -> bool {
    &&& 0 <= j < all.len() && start <= e < len && compare(all[j], e) == Err(e)
    &&& forall|k: int, p: usize| 0 <= k < j && start <= p < len ==> #[trigger] compare(all[k], p) is Ok
    &&& forall|p: usize| start <= p < e ==> #[trigger] compare(all[j], p) == Ok(true)
}

proof fn first(all: Seq<Survivor>, cuts: Seq<usize>, start: usize, len: usize, pos: usize, e: usize)
    requires monotone(all, start, len), layout(all, cuts, start, len), cuts.len() < all.len(),
        pos == (if cuts.len() == 0 { start } else { cuts.last() }), start <= pos <= e < len,
        compare(all[cuts.len() as int], e) == Err(e),
        forall|p: usize| pos <= p < e ==> #[trigger] compare(all[cuts.len() as int], p) == Ok(true),
    ensures conflict(all, start, len, cuts.len() as int, e),
{
    let j = cuts.len() as int;
    assert forall|k: int, p: usize| 0 <= k < j && start <= p < len implies #[trigger] compare(all[k], p) is Ok by {
        assert(super::survivors::cut(all[k], start, cuts[k], len));
    }
    assert forall|p: usize| start <= p < e implies #[trigger] compare(all[j], p) == Ok(true) by {
        if p < pos {
            assert(super::survivors::cut(all[j-1], start, cuts[j-1], len));
            assert(compare(all[j-1], p) == Ok(true));
        }
    }
}

pub(super) closed spec fn duplicate(all: Seq<Survivor>, start: usize, len: usize, e: usize) -> bool {
    exists|j: int| #[trigger] conflict(all, start, len, j, e)
}

proof fn failed(d: Seq<u64>, w: Seq<u64>, initial: State, start: usize, n: usize, e: usize)
    requires admitted(d, w, initial, start), initial.original.len() == n,
        exists|i: usize, err: usize| i < n && err == e &&
            #[trigger] base::failed(d, w, i, read, emit, initial, Some(err)),
    ensures !distinct(keys(initial, selected(d, w, n)), start, initial.delta.len()),
        duplicate(keys(initial, selected(d, w, n)), start, initial.delta.len(), e),
{
    let (i, err) = choose|i: usize, err: usize| i < n && err == e &&
        #[trigger] base::failed(d, w, i, read, emit, initial, Some(err));
    let prev = choose|v: State| #[trigger] base::prefix(d, w, i, read, emit, initial, v) &&
        !slot::present(d, i) && emit.ensures((v, i, base::update(w, i)), Err(e));
    trace(d, w, i, initial, start, prev);
    next(d, w, initial, start, i, prev);
    let all = keys(initial, selected(d, w, n));
    assert(compare(all[prev.cuts.len() as int], e) == Err(e));
    first(all, prev.cuts@, start, initial.delta.len(), prev.pending.pos, e);
}

pub(super) fn check<'a>(d: &[u64], w: &[u64], original: &'a [Original<'a>], delta: &'a [Entry<'a>], start: usize)
    -> (result: Result<(Rows, Rows, Vec<Origin>), usize>)
    requires clean(d@, w@, original.len()), start == base::rank(w@, original.len()), start <= delta.len(),
        forall|j: int| 0 <= j < start ==> #[trigger] delta@[j].path.len() == 0,
        forall|j: int| 0 <= j < original.len() ==> #[trigger] original@[j].comparisons.len() == delta.len(),
        monotone(projected(original@, delta@, selected(d@, w@, original.len())), start, delta.len()),
    ensures ({
        let slots = selected(d@, w@, original.len());
        let all = projected(original@, delta@, slots);
        &&& result is Ok <==> distinct(all, start, delta.len())
        &&& result is Ok ==> {
            let (sent, cuts, sources) = result->Ok_0;
            &&& sent@ == range(start, delta.len()) && sources@ == slots
            &&& cuts.len() == slots.len() && layout(all, cuts@, start, delta.len())
        }
        &&& result is Err ==> duplicate(all, start, delta.len(), result->Err_0)
    }),
{
    let pending = additions::load(start, delta.len(), read).unwrap();
    let initial = State { original, delta, pending, sent: Vec::new(), cuts: Vec::new(), sources: Vec::new() };
    let n = original.len();
    assert(admitted(d@, w@, initial, start));
    let ghost all = keys(initial, selected(d@, w@, n));
    let result = base::scan(n, d, w, initial, read, emit);
    let (out, consumed) = match result {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            proof {
                let i = choose|i: usize| i < n && #[trigger] base::failed(d@, w@, i, read, emit, initial, None);
                assert(slot::present(d@, i) && slot::present(w@, i));
            }
            return Err(delta.len());
        },
        Err(e) => {
            proof { failed(d@, w@, initial, start, n, e); }
            return Err(e);
        },
    };
    proof {
        trace(d@, w@, n, initial, start, out);
        complete(all, out.cuts@, start, delta.len());
        assert(consumed == start);
    }
    let sent = finish(out.pending, delta.len(), out.sent);
    assert(sent@ =~= range(start, delta.len()));
    Ok((sent, out.cuts, out.sources))
}
}
