//! Keep the first unconsumed named addition across surviving base rows.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Pending<T> {
    pub(super) pos: usize,
    pub(super) row: Option<T>,
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn ready<T, E, R: Fn(usize) -> Result<T, E>>(
        p: Pending<T>, len: usize, read: R,
    ) -> bool {
        match p.row {
            None => p.pos == len,
            Some(row) => p.pos < len && read.ensures((p.pos,), Ok(row)),
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn sent<T, S, E, R: Fn(usize) -> Result<T, E>, B: Fn(T) -> Result<bool, E>,
        F: FnMut(S, T) -> Result<S, E>>(
        start: usize, end: usize, read: R, before: B, emit: F, initial: S, state: S,
    ) -> bool
        decreases end,
    {
        if end <= start { end == start && initial == state } else {
            let i = (end - 1) as usize;
            exists|prior: S, row: T| sent(start, i, read, before, emit, initial, prior) &&
                read.ensures((i,), Ok(row)) && before.ensures((row,), Ok(true)) &&
                #[trigger] emit.ensures((prior, row), Ok(state))
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn failed<T, S, E, R: Fn(usize) -> Result<T, E>, B: Fn(T) -> Result<bool, E>,
        F: FnMut(S, T) -> Result<S, E>>(
        start: usize, i: usize, read: R, before: B, emit: F, initial: S, error: E,
    ) -> bool {
        exists|prior: S| #[trigger] sent(start, i, read, before, emit, initial, prior) && (
            (start < i && read.ensures((i,), Err(error))) || exists|row: T|
                #[trigger] read.ensures((i,), Ok(row)) && (before.ensures((row,), Err(error)) ||
                    (before.ensures((row,), Ok(true)) && emit.ensures((prior, row), Err(error)))))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires pos <= len, pos < len ==> read.requires((pos,)),
    ensures ret is Ok ==> (ret->Ok_0).pos == pos && ready(ret->Ok_0, len, read),
        ret is Err ==> pos < len && read.ensures((pos,), Err(ret->Err_0)),
))]
#[inline]
pub(super) fn load<T, E>(pos: usize, len: usize, read: impl Fn(usize) -> Result<T, E>) -> Result<Pending<T>, E> {
    let row = if pos == len { None } else { Some(read(pos)?) };
    Ok(Pending { pos, row })
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires ready(*old(p), len, read),
        forall|i: usize| old(p).pos < i < len ==> #[trigger] read.requires((i,)),
        forall|row: T| #[trigger] before.requires((row,)),
        forall|s: S, row: T| #[trigger] emit.requires((s, row)),
    ensures ret is Ok ==> ({
            let next = *final(p);
            &&& old(p).pos <= next.pos <= len && ready(next, len, read)
            &&& sent(old(p).pos, next.pos, read, before, emit, initial, ret->Ok_0)
            &&& next.row is Some ==> before.ensures((next.row->Some_0,), Ok(false))
        }),
        ret is Err ==> exists|i: usize, e: E| old(p).pos <= i < len && e == ret->Err_0 &&
            #[trigger] failed(old(p).pos, i, read, before, emit, initial, e),
))]
#[inline]
pub(super) fn drain<T: Copy, S, E>(
    p: &mut Pending<T>,
    len: usize,
    initial: S,
    read: impl Fn(usize) -> Result<T, E>,
    before: impl Fn(T) -> Result<bool, E>,
    emit: impl FnMut(S, T) -> Result<S, E>,
) -> Result<S, E> {
    #[cfg(verus_only)]
    let first = p.pos;
    let mut state = initial;
    let mut push = emit;
    #[cfg_attr(verus_only, verus_spec(
        invariant first == old(p).pos, first <= p.pos <= len, ready(*p, len, read), push == emit,
            sent(first, p.pos, read, before, emit, initial, state),
            forall|i: usize| first < i < len ==> #[trigger] read.requires((i,)),
            forall|row: T| #[trigger] before.requires((row,)),
            forall|s: S, row: T| #[trigger] emit.requires((s, row)),
        decreases len - p.pos,
    ))]
    loop {
        let Some(row) = p.row else { return Ok(state) };
        match before(row) {
            Ok(false) => return Ok(state),
            Ok(true) => {}
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failed(first, p.pos, read, before, emit, initial, e)); }
                return Err(e);
            }
        }
        state = match push(state, row) {
            Ok(next) => {
                #[cfg(verus_only)]
                proof! {
                    assert(emit.ensures((state, row), Ok(next)));
                    assert(sent(first, (p.pos+1) as usize, read, before, emit, initial, next));
                }
                next
            }
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failed(first, p.pos, read, before, emit, initial, e)); }
                return Err(e);
            }
        };
        p.pos += 1;
        if p.pos == len {
            p.row = None;
            return Ok(state);
        }
        p.row = match read(p.pos) {
            Ok(next) => Some(next),
            Err(e) => {
                #[cfg(verus_only)]
                proof! { assert(failed(first, p.pos, read, before, emit, initial, e)); }
                return Err(e);
            }
        };
    }
}
