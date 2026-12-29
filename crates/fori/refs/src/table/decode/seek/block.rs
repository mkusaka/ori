//! Checked transitions for a reftable lookup.
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == (prefix <= old(key)@.len() && prefix as int + suffix@.len() <= 65536),
        ret ==> final(key)@ == old(key)@.take(prefix as int) + suffix@,
        !ret ==> final(key)@ == old(key)@,
))]
#[inline]
pub(crate) fn rebuild(key: &mut Vec<u8>, prefix: usize, suffix: &[u8]) -> bool {
    if prefix > key.len() || prefix.saturating_add(suffix.len()) > 65536 {
        return false;
    }
    key.truncate(prefix);
    key.extend_from_slice(suffix);
    true
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> count > 0 && 3 * count as int <= len,
        ret is Some ==> (ret->Some_0) as int + 3 * count as int == len,
))]
#[inline]
pub(crate) fn records_end(len: usize, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    len.checked_sub(count.checked_mul(3)?)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires end <= body@.len(),
    ensures ({
        let p = offset as int - base as int;
        (ret is Some <==> 0 <= p < end && body@[p] == 0 &&
            match previous { None => p == 0, Some(old) => old < p }) &&
        (ret is Some ==> ret->Some_0 == p)
    }),
))]
#[inline]
pub(super) fn restart(body: &[u8], end: usize, previous: Option<usize>, base: usize, offset: usize) -> Option<usize> {
    let pos = offset.checked_sub(base)?;
    let ordered = match previous {
        None => pos == 0,
        Some(old) => old < pos,
    };
    (ordered && pos < end && body.get(pos) == Some(&0)).then_some(pos)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires child < *old(pos) ==> compare.requires(()),
    ensures
        ret is None <==> child >= *old(pos),
        ret is Some ==> exists|order: Ordering| #[trigger] compare.ensures((), order) &&
            ret->Some_0 == (order != Ordering::Less),
        *final(pos) == if ret == Some(true) { child } else { *old(pos) },
        ret == Some(true) ==> *final(pos) < *old(pos),
))]
#[inline]
pub(super) fn descend<F: FnOnce() -> Ordering>(pos: &mut u64, child: u64, compare: F) -> Option<bool> {
    if child >= *pos {
        return None;
    }
    let selected = !matches!(compare(), Ordering::Less);
    if selected {
        *pos = child;
    }
    Some(selected)
}

#[test]
fn rejected_key_does_not_change_the_previous_record() {
    let mut key = b"refs/heads/main".to_vec();
    assert!(!rebuild(&mut key, 16, b"x"));
    assert_eq!(key, b"refs/heads/main");
    assert!(rebuild(&mut key, 11, b"topic"));
    assert_eq!(key, b"refs/heads/topic");
    let limit = vec![1; 65536];
    assert!(!rebuild(&mut key, 1, &limit));
    assert_eq!(key, b"refs/heads/topic");
    assert!(rebuild(&mut key, 0, &limit));
    assert_eq!(key, limit);
}

#[test]
fn restart_offsets_exclude_the_trailer_and_header() {
    let body = [0, 8, 0, 0, 0, 28, 0, 0, 30];
    assert_eq!(records_end(body.len(), 0), None);
    assert_eq!(records_end(body.len(), 4), None);
    assert_eq!(records_end(usize::MAX, usize::MAX), None);
    assert_eq!(records_end(body.len(), 2), Some(3));
    assert_eq!(restart(&body, 3, None, 28, 27), None);
    assert_eq!(restart(&body, 3, None, 28, 30), None);
    assert_eq!(restart(&body, 3, None, 28, 28), Some(0));
    assert_eq!(restart(&body, 3, Some(0), 28, 29), None);
    assert_eq!(restart(&body, 3, Some(0), 28, 30), Some(2));
    assert_eq!(restart(&body, 3, Some(2), 28, 30), None);
    assert_eq!(restart(&body, 3, Some(2), 28, 31), None);
}

#[test]
fn a_bad_child_cannot_be_skipped_even_before_the_requested_key() {
    let mut pos = 128;
    for child in [128, 129] {
        assert_eq!(descend(&mut pos, child, || panic!("unexpected comparison")), None);
        assert_eq!(pos, 128);
    }
    assert_eq!(descend(&mut pos, 0, || Ordering::Less), Some(false));
    assert_eq!(pos, 128);
    assert_eq!(descend(&mut pos, 64, || Ordering::Equal), Some(true));
    assert_eq!(pos, 64);
    assert_eq!(descend(&mut pos, 0, || Ordering::Greater), Some(true));
    assert_eq!(pos, 0);
}
