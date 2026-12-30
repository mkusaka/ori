//! Walk original slots; only replacements consume the anonymous delta prefix.
use super::slot::{self, Action};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn rank(words: Seq<u64>, pos: usize) -> int
        decreases pos,
    {
        if pos == 0 { 0 }
        else {
            let i = (pos - 1) as usize;
            rank(words, i) + if slot::present(words, i) { 1int } else { 0int }
        }
    }

    pub(super) open spec fn update(words: Seq<u64>, pos: usize) -> Option<usize> {
        if slot::present(words, pos) { Some(rank(words, pos) as usize) } else { None }
    }

    #[verifier::prophetic]
    pub(super) open spec fn prefix<T, S, E, R: Fn(usize) -> Result<T, E>, F: FnMut(S, T, Option<usize>) -> Result<S, E>>(
        deleted: Seq<u64>, replaced: Seq<u64>, pos: usize, read: R, emit: F, initial: S, state: S,
    ) -> bool
        decreases pos,
    {
        if pos == 0 { state == initial }
        else {
            let i = (pos - 1) as usize;
            if slot::present(deleted, i) {
                &&& !slot::present(replaced, i)
                &&& prefix(deleted, replaced, i, read, emit, initial, state)
                &&& exists|row: T| #[trigger] read.ensures((i,), Ok(row))
            } else {
                exists|prior: S, row: T| prefix(deleted, replaced, i, read, emit, initial, prior) &&
                    read.ensures((i,), Ok(row)) && #[trigger] emit.ensures((prior, row, update(replaced, i)), Ok(state))
            }
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn failed<T, S, E, R: Fn(usize) -> Result<T, E>, F: FnMut(S, T, Option<usize>) -> Result<S, E>>(
        deleted: Seq<u64>, replaced: Seq<u64>, i: usize, read: R, emit: F, initial: S, error: Option<E>,
    ) -> bool {
        exists|prior: S| #[trigger] prefix(deleted, replaced, i, read, emit, initial, prior) && match error {
            None => slot::present(deleted, i) && slot::present(replaced, i) &&
                exists|row: T| #[trigger] read.ensures((i,), Ok(row)),
            Some(e) => read.ensures((i,), Err(e)) || (!slot::present(deleted, i) &&
                exists|row: T| #[trigger] read.ensures((i,), Ok(row)) && emit.ensures((prior, row, update(replaced, i)), Err(e))),
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: usize| i < len ==> #[trigger] read.requires((i,)),
        forall|s: S, row: T, k: Option<usize>| #[trigger] emit.requires((s, row, k)),
    ensures ret is Ok && ret->Ok_0 is Some ==> ({
            let (state, n) = (ret->Ok_0)->Some_0;
            n == rank(replaced@, len) && prefix(deleted@, replaced@, len, read, emit, initial, state)
        }),
        ret == Ok(None) ==> exists|i: usize| i < len && #[trigger] failed(deleted@, replaced@, i, read, emit, initial, None),
        ret is Err ==> exists|i: usize, e: E| i < len && e == ret->Err_0 && #[trigger] failed(deleted@, replaced@, i, read, emit, initial, Some(e)),
))]
#[inline]
pub(super) fn scan<T, S, E>(
    len: usize,
    deleted: &[u64],
    replaced: &[u64],
    initial: S,
    read: impl Fn(usize) -> Result<T, E>,
    emit: impl FnMut(S, T, Option<usize>) -> Result<S, E>,
) -> Result<Option<(S, usize)>, E> {
    let mut step = emit;
    let mut state = initial;
    let mut changes = 0;
    let mut pos = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant pos <= len, changes <= pos, step == emit,
            changes == rank(replaced@, pos), prefix(deleted@, replaced@, pos, read, emit, initial, state),
            forall|i: usize| i < len ==> #[trigger] read.requires((i,)),
            forall|s: S, row: T, k: Option<usize>| #[trigger] emit.requires((s, row, k)),
        decreases len - pos,
    ))]
    while pos < len {
        let row = match read(pos) {
            Ok(row) => row,
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failed(deleted@, replaced@, pos, read, emit, initial, Some(e))); }
                return Err(e);
            }
        };
        #[cfg(verus_only)]
        proof! { assert(read.ensures((pos,), Ok(row))); }
        let replacement = match slot::action(deleted, replaced, pos) {
            None => {
                #[cfg(verus_only)]
                proof! { assert(failed(deleted@, replaced@, pos, read, emit, initial, None)); }
                return Ok(None);
            }
            Some(Action::Delete) => {
                #[cfg(verus_only)]
                proof! { assert(prefix(deleted@, replaced@, (pos + 1) as usize, read, emit, initial, state)); }
                pos += 1;
                continue;
            }
            Some(Action::Keep) => None,
            Some(Action::Replace) => {
                let index = changes;
                changes += 1;
                Some(index)
            }
        };
        state = match step(state, row, replacement) {
            Ok(next) => {
                #[cfg(verus_only)]
                proof! {
                    assert(emit.ensures((state, row, update(replaced@, pos)), Ok(next)));
                    assert(prefix(deleted@, replaced@, (pos + 1) as usize, read, emit, initial, next));
                }
                next
            }
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failed(deleted@, replaced@, pos, read, emit, initial, Some(e))); }
                return Err(e);
            }
        };
        pos += 1;
    }
    Ok(Some((state, changes)))
}
