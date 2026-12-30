//! F92: connect the original slot walk to the named-addition cuts.
use super::{Key, base, read, slot, survivors::{self, Survivor}};
use vstd::prelude::*;
verus! {

pub(super) type Origin = (usize, Option<usize>);
type Sources = Vec<Origin>;

fn record(rows: Sources, i: usize, k: Option<usize>) -> (r: Result<Sources, usize>)
    ensures r is Ok, (r->Ok_0)@ == rows@.push((i, k)),
{
    let mut out = rows;
    out.push((i, k));
    Ok(out)
}

pub(super) open spec fn clean(d: Seq<u64>, w: Seq<u64>, n: usize) -> bool {
    forall|i: usize| i < n ==> !(#[trigger] slot::present(d, i) && slot::present(w, i))
}

// Original ordinals in the left projection, dense replacement ordinals in the right.
pub(super) open spec fn selected(d: Seq<u64>, w: Seq<u64>, n: usize) -> Seq<Origin>
    decreases n,
{
    if n == 0 { Seq::empty() } else {
        let i = (n-1) as usize;
        let prev = selected(d, w, i);
        if slot::present(d, i) { prev } else { prev.push((i, base::update(w, i))) }
    }
}

pub(super) open spec fn bounded(rows: Seq<Origin>, n: usize, count: int) -> bool {
    forall|i: int| 0 <= i < rows.len() ==> {
        let (pos, change) = #[trigger] rows[i];
        &&& pos < n
        &&& change is Some ==> change->Some_0 < count
    }
}

proof fn projection(d: Seq<u64>, w: Seq<u64>, n: usize, initial: Sources, out: Sources)
    requires initial@.len() == 0, base::prefix(d, w, n, read, record, initial, out),
    ensures clean(d, w, n), out@ == selected(d, w, n),
        0 <= base::rank(w, n) <= n, bounded(out@, n, base::rank(w, n)),
    decreases n,
{
    if n == 0 { assert(out@ =~= Seq::empty()); }
    else {
        let i = (n-1) as usize;
        if slot::present(d, i) {
            projection(d, w, i, initial, out);
        } else {
            let (prior, row) = choose|v: Sources, k: usize| base::prefix(d, w, i, read, record, initial, v) &&
                read.ensures((i,), Ok(k)) && #[trigger] record.ensures((v, k, base::update(w, i)), Ok(out));
            projection(d, w, i, initial, prior);
            assert(row == i);
            assert(out@ == prior@.push((i, base::update(w, i))));
        }
    }
}

pub(super) fn select(d: &[u64], w: &[u64], n: usize) -> (r: Option<(Sources, usize)>)
    ensures r is Some <==> clean(d@, w@, n),
        r is Some ==> {
            let (rows, count) = r->Some_0;
            &&& rows@ == selected(d@, w@, n) && count == base::rank(w@, n)
            &&& bounded(rows@, n, count as int)
        },
{
    let initial = Vec::new();
    let result = base::scan(n, d, w, initial, read, record);
    proof {
        match &result {
            Ok(Some((rows, _))) => { projection(d@, w@, n, initial, *rows); },
            Ok(None) => {
                let i = choose|i: usize| i < n && #[trigger] base::failed(d@, w@, i, read, record, initial, None);
                assert(slot::present(d@, i) && slot::present(w@, i));
            },
            Err(_) => {
                let (i, e) = choose|i: usize, e: usize| i < n && #[trigger] base::failed(d@, w@, i, read, record, initial, Some(e));
                assert(false);
            },
        }
    }
    result.unwrap()
}

pub(super) struct Entry<'a> { pub(super) path: &'a [u8], pub(super) stage: u8 }
pub(super) struct Original<'a> { pub(super) entry: Entry<'a>, pub(super) comparisons: &'a [Key] }

pub(super) open spec fn effective<'a>(original: Seq<Original<'a>>, delta: Seq<Entry>, o: Origin) -> Survivor<'a> {
    let b = original[o.0 as int];
    let stage = match o.1 { Some(k) => delta[k as int].stage, None => b.entry.stage };
    Survivor { keys: b.comparisons, stage }
}

