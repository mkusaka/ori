//! Binary search in sorted tables of object names. Ported from hash-lookup.c.

use crate::bswap::get_be32;
use crate::hash::{HashAlgo, ObjectId};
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

/// `bsearch_hash()`: looks for `hash` in a table whose entries are `stride`
/// bytes apart and start with the name. `fanout` has 256 big-endian counts,
/// which must be monotonic and within the table. `Err` is where the name would be.
pub fn bsearch_hash(hash: &[u8], algo: HashAlgo, fanout: &[u8], table: &[u8], stride: usize) -> Result<u32, u32> {
    let first = usize::from(hash[0]);
    let mut hi = get_be32(fanout, 4 * first);
    let mut lo = if first == 0 { 0 } else { get_be32(fanout, 4 * (first - 1)) };
    let rawsz = algo.rawsz();
    while lo < hi {
        let mi = lo + (hi - lo) / 2;
        let at = mi as usize * stride;
        match table[at..at + rawsz].cmp(&hash[..rawsz]) {
            Ordering::Equal => return Ok(mi),
            Ordering::Greater => hi = mi,
            Ordering::Less => lo = mi + 1,
        }
    }
    Err(lo)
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
