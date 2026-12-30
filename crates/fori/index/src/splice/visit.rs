//! Carry the previous path across both edited entries and untouched runs.
use super::plan::{Piece, Source};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(crate) open spec fn done<T, S, E, F: FnMut(S, usize, &Source<T>) -> Result<S, E>>(
        pieces: Seq<Piece<T>>, i: int, initial: S, emit: F, state: S,
    ) -> bool
        decreases i,
    {
        if i <= 0 { state == initial }
        else {
            let p = pieces[i - 1];
            exists|prior: S| done(pieces, i - 1, initial, emit, prior) &&
                #[trigger] emit.ensures((prior, p.first, &p.source), Ok(state))
        }
    }

    #[verifier::prophetic]
    pub(crate) open spec fn stopped<T, S, E, F: FnMut(S, usize, &Source<T>) -> Result<S, E>>(
        pieces: Seq<Piece<T>>, i: int, initial: S, emit: F, error: E,
    ) -> bool {
        let p = pieces[i];
        exists|prior: S| done(pieces, i, initial, emit, prior) &&
            #[trigger] emit.ensures((prior, p.first, &p.source), Err(error))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|s: S, i: int| 0 <= i < pieces.len() ==>
        #[trigger] emit.requires((s, pieces@[i].first, &pieces@[i].source)),
    ensures match ret {
        Ok(state) => done(pieces@, pieces.len() as int, initial, emit, state),
        Err(e) => exists|i: int| 0 <= i < pieces.len() && #[trigger] stopped(pieces@, i, initial, emit, e),
    },
))]
#[inline]
pub(crate) fn visit<T, S, E, F: FnMut(S, usize, &Source<T>) -> Result<S, E>>(
    pieces: &[Piece<T>],
    initial: S,
    emit: F,
) -> Result<S, E> {
    let mut step = emit;
    let mut state = initial;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= pieces.len(), step == emit,
            done(pieces@, i as int, initial, emit, state),
            forall|s: S, j: int| 0 <= j < pieces.len() ==>
                #[trigger] emit.requires((s, pieces@[j].first, &pieces@[j].source)),
        decreases pieces.len() - i,
    ))]
    while i < pieces.len() {
        let p = &pieces[i];
        state = match step(state, p.first, &p.source) {
            Ok(next) => next,
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(stopped(pieces@, i as int, initial, emit, e)); }
                return Err(e);
            }
        };
        i += 1;
    }
    Ok(state)
}
