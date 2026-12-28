//! The records of a `packed-refs` file: their order, where they start, and the search. compat/verify/packed_refs.rs proves what the
//! attributes for Verus say, which other compilers do not see.
//!
//! A record is the line of a reference, and one with its peeled value, which starts with '^'.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{
        after, before, boundary, line_at, name_of, record_order, slices::slice_order, sorted, starts, starts_behind,
    },
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use {crate::line_laws, crate::search_laws}; }

/// The byte at `i`; what is behind the end counts as the end of a line.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == if i < buf.len() { buf@[i as int] } else { b'\n' },
))]
fn byte_at(buf: &[u8], i: usize) -> u8 {
    if i < buf.len() { buf[i] } else { b'\n' }
}

/// Compares the name at the start of `r1`, which ends with a newline.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == slice_order(line_at(r1@, 0), line_at(r2@, 0)),
))]
pub fn cmp_packed_refname(r1: &[u8], r2: &[u8]) -> Ordering {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= r1.len(),
            i <= r2.len(),
            slice_order(line_at(r1@, 0), line_at(r2@, 0)) == slice_order(line_at(r1@, i as int), line_at(r2@, i as int)),
        decreases r1.len() - i,
    ))]
    loop {
        let (c1, c2) = (byte_at(r1, i), byte_at(r2, i));
        if c1 == b'\n' {
            return if c2 == b'\n' { Ordering::Equal } else { Ordering::Less };
        }
        if c1 != c2 {
            return if c2 == b'\n' || c1 > c2 { Ordering::Greater } else { Ordering::Less };
        }
        i += 1;
    }
}

/// Compares the record at `rec` to `refname`. With `start`, a record for
/// which `refname` is a proper prefix is greater, otherwise less.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires rec < buf.len(), buf.len() + hexsz < usize::MAX,
    ensures ret == record_order(name_of(buf@, hexsz as int, rec as int), refname@, start),
))]
fn cmp_record_to_refname(buf: &[u8], hexsz: usize, rec: usize, refname: &[u8], start: bool) -> Ordering {
    let name = rec + hexsz + 1;
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            name == rec + hexsz + 1,
            rec < buf.len(),
            buf.len() + hexsz < usize::MAX,
            i <= refname.len(),
            i == 0 || name + i <= buf.len(),
            record_order(line_at(buf@, name as int), refname@, start)
                == record_order(line_at(buf@, name + i), refname@.skip(i as int), start),
        decreases refname.len() - i,
    ))]
    loop {
        let c1 = byte_at(buf, name + i);
        if c1 == b'\n' {
            return if i < refname.len() { Ordering::Less } else { Ordering::Equal };
        }
        if i == refname.len() {
            return if start { Ordering::Greater } else { Ordering::Less };
        }
        if c1 != refname[i] {
            return if c1 < refname[i] { Ordering::Less } else { Ordering::Greater };
        }
        i += 1;
    }
}

/// The start of the record that contains offset `p`, or `start` if no other
/// one is found.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= p < buf.len(),
    ensures
        start <= ret <= p,
        ret == start || starts_behind(buf@, ret as int),
        forall|q: int| ret < q <= p ==> !#[trigger] starts_behind(buf@, q),
))]
pub fn find_start_of_record(buf: &[u8], start: usize, p: usize) -> usize {
    let mut first = p;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            start <= first <= p < buf.len(),
            forall|q: int| first < q <= p ==> !#[trigger] starts_behind(buf@, q),
        decreases first,
    ))]
    while first > start && (buf[first - 1] != b'\n' || buf[first] == b'^') {
        first -= 1;
    }
    first
}

/// The start of the record following the one that contains `p`, or `end`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires p < end <= buf.len(),
    ensures
        p < ret <= end,
        ret == end || starts_behind(buf@, ret as int),
        forall|q: int| p < q < ret ==> !#[trigger] starts_behind(buf@, q),
))]
pub fn find_end_of_record(buf: &[u8], p: usize, end: usize) -> usize {
    let mut next = p + 1;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            p < next <= end <= buf.len(),
            forall|q: int| p < q < next ==> !#[trigger] starts_behind(buf@, q),
        decreases end - next,
    ))]
    while next < end && (buf[next - 1] != b'\n' || buf[next] == b'^') {
        next += 1;
    }
    next
}

/// A binary search over the records from `begin` on, whose names stand behind `hexsz + 1` bytes. The error is where `refname` would be
/// inserted. See [`cmp_record_to_refname`] for `start`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        begin <= buf.len(),
        buf.len() + hexsz < usize::MAX,
        sorted(buf@, begin as int, hexsz as int),
    ensures
        match ret {
            Ok(rec) => starts(buf@, begin as int, rec as int) && name_of(buf@, hexsz as int, rec as int) == refname@,
            Err(pos) => boundary(buf@, begin as int, pos as int)
                && before(buf@, begin as int, hexsz as int, pos as int, refname@, start)
                && after(buf@, begin as int, hexsz as int, pos as int, refname@, start),
        },
))]
pub fn find_location(buf: &[u8], begin: usize, hexsz: usize, refname: &[u8], start: bool) -> Result<usize, usize> {
    // All records before `lo` come before `refname`, those from `hi` on
    // come after it. Both are at the start of a record.
    let mut lo = begin;
    let mut hi = buf.len();
    #[cfg_attr(verus_only, verus_spec(
        invariant
            begin <= lo <= hi <= buf.len(),
            buf.len() + hexsz < usize::MAX,
            sorted(buf@, begin as int, hexsz as int),
            boundary(buf@, begin as int, lo as int),
            boundary(buf@, begin as int, hi as int),
            before(buf@, begin as int, hexsz as int, lo as int, refname@, start),
            after(buf@, begin as int, hexsz as int, hi as int, refname@, start),
        decreases hi - lo,
    ))]
    while lo != hi {
        let mid = lo + (hi - lo) / 2;
        let rec = find_start_of_record(buf, lo, mid);
        match cmp_record_to_refname(buf, hexsz, rec, refname, start) {
            Ordering::Less => lo = find_end_of_record(buf, mid, hi),
            Ordering::Greater => hi = rec,
            Ordering::Equal => return Ok(rec),
        }
    }
    Err(lo)
}
