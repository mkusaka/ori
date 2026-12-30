//! Merge the original and logical rows without rereading a pending entry.
use super::tally::Step;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Edit<T> {
    Add(T),
    Delete(usize),
    Match(usize, T, T),
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn allowed<T, E, A: Fn(usize) -> Result<T, E>, B: Fn(usize) -> Result<T, E>,
        C: Fn(usize, T, T) -> Step>(m: usize, n: usize, a: A, b: B, cmp: C,
        i: usize, j: usize, edit: Edit<T>, x: usize, y: usize) -> bool {
        &&& i <= m && j <= n
        &&& match edit {
            Edit::Add(row) => x == i && y == j + 1 && j < n && b.ensures((j,), Ok(row)) &&
                (i == m || exists|old: T| a.ensures((i,), Ok(old)) && #[trigger] cmp.ensures((i, old, row), Step::Add)),
            Edit::Delete(pos) => pos == i && x == i + 1 && y == j && i < m &&
                exists|old: T| #[trigger] a.ensures((i,), Ok(old)) && (j == n || exists|row: T|
                    b.ensures((j,), Ok(row)) && #[trigger] cmp.ensures((i, old, row), Step::Delete)),
            Edit::Match(pos, old, row) => pos == i && x == i + 1 && y == j + 1 && i < m && j < n &&
                a.ensures((i,), Ok(old)) && b.ensures((j,), Ok(row)) && cmp.ensures((i, old, row), Step::Match),
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn path<T, S, E, A: Fn(usize) -> Result<T, E>, B: Fn(usize) -> Result<T, E>,
        C: Fn(usize, T, T) -> Step, F: FnMut(S, Edit<T>) -> Result<S, E>>(
        m: usize, n: usize, a: A, b: B, cmp: C, emit: F, initial: S, x: usize, y: usize, out: S) -> bool
        decreases x + y,
    {
        if x + y == 0 { out == initial } else {
            exists|i: usize, j: usize, prior: S, edit: Edit<T>| i + j < x + y &&
                #[trigger] allowed(m, n, a, b, cmp, i, j, edit, x, y) &&
                path(m, n, a, b, cmp, emit, initial, i, j, prior) && #[trigger] emit.ensures((prior, edit), Ok(out))
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn failure<T, S, E, A: Fn(usize) -> Result<T, E>, B: Fn(usize) -> Result<T, E>,
        C: Fn(usize, T, T) -> Step, F: FnMut(S, Edit<T>) -> Result<S, E>>(
        m: usize, n: usize, a: A, b: B, cmp: C, emit: F, initial: S, i: usize, j: usize, state: S, e: E) -> bool {
        &&& i <= m && j <= n
        &&& path(m, n, a, b, cmp, emit, initial, i, j, state)
        &&& (i < m && a.ensures((i,), Err(e))) || (j < n && b.ensures((j,), Err(e))) ||
            exists|edit: Edit<T>, x: usize, y: usize| #[trigger] allowed(m, n, a, b, cmp, i, j, edit, x, y) &&
                emit.ensures((state, edit), Err(e))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: usize| i < m ==> #[trigger] a.requires((i,)),
        forall|j: usize| j < n ==> #[trigger] b.requires((j,)),
        forall|i: usize, old: T, row: T| i < m ==> #[trigger] cmp.requires((i, old, row)),
        forall|s: S, edit: Edit<T>| #[trigger] emit.requires((s, edit)),
    ensures ret is Ok ==> path(m, n, a, b, cmp, emit, initial, m, n, ret->Ok_0),
        ret is Err ==> exists|i: usize, j: usize, s: S, e: E| e == ret->Err_0 &&
            #[trigger] failure(m, n, a, b, cmp, emit, initial, i, j, s, e),
))]
#[inline]
pub(super) fn compare<T: Copy, S, E>(
    m: usize,
    n: usize,
    initial: S,
    a: impl Fn(usize) -> Result<T, E>,
    b: impl Fn(usize) -> Result<T, E>,
    cmp: impl Fn(usize, T, T) -> Step,
    emit: impl FnMut(S, Edit<T>) -> Result<S, E>,
) -> Result<S, E> {
    let mut push = emit;
    let mut state = initial;
    let (mut i, mut j) = (0, 0);
    let (mut old, mut next) = (None, None);
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= m, j <= n, push == emit,
            old is Some ==> i < m && a.ensures((i,), Ok(old->Some_0)),
            next is Some ==> j < n && b.ensures((j,), Ok(next->Some_0)),
            path(m, n, a, b, cmp, emit, initial, i, j, state),
            forall|p: usize| p < m ==> #[trigger] a.requires((p,)),
            forall|q: usize| q < n ==> #[trigger] b.requires((q,)),
            forall|p: usize, x: T, y: T| p < m ==> #[trigger] cmp.requires((p, x, y)),
            forall|s: S, edit: Edit<T>| #[trigger] emit.requires((s, edit)),
        decreases m - i + (n - j),
    ))]
    loop {
        if next.is_none() && j < n {
            next = match b(j) {
                Ok(row) => Some(row),
                Err(e) => {
                    #[cfg(verus_only)]
                    proof! { assert(failure(m, n, a, b, cmp, emit, initial, i, j, state, e)); }
                    return Err(e);
                }
            };
        }
        if old.is_none() && i < m {
            old = match a(i) {
                Ok(row) => Some(row),
                Err(e) => {
                    #[cfg(verus_only)]
                    proof! { assert(failure(m, n, a, b, cmp, emit, initial, i, j, state, e)); }
                    return Err(e);
                }
            };
        }
        let edit = match (old, next) {
            (None, None) => return Ok(state),
            (None, Some(row)) => Edit::Add(row),
            (Some(_), None) => Edit::Delete(i),
            (Some(before), Some(row)) => match cmp(i, before, row) {
                Step::Add => Edit::Add(row),
                Step::Delete => Edit::Delete(i),
                Step::Match => Edit::Match(i, before, row),
            },
        };
        #[cfg(verus_only)]
        let prior = (i, j);
        if !matches!(edit, Edit::Add(_)) {
            old = None;
            i += 1;
        }
        if !matches!(edit, Edit::Delete(_)) {
            next = None;
            j += 1;
        }
        #[cfg(verus_only)]
        proof! { assert(allowed(m, n, a, b, cmp, prior.0, prior.1, edit, i, j)); }
        state = match push(state, edit) {
            Ok(out) => {
                #[cfg(verus_only)]
                proof! {
                    assert(path(m, n, a, b, cmp, emit, initial, prior.0, prior.1, state));
                    assert(prior.0 + prior.1 < i + j);
                    assert(emit.ensures((state, edit), Ok(out)));
                    assert(path(m, n, a, b, cmp, emit, initial, i, j, out));
                }
                out
            }
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failure(m, n, a, b, cmp, emit, initial, prior.0, prior.1, state, e)); }
                return Err(e);
            }
        };
    }
}
