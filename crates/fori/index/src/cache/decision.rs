//! A changed path invalidates its ancestors, not adjacent cached directories.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        forall|s: &[C]| s@ == old(children)@ ==> #[trigger] find.requires((s,)),
        forall|s: &[C], i: usize, tail: Option<P>| s@ == old(children)@ &&
            #[trigger] find.ensures((s,), Some((i, tail))) ==> i < s@.len(),
    ensures
        *final(valid) == None,
        exists|s: &[C], hit: Option<(usize, Option<P>)>| s@ == old(children)@ && #[trigger] find.ensures((s,), hit) &&
            match hit {
                None => ret is None && final(children)@ == old(children)@,
                Some((i, Some(path))) => ret == Some((i, path)) && final(children)@ == old(children)@,
                Some((i, None)) => ret is None && final(children)@ == old(children)@.remove(i as int),
            },
))]
#[inline]
pub(super) fn invalidate<V, C, P, F: FnOnce(&[C]) -> Option<(usize, Option<P>)>>(
    valid: &mut Option<V>,
    children: &mut Vec<C>,
    find: F,
) -> Option<(usize, P)> {
    *valid = None;
    let (i, rest) = find(children.as_slice())?;
    if let Some(path) = rest {
        return Some((i, path));
    }
    children.remove(i);
    None
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires ({
        let end = first as int + count as int;
        count > 0 && end <= total ==> (
            inside.requires(((end - 1) as usize,)) &&
            (end < total && inside.ensures(((end - 1) as usize,), Ok(true)) ==>
                inside.requires((end as usize,)))
        )
    }),
    ensures ({
        let end = first as int + count as int;
        if count == 0 || end > total {
            ret == Ok(false)
        } else {
            exists|last: Result<bool, E>| #[trigger] inside.ensures(((end - 1) as usize,), last) &&
                match last {
                    Err(e) => ret == Err(e),
                    Ok(false) => ret == Ok(false),
                    Ok(true) => end == total && ret == Ok(true) || end < total &&
                        exists|next: Result<bool, E>| #[trigger] inside.ensures((end as usize,), next) &&
                            ret == match next { Err(e) => Err(e), Ok(found) => Ok(!found) },
                }
        }
    }),
))]
#[inline]
pub(crate) fn covers<E, F: Fn(usize) -> Result<bool, E>>(
    first: usize,
    count: usize,
    total: usize,
    inside: F,
) -> Result<bool, E> {
    let Some(end) = first.checked_add(count) else { return Ok(false) };
    Ok(count > 0 && end <= total && inside(end - 1)? && (end == total || !inside(end)?))
}

#[test]
fn reuse_checks_only_the_required_directory_boundaries() {
    use std::cell::RefCell;
    for (first, count, total, expected, probes) in [
        (1, 0, 4, false, &[][..]),
        (usize::MAX, 2, usize::MAX, false, &[]),
        (1, 4, 4, false, &[]),
        (1, 1, 4, false, &[1, 2]),
        (1, 2, 4, true, &[2, 3]),
        (1, 2, 3, true, &[2]),
        (1, 3, 5, false, &[3]),
    ] {
        let seen = RefCell::new(Vec::new());
        let result = covers(first, count, total, |row| {
            seen.borrow_mut().push(row);
            Ok::<_, ()>(row < 3)
        });
        assert_eq!(result, Ok(expected));
        assert_eq!(seen.into_inner(), probes);
    }
    assert_eq!(covers(1, 2, 4, |_| Err("last")), Err("last"));
    assert_eq!(covers(1, 2, 4, |i| if i == 2 { Ok(true) } else { Err("next") }), Err("next"));
}
