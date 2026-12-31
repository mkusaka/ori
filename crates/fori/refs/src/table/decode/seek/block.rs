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

#[cfg(verus_only)]
verus! {
    pub(crate) open spec fn count(s: Seq<u8>) -> int {
        256 * s[s.len()-2] + s[s.len()-1]
    }

    pub(crate) open spec fn word(s: Seq<u8>) -> int {
        65536 * s[0] + 256 * s[1] + s[2]
    }

    pub(crate) open spec fn framed(s: Seq<u8>) -> bool {
        s.len() >= 2 && count(s) > 0 && 3 * count(s) + 2 <= s.len()
    }

    pub(crate) open spec fn valid(records: Seq<u8>, offsets: Seq<u8>, base: usize, prev: Option<usize>) -> bool
        decreases offsets.len(),
    {
        if offsets.len() == 0 { true } else {
            let p = word(offsets) - base;
            &&& offsets.len() >= 3
            &&& 0 <= p < records.len() && records[p] == 0
            &&& match prev { None => p == 0, Some(last) => last < p }
            &&& valid(records, offsets.skip(3), base, Some(p as usize))
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> framed(payload@),
        ret is Some ==> {
            let (records, offsets) = ret->Some_0;
            &&& offsets@.len() == 3 * count(payload@)
            &&& records@.len() + offsets@.len() + 2 == payload@.len()
            &&& records@ == payload@.take(records@.len() as int)
            &&& offsets@ == payload@.subrange(records@.len() as int, payload@.len()-2)
        },
))]
#[inline]
pub(crate) fn frame(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    let (body, tail) = payload.split_at_checked(payload.len().checked_sub(2)?)?;
    let n = (tail[0] as usize) * 256 + tail[1] as usize;
    body.split_at_checked(records_end(body.len(), n)?)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> offsets@.len() >= 3,
        ret is Some ==> (ret->Some_0).0 == word(offsets@) && (ret->Some_0).1@ == offsets@.skip(3),
))]
#[inline]
pub(crate) fn take(offsets: &[u8]) -> Option<(usize, &[u8])> {
    let (s, rest) = offsets.split_at_checked(3)?;
    Some(((s[0] as usize) * 65536 + (s[1] as usize) * 256 + s[2] as usize, rest))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> valid(records@, offsets@, base, None),
))]
#[inline]
pub(super) fn validate(records: &[u8], offsets: &[u8], base: usize) -> Option<()> {
    let mut prev = None;
    let mut remaining = offsets;
    #[cfg_attr(verus_only, verus_spec(
        invariant valid(records@, offsets@, base, None) == valid(records@, remaining@, base, prev),
        decreases remaining@.len(),
    ))]
    while !remaining.is_empty() {
        let (offset, rest) = take(remaining)?;
        prev = Some(restart(records, records.len(), prev, base, offset)?);
        remaining = rest;
    }
    Some(())
}

// Full decoding consumes a restart only at an actual record boundary.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures if next != Some(offset) { ret == Some((next, tail)) }
        else if prefix != 0 { ret is None }
        else if tail@.len() == 0 { ret == Some((None, tail)) }
        else { (ret is Some <==> tail@.len() >= 3) &&
            (ret is Some ==> (ret->Some_0).0 == Some(word(tail@) as usize) && (ret->Some_0).1@ == tail@.skip(3)) },
))]
#[inline]
pub(crate) fn advance(
    next: Option<usize>,
    tail: &[u8],
    offset: usize,
    prefix: usize,
) -> Option<(Option<usize>, &[u8])> {
    if next != Some(offset) {
        return Some((next, tail));
    }
    if prefix != 0 {
        return None;
    }
    if tail.is_empty() {
        return Some((None, tail));
    }
    let (value, rest) = take(tail)?;
    Some((Some(value), rest))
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
fn full_scan_requires_a_record_start_even_when_the_restart_byte_is_zero() {
    // Two deletion records: prefix, suffix length and tag, key, update delta.
    let mut payload = [0, 8, b'a', 0, 0, 8, b'b', 0, 0, 0, 28, 0, 0, 32, 0, 2];
    for (offset, loaded, aligned) in [(32, true, true), (31, true, false), (28, false, false), (36, false, false)] {
        payload[13] = offset;
        let Some((records, offsets)) = frame(&payload) else { panic!("missing trailer") };
        assert_eq!(records.len(), 8);
        assert_eq!(validate(records, offsets, 28).is_some(), loaded);
        let Some((first, tail)) = take(offsets) else { panic!("missing first offset") };
        let Some((next, tail)) = advance(Some(first), tail, 28, 0) else { panic!("invalid first restart") };
        assert_eq!(next, Some(offset as usize));
        let Some((pending, _)) = advance(next, tail, 32, 0) else { panic!("invalid second record") };
        assert_eq!(pending.is_none(), aligned);
        if aligned {
            assert!(advance(next, tail, 32, 1).is_none());
        }
    }
    assert_eq!(take(&[1, 2, 3, 4]), Some((0x010203, &[4][..])));
    assert!(frame(&payload[..1]).is_none());
    payload[14] = 1;
    assert!(frame(&payload).is_none());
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
