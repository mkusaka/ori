//! F65: split writer traversal of original and logical rows.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/split/tally.rs"]
mod tally;
#[path = "../../crates/fori/index/src/split/walk.rs"]
mod walk;
use std::cmp::Ordering;
use tally::Step;
use walk::Edit;
use vstd::prelude::*;
verus! {
type Rows = (Vec<usize>, Vec<usize>, Vec<(usize, usize)>);

fn read(i: usize) -> (r: Result<usize, ()>)
    ensures r == Ok(i),
{ Ok(i) }

fn collect(rows: Rows, edit: Edit<usize>) -> (r: Result<Rows, ()>)
    ensures r is Ok, ({
        let (a, b, pairs) = rows;
        let (x, y, matched) = r->Ok_0;
        match edit {
            Edit::Add(j) => x@ == a@ && y@ == b@.push(j) && matched@ == pairs@,
            Edit::Delete(i) => x@ == a@.push(i) && y@ == b@ && matched@ == pairs@,
            Edit::Match(i, old, j) => x@ == a@.push(old) && y@ == b@.push(j) && matched@ == pairs@.push((i, j)),
        }
    }),
{
    let (mut a, mut b, mut pairs) = rows;
    match edit {
        Edit::Add(j) => b.push(j),
        Edit::Delete(i) => a.push(i),
        Edit::Match(i, old, j) => {
            a.push(old);
            b.push(j);
            pairs.push((i, j));
        }
    }
    Ok((a, b, pairs))
}

spec fn ordinals(n: usize) -> Seq<usize> { Seq::new(n as nat, |i: int| i as usize) }

spec fn consistent(pairs: Seq<(usize, usize)>, removed: Seq<bool>, base: Seq<u8>, current: Seq<u8>, x: usize, y: usize) -> bool {
    forall|k: int| 0 <= k < pairs.len() ==> {
        let (i, j) = #[trigger] pairs[k];
        &&& i < x && j < y && !removed[i as int] && base[i as int] == current[j as int]
        &&& k > 0 ==> pairs[k-1].0 < i && pairs[k-1].1 < j
    }
}

#[verifier::prophetic]
spec fn respects<C: Fn(usize, usize, usize) -> Step>(cmp: C, removed: Seq<bool>, base: Seq<u8>, current: Seq<u8>) -> bool {
    forall|i: usize, j: usize| i < removed.len() && j < current.len() &&
        #[trigger] cmp.ensures((i, i, j), Step::Match) ==> !removed[i as int] && base[i as int] == current[j as int]
}

proof fn coverage<C: Fn(usize, usize, usize) -> Step>(m: usize, n: usize, cmp: C, removed: Seq<bool>,
    base: Seq<u8>, current: Seq<u8>, initial: Rows, x: usize, y: usize, out: Rows)
    requires x <= m == removed.len() == base.len(), y <= n == current.len(), respects(cmp, removed, base, current),
        initial.0@.len() == 0, initial.1@.len() == 0, initial.2@.len() == 0,
        walk::path(m, n, read, read, cmp, collect, initial, x, y, out),
    ensures out.0@ == ordinals(x), out.1@ == ordinals(y), consistent(out.2@, removed, base, current, x, y),
    decreases x + y,
{
    if x + y == 0 {
        assert(out.0@ =~= ordinals(x));
        assert(out.1@ =~= ordinals(y));
        return;
    }
    let (i, j, prior, edit) = choose|i: usize, j: usize, p: Rows, e: Edit<usize>| i + j < x + y &&
        #[trigger] walk::allowed(m, n, read, read, cmp, i, j, e, x, y) &&
        walk::path(m, n, read, read, cmp, collect, initial, i, j, p) && #[trigger] collect.ensures((p, e), Ok(out));
    coverage(m, n, cmp, removed, base, current, initial, i, j, prior);
    if x > i { assert(ordinals(i).push(i) =~= ordinals(x)); }
    if y > j { assert(ordinals(j).push(j) =~= ordinals(y)); }
    match edit {
        Edit::Add(row) => { assert(row == j); }
        Edit::Delete(pos) => { assert(pos == i); }
        Edit::Match(pos, old, row) => {
            assert(pos == i && old == i && row == j);
            assert(!removed[i as int] && base[i as int] == current[j as int]);
            assert(out.2@ == prior.2@.push((i, j)));
        }
    }
    assert forall|k: int| 0 <= k < out.2@.len() implies {
        let (a, b) = #[trigger] out.2@[k];
        &&& a < x && b < y && !removed[a as int] && base[a as int] == current[b as int]
        &&& k > 0 ==> out.2@[k-1].0 < a && out.2@[k-1].1 < b
    } by {
        if k < prior.2@.len() { assert(out.2@[k] == prior.2@[k]); }
        if k > 0 { assert(out.2@[k-1] == prior.2@[k-1]); }
    }
}

// Arbitrary relative path order and stages at each pair of ordinals.
fn check(removed: &[bool], current: &[u8], order: impl Fn(usize, usize) -> Ordering, stages: &[u8])
    requires removed.len() == stages.len(), forall|i: usize, j: usize| #[trigger] order.requires((i, j)),
{
    let m = removed.len();
    let n = current.len();
    let cmp = |i: usize, _: usize, j: usize| -> (s: Step)
        requires i < m,
        ensures removed@[i as int] ==> s == Step::Delete,
            j < n && s == Step::Match ==> current@[j as int] == stages@[i as int],
    {
        let stage = if j < n { current[j] } else { 0 };
        tally::step(removed[i], || order(i, j), stage, stages[i])
    };
    let initial = (Vec::new(), Vec::new(), Vec::new());
    let result = walk::compare(m, n, initial, read, read, cmp, collect);
    proof {
        assert(respects(cmp, removed@, stages@, current@));
        if result is Err {
            let (i, j, state, e) = choose|i: usize, j: usize, p: Rows, e: ()| e == result->Err_0 &&
                #[trigger] walk::failure(m, n, read, read, cmp, collect, initial, i, j, p, e);
            assert(!read.ensures((i,), Err(e)) && !read.ensures((j,), Err(e)));
            assert forall|edit: Edit<usize>| !#[trigger] collect.ensures((state, edit), Err(e)) by {}
            assert(false);
        }
        coverage(m, n, cmp, removed@, stages@, current@, initial, m, n, result->Ok_0);
    }
}
}
