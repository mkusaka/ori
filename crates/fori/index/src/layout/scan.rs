//! Row admission and predecessor handoff during sequential index decoding.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires available <= u32::MAX, 42 + width <= usize::MAX,
    ensures ret is Some <==> count * (42 + width) <= available,
        ret is Some ==> ret->Some_0 == count,
))]
#[inline]
pub(super) fn admit(available: usize, width: usize, count: usize) -> Option<u32> {
    let minimum = 42 + width;
    #[cfg(verus_only)]
    proof! {
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(available as int, minimum as int);
        assert(count <= available / minimum <==> count * minimum <= available) by (nonlinear_arith)
            requires minimum > 0, available == minimum * (available / minimum) + available % minimum,
                0 <= available % minimum < minimum;
    }
    (count <= available / minimum).then_some(count as u32)
}

#[cfg(verus_only)]
verus! {
    // The cursor may own the name arena. Only the proof needs its old value.
    fn snapshot<S>(s: &S) -> (ret: Ghost<S>)
        ensures ret@ == *s,
    {
        Ghost(*s)
    }

    pub(super) open spec fn last<T>(rows: Seq<T>) -> Option<T> {
        if rows.len() == 0 { None } else { Some(rows.last()) }
    }

    #[verifier::prophetic]
    #[verifier::opaque]
    pub(super) open spec fn permits<T, S, E, F: FnMut(u32, Option<T>, &mut S) -> Result<T, E>>(
        read: F, rows: Seq<T>, before: S, after: S, result: Result<T, E>) -> bool {
        exists|s: &mut S| *s == before && *final(s) == after &&
            #[trigger] read.ensures((rows.len() as u32, last(rows), s), result)
    }

    #[verifier::prophetic]
    pub(super) open spec fn chain<T, S, E, F: FnMut(u32, Option<T>, &mut S) -> Result<T, E>>(
        read: F, rows: Seq<T>, initial: S, current: S) -> bool
        decreases rows.len(),
    {
        if rows.len() == 0 { current == initial } else {
            let prefix = rows.drop_last();
            exists|prior: S| chain(read, prefix, initial, prior) &&
                #[trigger] permits(read, prefix, prior, current, Ok(rows.last()))
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires old(rows)@.len() == 0,
        forall|i: u32, p: Option<T>, s: &mut S| i < count ==> #[trigger] read.requires((i, p, s)),
    ensures final(rows)@.len() <= count,
        ret is Ok <==> final(rows)@.len() == count,
        ret is Ok ==> chain(read, final(rows)@, *old(cursor), *final(cursor)),
        ret is Err ==> exists|prior: S| chain(read, final(rows)@, *old(cursor), prior) &&
            #[trigger] permits(read, final(rows)@, prior, *final(cursor), Err(ret->Err_0)),
))]
#[inline(always)]
pub(super) fn collect<T: Copy, S: Clone, E>(
    count: u32,
    rows: &mut Vec<T>,
    cursor: &mut S,
    read: impl FnMut(u32, Option<T>, &mut S) -> Result<T, E>,
) -> Result<(), E> {
    let mut next = read;
    let mut previous = None;
    let mut i = 0u32;
    #[cfg_attr(verus_only, verus_spec(
        invariant rows@.len() == i <= count, previous == last(rows@), next == read,
            chain(read, rows@, *old(cursor), *cursor),
            forall|j: u32, p: Option<T>, s: &mut S| j < count ==> #[trigger] read.requires((j, p, s)),
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_only)]
        let prior = snapshot(cursor);
        let result = next(i, previous, cursor);
        #[cfg(verus_only)]
        proof! {
            assert(permits(read, rows@, prior@, *cursor, result)) by { reveal(permits); }
        }
        let row = result?;
        #[cfg(verus_only)]
        proof! {
            reveal_with_fuel(chain, 2);
            assert(chain(read, rows@, *old(cursor), prior@));
            assert(rows@.push(row).drop_last() =~= rows@);
            assert(rows@.push(row).last() == row);
            assert(permits(read, rows@, prior@, *cursor, Ok(row)));
            assert(exists|s: S| chain(read, rows@, *old(cursor), s) &&
                #[trigger] permits(read, rows@, s, *cursor, Ok(row)));
            assert(chain(read, rows@.push(row), *old(cursor), *cursor));
        }
        rows.push(row);
        previous = Some(row);
        i += 1;
    }
    Ok(())
}
