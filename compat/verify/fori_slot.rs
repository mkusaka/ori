//! F20 and F68: split-index slot decisions and edit routing.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/slot.rs"]
mod slot;
#[path = "../../crates/fori/index/src/bitmap/dirty.rs"]
mod dirty;
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/splice/visit.rs"]
mod visit;
mod splice_monitor;
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/split/tally.rs"]
mod tally;
#[path = "../../crates/fori/index/src/split/walk.rs"]
mod walk;
#[path = "../../crates/fori/index/src/split/record.rs"]
mod record;
use walk::Edit;
use record::Row;
use vstd::prelude::*;
use slot::{Action, present};

verus! {
proof fn isolate(word: u64, bit: u64, other: u64)
    requires bit < 64, other < 64,
    ensures ((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0),
{
    assert(((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0)) by (bit_vector)
        requires bit < 64u64, other < 64u64;
}

// Include the zero-filled gap and all positions beyond the new last word.
fn single(words: &mut Vec<u64>, pos: usize, other: usize)
    requires old(words)@.len() <= pos / 64 + 1,
    ensures present(final(words)@, pos),
        present(final(words)@, other) == (other == pos || present(old(words)@, other)),
{
    let ghost before = words@;
    let result = slot::mark(words, pos);
    assert(result is Some);
    proof {
        preserve(before, words@, pos, other);
    }
}

proof fn preserve(before: Seq<u64>, after: Seq<u64>, pos: usize, other: usize)
    requires before.len() <= pos / 64 + 1, record::marked(before, after, pos),
    ensures present(after, pos), present(after, other) == (other == pos || present(before, other)),
{
    let prior = if pos / 64 < before.len() { before.last() } else { 0u64 };
    isolate(prior, (pos % 64) as u64, (pos % 64) as u64);
    assert(0u64 & (1u64 << (other % 64)) == 0) by (bit_vector);
    if other / 64 == pos / 64 {
        isolate(prior, (pos % 64) as u64, (other % 64) as u64);
        assert(other == pos <==> other % 64 == pos % 64);
        assert(after[other as int / 64] == after.last());
        assert(other / 64 < before.len() ==> before[other as int / 64] == prior);
        assert(present(after, other) == (other == pos || present(before, other)));
    } else if other / 64 < pos / 64 {
        assert(after[other as int / 64] == if other / 64 < before.len() {
            before[other as int / 64]
        } else { 0u64 });
        assert(present(after, other) == present(before, other));
    }
}

// F68: the collector records the expected action independently of the maps.
struct Trace {
    deleted: Vec<u64>,
    replaced: Vec<u64>,
    expected: Vec<Action>,
}

spec fn agrees(t: Trace, p: usize) -> bool {
    &&& present(t.deleted@, p) == (p < t.expected@.len() && t.expected@[p as int] == Action::Delete)
    &&& present(t.replaced@, p) == (p < t.expected@.len() && t.expected@[p as int] == Action::Replace)
}

spec fn valid(t: Trace, n: usize) -> bool {
    &&& t.expected@.len() == n
    &&& t.deleted@.len() <= n / 64 + 1
    &&& t.replaced@.len() <= n / 64 + 1
    &&& forall|p: usize| #[trigger] agrees(t, p)
}

spec fn aligned(edit: Edit<u32>, n: usize) -> bool {
    match edit {
        Edit::Add(_) => true,
        Edit::Delete(i) | Edit::Match(i, _, _) => i == n && i < usize::MAX,
    }
}

spec fn expected(prior: Seq<Action>, edit: Edit<u32>) -> Seq<Action> {
    match edit {
        Edit::Add(_) => prior,
        Edit::Delete(_) => prior.push(Action::Delete),
        Edit::Match(_, a, b) => prior.push(if a == b { Action::Keep } else { Action::Replace }),
    }
}

// walk::compare requires an emitter callable even on unreachable states.
fn emit(state: Trace, edit: Edit<u32>) -> (r: Result<Trace, ()>)
    ensures ({
        let n = state.expected@.len() as usize;
        valid(state, n) && aligned(edit, n) ==> {
            &&& r is Ok
            &&& r->Ok_0.expected@ == expected(state.expected@, edit)
            &&& valid(r->Ok_0, if edit is Add { n } else { (n + 1) as usize })
        }
    }),
{
    let Trace { mut deleted, mut replaced, mut expected } = state;
    let n = expected.len();
    if deleted.len() > n / 64 + 1 || replaced.len() > n / 64 + 1 { return Err(()); }
    match &edit {
        Edit::Add(_) => (),
        Edit::Delete(i) => {
            if *i != n || n == usize::MAX { return Err(()); }
            expected.push(Action::Delete);
        }
        Edit::Match(i, a, b) => {
            if *i != n || n == usize::MAX { return Err(()); }
            expected.push(if *a == *b { Action::Keep } else { Action::Replace });
        }
    }
    let row = record::route(&mut deleted, &mut replaced, edit, |old: u32, new: u32| -> (changed: bool)
        ensures changed == (old != new),
    { old != new });
    let out = Trace { deleted, replaced, expected };
    proof {
        assert(match edit {
            Edit::Add(b) => row == Some(Row::Add(b)),
            Edit::Delete(_) => row == Some(Row::Skip),
            Edit::Match(_, a, b) => row == Some(if a == b { Row::Skip } else { Row::Replace(b) }),
        });
        if valid(state, n) {
            assert forall|p: usize| #[trigger] agrees(out, p) by {
                assert(agrees(state, p));
                match edit {
                    Edit::Delete(_) => preserve(state.deleted@, out.deleted@, n, p),
                    Edit::Match(_, a, b) => {
                        if a != b { preserve(state.replaced@, out.replaced@, n, p); }
                    }
                    _ => (),
                }
                if p < n { assert(out.expected@[p as int] == state.expected@[p as int]); }
            }
        }
    }
    Ok(out)
}

proof fn prefix<A: Fn(usize) -> Result<u32, ()>, B: Fn(usize) -> Result<u32, ()>,
    C: Fn(usize, u32, u32) -> tally::Step>(m: usize, n: usize, a: A, b: B, cmp: C,
    initial: Trace, x: usize, y: usize, out: Trace)
    requires valid(initial, 0), walk::path(m, n, a, b, cmp, emit, initial, x, y, out),
    ensures valid(out, x),
    decreases x + y,
{
    if x + y == 0 { return; }
    let (i, j, state, edit) = choose|i: usize, j: usize, state: Trace, e: Edit<u32>| i + j < x + y &&
        #[trigger] walk::allowed(m, n, a, b, cmp, i, j, e, x, y) &&
        walk::path(m, n, a, b, cmp, emit, initial, i, j, state) && #[trigger] emit.ensures((state, e), Ok(out));
    prefix(m, n, a, b, cmp, initial, i, j, state);
    assert(aligned(edit, i));
    assert(out.expected@ == expected(state.expected@, edit));
}

// No assumptions about the comparison decisions are needed for routing.
fn scan(base: &[u32], current: &[u32], pos: usize, cmp: impl Fn(usize, u32, u32) -> tally::Step)
    requires pos < base.len(), forall|i: usize, x: u32, y: u32| i < base.len() ==> #[trigger] cmp.requires((i, x, y)),
{
    let m = base.len();
    let n = current.len();
    let a = |i: usize| -> (r: Result<u32, ()>) requires i < m, ensures r == Ok(base@[i as int]), { Ok(base[i]) };
    let b = |j: usize| -> (r: Result<u32, ()>) requires j < n, ensures r == Ok(current@[j as int]), { Ok(current[j]) };
    let initial = Trace { deleted: Vec::new(), replaced: Vec::new(), expected: Vec::new() };
    assert(valid(initial, 0));
    let result = walk::compare(m, n, initial, a, b, cmp, emit);
    proof {
        if result is Err {
            let (i, j, state, error) = choose|i: usize, j: usize, s: Trace, e: ()| e == result->Err_0 &&
                #[trigger] walk::failure(m, n, a, b, cmp, emit, initial, i, j, s, e);
            prefix(m, n, a, b, cmp, initial, i, j, state);
            assert(i < m ==> !a.ensures((i,), Err(error)));
            assert(j < n ==> !b.ensures((j,), Err(error)));
            let (edit, x, y) = choose|e: Edit<u32>, x: usize, y: usize|
                #[trigger] walk::allowed(m, n, a, b, cmp, i, j, e, x, y) && emit.ensures((state, e), Err(error));
            assert(aligned(edit, i));
            assert(false);
        }
        prefix(m, n, a, b, cmp, initial, m, n, result->Ok_0);
    }
    let trace = result.unwrap();
    assert(agrees(trace, pos));
    let action = slot::action(&trace.deleted, &trace.replaced, pos);
    assert(action == Some(trace.expected@[pos as int]));
}

fn added_bit(deleted: &mut Vec<u64>, replaced: &[u64], pos: usize, other: usize)
    requires old(deleted)@.len() <= pos / 64 + 1, other != pos,
{
    let previous = slot::action(deleted.as_slice(), replaced, other);
    single(deleted, pos, other);
    let current = slot::action(deleted.as_slice(), replaced, other);
    assert(current == previous);
    let selected = slot::action(deleted.as_slice(), replaced, pos);
    assert(selected == if present(replaced@, pos) { None } else { Some(Action::Delete) });
}

fn replacement(deleted: &[u64], replaced: &mut Vec<u64>, pos: usize, base: &[u8], update: &[u8])
    requires old(replaced)@.len() <= pos / 64 + 1,
{
    single(replaced, pos, pos);
    let selected = slot::action(deleted, replaced.as_slice(), pos);
    assert(selected is None <==> present(deleted@, pos));
    if let Some(action) = selected {
        assert(action is Replace);
        let name = slot::inherited(base, update);
        assert(name is None <==> update@.len() != 0);
        if let Some(path) = name { assert(path@ == base@); }
    }
}
}
