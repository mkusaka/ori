//! Only named additions participate in the v4 predecessor chain.
use super::{record::Row, tally};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct State<'a> {
    pub(super) previous: &'a [u8],
    pub(super) count: u32,
    pub(super) added: u32,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret.previous@.len() == 0, ret.count == 0, ret.added == 0,
))]
pub(super) fn start<'a>() -> State<'a> {
    State { previous: b"", count: 0, added: 0 }
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn written<'a, T, E, F: FnOnce(bool, T, &'a [u8], &'a [u8]) -> Result<(), E>>(
        s: State<'a>, write: F, named: bool, entry: T, path: &'a [u8], previous: &'a [u8],
        result: Result<Option<State<'a>>, E>) -> bool {
        match result {
            Err(e) => write.ensures((named, entry, path, previous), Err(e)),
            Ok(next) => {
                &&& write.ensures((named, entry, path, previous), Ok(()))
                &&& (next is Some <==> s.count < u32::MAX && (!named || s.added < u32::MAX))
                &&& next is Some ==> ({
                    let t = next->Some_0;
                    &&& t.count == s.count + 1
                    &&& t.added == s.added + if named { 1int } else { 0int }
                    &&& t.previous == if named { path } else { s.previous }
                })
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires match row {
        Row::Skip => true,
        Row::Add(e) => name.requires((e,)) && forall|p: &'a [u8]| name.ensures((e,), p) ==>
            #[trigger] write.requires((true, e, p, s.previous)),
        Row::Replace(e) => forall|p: &'a [u8]| p@.len() == 0 ==> #[trigger] write.requires((false, e, p, p)),
    },
    ensures match row {
        Row::Skip => ret == Ok(Some(s)),
        Row::Add(e) => exists|p: &'a [u8]| #[trigger] name.ensures((e,), p) &&
            written(s, write, true, e, p, s.previous, ret),
        Row::Replace(e) => exists|p: &'a [u8], outcome: Result<(), E>| p@.len() == 0 &&
            #[trigger] write.ensures((false, e, p, p), outcome) && written(s, write, false, e, p, p, ret),
    },
))]
#[inline(always)]
pub(super) fn push<'a, T: Copy, E>(
    s: State<'a>,
    row: Row<T>,
    name: impl FnOnce(T) -> &'a [u8],
    write: impl FnOnce(bool, T, &'a [u8], &'a [u8]) -> Result<(), E>,
) -> Result<Option<State<'a>>, E> {
    let (named, previous) = match row {
        Row::Skip => return Ok(Some(s)),
        Row::Add(entry) => {
            let path = name(entry);
            write(true, entry, path, s.previous)?;
            (true, path)
        }
        Row::Replace(entry) => {
            let empty: &[u8] = b"";
            write(false, entry, empty, empty)?;
            (false, s.previous)
        }
    };
    let Some((count, added)) = tally::increment(s.count, s.added, named) else { return Ok(None) };
    Ok(Some(State { previous, count, added }))
}