pub(super) open spec fn projected<'a>(original: Seq<Original<'a>>, delta: Seq<Entry>, rows: Seq<Origin>) -> Seq<Survivor<'a>> {
    Seq::new(rows.len(), |j: int| effective(original, delta, rows[j]))
}

pub(super) fn resolve<'a>(original: &[Original<'a>], delta: &[Entry<'a>], rows: &[Origin])
    -> (r: Result<(Vec<Survivor<'a>>, Vec<&'a [u8]>), usize>)
    requires bounded(rows@, original.len(), delta.len() as int),
    ensures r is Ok ==> {
        let (keys, names) = r->Ok_0;
        &&& keys@ == projected(original@, delta@, rows@) && names@.len() == rows@.len()
        &&& forall|j: int| 0 <= j < names@.len() ==> #[trigger] names@[j]@ == original@[rows@[j].0 as int].entry.path@
    }, r is Err ==> {
        let j = r->Err_0;
        &&& j < rows.len() && rows@[j as int].1 is Some
        &&& delta@[rows@[j as int].1->Some_0 as int].path@.len() > 0
    },
{
    let mut keys = Vec::<Survivor>::new();
    let mut names = Vec::<&[u8]>::new();
    let mut j = 0usize;
    while j < rows.len()
        invariant j == keys@.len() == names@.len() <= rows@.len(),
            bounded(rows@, original.len(), delta.len() as int),
            forall|i: int| 0 <= i < j ==> #[trigger] keys@[i] == effective(original@, delta@, rows@[i]),
            forall|i: int| 0 <= i < j ==> #[trigger] names@[i]@ == original@[rows@[i].0 as int].entry.path@,
        decreases rows.len() - j,
    {
        let (pos, update) = rows[j];
        let b = &original[pos];
        let (name, stage) = match update {
            None => (b.entry.path, b.entry.stage),
            Some(k) => {
                let change = &delta[k];
                let Some(path) = slot::inherited(b.entry.path, change.path) else { return Err(j); };
                (path, change.stage)
            },
        };
        names.push(name);
        keys.push(Survivor { keys: b.comparisons, stage });
        j += 1;
    }
    assert(keys@ =~= projected(original@, delta@, rows@));
    Ok((keys, names))
}

// Survivor j follows j earlier survivors and cuts[j] - start additions.
pub(super) open spec fn position(cuts: Seq<usize>, start: usize, j: int) -> int {
    j + cuts[j] - start
}

proof fn increasing(keys: Seq<Survivor>, cuts: Seq<usize>, start: usize, len: usize, i: int, j: int)
    requires survivors::layout(keys, cuts, start, len), 0 <= i <= j < cuts.len(),
    ensures cuts[i] <= cuts[j], position(cuts, start, i) + j - i <= position(cuts, start, j),
    decreases j - i,
{
    if i < j { increasing(keys, cuts, start, len, i, j-1); }
}

pub(super) enum Source { Base(Origin), Addition(usize) }

pub(super) open spec fn at(slots: Seq<Origin>, cuts: Seq<usize>, start: usize, q: usize, src: Source) -> bool {
    match src {
        Source::Base(o) => exists|j: int| 0 <= j < slots.len() &&
            #[trigger] position(cuts, start, j) == q && slots[j] == o,
        Source::Addition(k) => exists|n: int| 0 <= n <= slots.len() && k == start + q - n &&
            (n > 0 ==> position(cuts, start, n-1) < q) &&
            (n < slots.len() ==> #[trigger] position(cuts, start, n) > q),
    }
}

pub(super) fn locate(keys: &[Survivor], rows: &[Origin], cuts: &[usize], added: &[usize],
    start: usize, len: usize, q: usize) -> (source: Source)
    requires start <= len, keys.len() == rows.len() == cuts.len(),
        survivors::layout(keys@, cuts@, start, len), added@ == super::range(start, len),
        q < rows.len() + len - start <= usize::MAX,
    ensures at(rows@, cuts@, start, q, source), match source {
        Source::Base(_) => true,
        Source::Addition(i) => {
            &&& start <= i < len
            &&& forall|j: int| 0 <= j < rows.len() ==> {
                let p = #[trigger] position(cuts@, start, j);
                &&& p != q
                &&& survivors::compare(keys@[j], i) == Ok(q < p)
            }
        },
    },
{
    let mut j = 0usize;
    while j < rows.len()
        invariant start <= len, keys.len() == rows.len() == cuts.len(), j <= rows.len(), j <= q,
            survivors::layout(keys@, cuts@, start, len), added@ == super::range(start, len),
            q < rows.len() + len - start <= usize::MAX,
            forall|k: int| 0 <= k < j ==> #[trigger] position(cuts@, start, k) < q,
        ensures j <= rows.len(), j <= q,
            forall|k: int| 0 <= k < j ==> #[trigger] position(cuts@, start, k) < q,
            j < rows.len() ==> position(cuts@, start, j as int) > q,
        decreases rows.len() - j,
    {
        assert(survivors::cut(keys@[j as int], start, cuts@[j as int], len));
        let p = j + (cuts[j] - start);
        if p == q {
            assert(position(cuts@, start, j as int) == q);
            return Source::Base(rows[j]);
        }
        if p > q { break; }
        j += 1;
    }
    proof {
        if j < rows.len() {
            assert(survivors::cut(keys@[j as int], start, cuts@[j as int], len));
        }
        assert(q-j < len-start);
    }
    let i = added[q-j];
    assert(i == start + q - j);
    assert(j > 0 ==> position(cuts@, start, j-1) < q);
    assert(j < rows.len() ==> position(cuts@, start, j as int) > q);
    assert forall|k: int| 0 <= k < rows.len() implies {
        let p = #[trigger] position(cuts@, start, k);
        &&& p != q
        &&& survivors::compare(keys@[k], i) == Ok(q < p)
    } by {
        assert(survivors::cut(keys@[k], start, cuts@[k], len));
        if k < j {
            increasing(keys@, cuts@, start, len, k, j-1);
            assert(position(cuts@, start, j-1) < q);
        } else {
            increasing(keys@, cuts@, start, len, j as int, k);
        }
    }
    Source::Addition(i)
}

fn check(d: &[u64], w: &[u64], original: &[Original], delta: &[Entry], q: usize)
    requires clean(d@, w@, original.len()) && base::rank(w@, original.len()) <= delta.len() ==>
        survivors::monotone(projected(original@, delta@, selected(d@, w@, original.len())),
        base::rank(w@, original.len()) as usize, delta.len()),
{
    let Some((rows, count)) = select(d, w, original.len()) else { return; };
    if count > delta.len() { return; }
    let (keys, names) = match resolve(original, delta, &rows) {
        Err(j) => {
            assert(rows@[j as int].1 is Some);
            let ghost k = rows@[j as int].1->Some_0;
            assert(k < count && delta@[k as int].path@.len() > 0);
            return;
        },
        Ok(pair) => pair,
    };
    let (added, cuts) = match survivors::walk(&keys, count, delta.len()) {
        Err((j, i)) => {
            assert(keys@[j as int] == effective(original@, delta@, rows@[j as int]));
            assert(count <= i < delta.len() && survivors::compare(keys@[j as int], i) == Err(i));
            return;
        },
        Ok(pair) => pair,
    };
    let Some(total) = rows.len().checked_add(added.len()) else { return; };
    if q >= total { return; }
    match locate(&keys, &rows, &cuts, &added, count, delta.len(), q) {
        Source::Base(o) => {
            proof {
                let j = choose|j: int| 0 <= j < rows.len() &&
                    #[trigger] position(cuts@, count, j) == q && rows@[j] == o;
                assert(names@[j]@ == original@[o.0 as int].entry.path@);
                assert(keys@[j] == effective(original@, delta@, o));
                assert(o.1 is Some ==> o.1->Some_0 < count);
            }
        },
        Source::Addition(i) => { assert(count <= i < delta.len()); },
    }
}
}
