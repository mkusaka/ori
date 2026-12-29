use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
// A cut is the first row not less than the key, or the end of the bucket.
#[verifier::prophetic]
pub(super) open spec fn partition<E, F: FnMut(usize) -> Result<Ordering, E>>(
    compare: F, start: usize, end: usize, cut: usize, hit: bool,
) -> bool {
    &&& start <= cut <= end
    &&& hit ==> cut < end
    &&& forall|i: usize, o: Ordering| start <= i < end && #[trigger] compare.ensures((i,), Ok(o)) ==>
        ((o == Ordering::Less <==> i < cut) && (i == cut ==> (o == Ordering::Equal <==> hit)))
}

// Endpoint answers must be permitted by the callback even without a sorted bucket.
#[verifier::prophetic]
pub(super) open spec fn boundary<E, F: FnMut(usize) -> Result<Ordering, E>>(
    compare: F, start: usize, end: usize, lo: usize, hi: usize, matched: bool,
) -> bool {
    &&& start <= lo <= hi <= end
    &&& lo > start ==> compare.ensures(((lo - 1) as usize,), Ok(Ordering::Less))
    &&& hi == end ==> !matched
    &&& hi < end ==> compare.ensures((hi,), Ok(if matched { Ordering::Equal } else { Ordering::Greater }))
}

#[verifier::prophetic]
pub(super) open spec fn failure<E, F: FnMut(usize) -> Result<Ordering, E>>(
    compare: F, start: usize, end: usize, error: E,
) -> bool {
    exists|i: usize| start <= i < end && #[trigger] compare.ensures((i,), Err(error))
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        start <= end,
        forall|i: usize| start <= i < end ==> #[trigger] compare.requires((i,)),
    ensures
        ret is Ok ==> boundary(compare, start, end, (ret->Ok_0).0, (ret->Ok_0).0, (ret->Ok_0).1),
        ret is Err ==> failure(compare, start, end, ret->Err_0),
        forall|cut: usize, hit: bool| ret is Ok && #[trigger] partition(compare, start, end, cut, hit)
            ==> ret == Ok((cut, hit)),
))]
#[inline]
pub(super) fn lower_bound<E, F: FnMut(usize) -> Result<Ordering, E>>(
    start: usize,
    end: usize,
    compare: F,
) -> Result<(usize, bool), E> {
    let mut probe = compare;
    let mut lo = start;
    let mut hi = end;
    // Remember the comparison that established hi instead of fetching that ID twice.
    let mut matched = false;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            boundary(compare, start, end, lo, hi, matched),
            probe == compare,
            forall|i: usize| start <= i < end ==> #[trigger] compare.requires((i,)),
        decreases hi - lo,
    ))]
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let order = probe(mid)?;
        if matches!(order, Ordering::Less) {
            lo = mid + 1;
        } else {
            hi = mid;
            matched = matches!(order, Ordering::Equal);
        }
    }
    Ok((hi, matched))
}

#[test]
fn a_read_error_after_a_match_is_not_a_hit() {
    let mut probes = Vec::new();
    let result = lower_bound(10, 14, |row| {
        probes.push(row);
        match row {
            12 => Ok(Ordering::Equal),
            11 => Err("unreadable predecessor"),
            _ => panic!("unexpected probe"),
        }
    });
    assert_eq!(result, Err("unreadable predecessor"));
    assert_eq!(probes, [12, 11]);
}

#[test]
fn last_bucket_can_end_at_the_machine_limit() {
    let end = usize::MAX;
    for first in end - 4..=end {
        let result = lower_bound(end - 4, end, |row| Ok::<_, ()>(row.cmp(&first)));
        assert_eq!(result, Ok((first, first != end)));
    }
    assert_eq!(lower_bound(end, end, |_| -> Result<_, ()> { unreachable!() }), Ok((end, false)));
}
