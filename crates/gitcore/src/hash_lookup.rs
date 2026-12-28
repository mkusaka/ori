//! Binary search in sorted tables of object names. Ported from hash-lookup.c.

use crate::bswap::get_be32;
use crate::hash::{HashAlgo, ObjectId};
use crate::read_cache::order::name_stage_search;
use std::cmp::Ordering;

/// `oid_pos()`: looks for `oid` in a sorted table of `nr` elements, where
/// `access` returns the name at a position. `Err` is where to insert it.
pub fn oid_pos(oid: &ObjectId, nr: usize, access: impl Fn(usize) -> ObjectId) -> Result<usize, usize> {
    let take2 = |oid: &ObjectId, ofs: usize| usize::from(oid.raw()[ofs]) << 8 | usize::from(oid.raw()[ofs + 1]);
    let (mut lo, mut hi, mut mi) = (0, nr, 0);
    if nr == 0 {
        return Err(0);
    }
    if nr != 1 {
        let (first, last) = (access(0), access(nr - 1));
        for ofs in (0..oid.algo().rawsz() - 2).step_by(2) {
            let (lov, hiv, miv) = (take2(&first, ofs), take2(&last, ofs), take2(oid, ofs));
            if miv < lov {
                return Err(0);
            }
            if hiv < miv {
                return Err(nr);
            }
            if lov != hiv {
                // At this point miv could be equal to hiv (but the hash could
                // still be higher); the invariant of (mi < hi) should be kept.
                mi = (nr - 1) * (miv - lov) / (hiv - lov);
                break;
            }
        }
    }
    while lo < hi {
        match access(mi).cmp(oid) {
            Ordering::Equal => return Ok(mi),
            Ordering::Greater => hi = mi,
            Ordering::Less => lo = mi + 1,
        }
        mi = lo + (hi - lo) / 2;
    }
    Err(lo)
}

/// The number of objects by a fanout table, which has for each first byte how many names have it or a lower one. `Err` is the first
/// place with less than the one before.
pub fn objects_of_fanout(fanout: &[u8]) -> Result<u32, usize> {
    let mut nr = 0;
    for i in 0..256 {
        let n = get_be32(fanout, 4 * i);
        if n < nr {
            return Err(i);
        }
        nr = n;
    }
    Ok(nr)
}

