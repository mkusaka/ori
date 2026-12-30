//! Split raw copies at old v4 boundaries and relocate their entry offsets.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (start <= cursor)))]
#[inline]
pub(crate) fn before(start: usize, cursor: usize) -> bool {
    start <= cursor
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires i <= starts@.len(),
    ensures ret.1 == (i > 0 && starts@[i-1] == cursor),
        ret.0 == if i < starts@.len() && starts@[i as int] < end { starts@[i as int] } else { end },
))]
#[inline]
pub(crate) fn clip(starts: &[usize], i: usize, cursor: usize, end: usize) -> (usize, bool) {
    let restart = i > 0 && starts.get(i - 1) == Some(&cursor);
    let end = match starts.get(i) {
        Some(&next) => end.min(next),
        None => end,
    };
    (end, restart)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> from <= offset && base + offset <= u32::MAX + from,
        ret is Some ==> ret->Some_0 + from == base + offset,
))]
#[inline]
fn shift(offset: u32, from: usize, base: usize) -> Option<u32> {
    let rel = offset.checked_sub(u32::try_from(from).ok()?)?;
    u32::try_from(base).ok()?.checked_add(rel)
}

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(crate) open spec fn shifted<T, F: Fn(&T) -> u32>(row: T, offset: F, from: usize,
        base: usize, value: u32) -> bool {
        exists|v: u32| #[trigger] offset.ensures((&row,), v) && from <= v && value + from == base + v
    }

    #[verifier::prophetic]
    pub(crate) open spec fn copied<T, F: Fn(&T) -> u32>(rows: Seq<T>, offset: F, from: usize,
        base: usize, before: Seq<u32>, after: Seq<u32>, n: int) -> bool {
        &&& after.len() == before.len() + n
        &&& after.take(before.len() as int) == before
        &&& forall|j: int| 0 <= j < n ==>
            shifted(rows[j], offset, from, base, #[trigger] after[before.len() + j])
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|row: &T| #[trigger] offset.requires((row,)),
    ensures ({
        let n = final(out)@.len() - old(out)@.len();
        &&& 0 <= n <= rows@.len()
        &&& copied(rows@, offset, from, base, old(out)@, final(out)@, n)
        &&& ret is Some <==> n == rows@.len()
        &&& ret is None ==> exists|old: u32| #[trigger] offset.ensures((&rows@[n],), old) &&
            (old < from || base + old > u32::MAX + from)
    }),
))]
#[inline]
pub(crate) fn relocate<T>(
    rows: &[T],
    offset: impl Fn(&T) -> u32,
    from: usize,
    base: usize,
    out: &mut Vec<u32>,
) -> Option<()> {
    let mut i = 0;
    #[cfg(verus_only)]
    proof! { assert(out@.take(out@.len() as int) =~= out@); }
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= rows@.len(),
            forall|row: &T| #[trigger] offset.requires((row,)),
            copied(rows@, offset, from, base, old(out)@, out@, i as int),
        decreases rows@.len() - i,
    ))]
    while i < rows.len() {
        let original = offset(&rows[i]);
        let value = shift(original, from, base)?;
        #[cfg(verus_only)]
        proof! {
            let after = out@.push(value);
            let start = old(out)@.len();
            assert(after.take(start as int) =~= old(out)@);
            assert forall|j: int| 0 <= j < i + 1 implies
                shifted(rows@[j], offset, from, base, #[trigger] after[start + j]) by {
                if j == i {
                    assert(offset.ensures((&rows@[j],), original));
                } else {
                    assert(after[start + j] == out@[start + j]);
                }
            }
            assert(copied(rows@, offset, from, base, old(out)@, after, i + 1));
        }
        out.push(value);
        i += 1;
    }
    Some(())
}