/// `bsearch_hash()`: looks for `hash` in a table whose entries are `stride`
/// bytes apart and start with the name. `fanout` has 256 big-endian counts,
/// which must be monotonic and within the table. `Err` is where the name would be.
pub fn bsearch_hash(hash: &[u8], algo: HashAlgo, fanout: &[u8], table: &[u8], stride: usize) -> Result<u32, u32> {
    let first = usize::from(hash[0]);
    let hi = get_be32(fanout, 4 * first);
    let lo = if first == 0 { 0 } else { get_be32(fanout, 4 * (first - 1)) };
    let rawsz = algo.rawsz();
    let name = |i: usize| {
        let at = (lo as usize + i) * stride;
        (&table[at..at + rawsz], 0)
    };
    // The same search as in the index, where O02 of docs/verification.md is about it. There are no stages.
    match name_stage_search(hi.saturating_sub(lo) as usize, name, &hash[..rawsz], 0) {
        Ok(i) => Ok(lo + i as u32),
        Err(i) => Err(lo + i as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_names_and_gaps() {
        let oid = |n: u32| {
            let mut raw = [0; 20];
            raw[1..5].copy_from_slice(&n.to_be_bytes());
            ObjectId::from_raw(&raw, HashAlgo::Sha1)
        };
        for nr in [0usize, 1, 2, 3, 50] {
            let table: Vec<ObjectId> = (0..nr as u32).map(|n| oid(n * 0x2_0001 + 1)).collect();
            let raw: Vec<u8> = table.iter().flat_map(|o| o.raw().to_vec()).collect();
            let fanout = (nr as u32).to_be_bytes().repeat(256);
            for n in 0..table.len() * 2 + 2 {
                let want = if n % 2 == 1 { oid((n as u32 / 2) * 0x2_0001 + 1) } else { oid((n as u32 / 2) * 0x2_0001) };
                let expect = table.binary_search(&want);
                assert_eq!(oid_pos(&want, nr, |i| table[i]), expect);
                let got = bsearch_hash(want.raw(), HashAlgo::Sha1, &fanout, &raw, 20);
                assert_eq!(got, expect.map(|i| i as u32).map_err(|i| i as u32));
            }
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    const RAW: usize = 20;

    #[kani::proof]
    #[kani::unwind(258)]
    fn i02_fanout() {
        let fanout: [u8; 1024] = kani::any();
        let got = objects_of_fanout(&fanout);
        if let Ok(nr) = got {
            // Each value against the next one: with that all of them are at most the last.
            let i: usize = kani::any_where(|&i| i < 255);
            assert!(get_be32(&fanout, 4 * i) <= get_be32(&fanout, 4 * i + 4), "it does not decrease");
            assert!(nr == get_be32(&fanout, 4 * 255), "the last one");
        } else if let Err(i) = got {
            assert!(0 < i && i < 256 && get_be32(&fanout, 4 * i) < get_be32(&fanout, 4 * i - 4), "where it decreases");
        }
        kani::cover!(got.is_ok_and(|nr| nr > 1), "accepted");
        kani::cover!(got.is_err(), "refused");
        kani::cover!(true, "the end is reached");
    }

    /// Any table of `N` names that are `STRIDE` bytes apart and increase, and any range in it for the first byte of the name. That byte
    /// only chooses the place in the fanout, and has a run of its own, so that the solver knows the place.
    fn search<const N: usize, const STRIDE: usize, const SIZE: usize>(first: u8) {
        let table: [u8; SIZE] = kani::any();
        let name = |i: usize| table[i * STRIDE..].first_chunk::<RAW>().unwrap();
        let mut i = 1;
        while i < N {
            kani::assume(name(i - 1) < name(i));
            i += 1;
        }
        let mut hash: [u8; RAW] = kani::any();
        hash[0] = first;
        let (lo, hi): (u32, u32) = (if first == 0 { 0 } else { kani::any() }, kani::any());
        kani::assume(lo <= hi && hi as usize <= N);
        let mut fanout = [0; 1024];
        let at = 4 * usize::from(first);
        if first > 0 {
            fanout[at - 4..at].copy_from_slice(&lo.to_be_bytes());
        }
        fanout[at..at + 4].copy_from_slice(&hi.to_be_bytes());
        let got = bsearch_hash(&hash, HashAlgo::Sha1, &fanout, &table, STRIDE);
        match got {
            Ok(pos) => assert!(lo <= pos && pos < hi && *name(pos as usize) == hash, "the name is there"),
            Err(pos) => {
                assert!(lo <= pos && pos <= hi, "a position in the range");
                let i: u32 = kani::any();
                assert!(!(lo <= i && i < hi) || *name(i as usize) != hash, "the name is not in the range");
            }
        }
        kani::cover!(got == Ok(N as u32 - 1), "the last one");
        kani::cover!(got.is_err() && lo < hi, "not found");
    }

    #[kani::proof]
    #[kani::unwind(22)]
    fn i02_search_in_names() {
        search::<2, 20, 40>(255);
        kani::cover!(true, "the end is reached");
    }

    #[kani::proof]
    #[kani::unwind(22)]
    fn i02_search_in_names_from_the_first() {
        search::<2, 20, 40>(0);
        kani::cover!(true, "the end is reached");
    }

    /// As in version 1 of a pack index, whose names are behind the offsets.
    #[kani::proof]
    #[kani::unwind(22)]
    fn i02_search_in_names_with_offsets() {
        search::<2, 24, 48>(1);
        kani::cover!(true, "the end is reached");
    }
}
