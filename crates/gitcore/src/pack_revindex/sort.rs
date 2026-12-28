//! The sort of the reverse index. Ported from pack-revindex.c. compat/verify/revindex.rs proves what the attributes for Verus say, which
//! other compilers do not see.

#[cfg(verus_only)]
use {
    crate::{
        all_sorted, bucket_of, counted, equal, less, offsets_up_to, permutation, place, placed, sorted_by, stable,
    },
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::sort_laws; }

/// `struct revindex_entry`: an offset and the position in the index.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct RevindexEntry {
    pub offset: i64,
    pub nr: u32,
}

// We use a "digit" size of 16 bits. That keeps our memory
// usage reasonable, and we can generally (for a 4G or smaller
// packfile) quit after two rounds of radix-sorting.
#[cfg_attr(verus_only, verus_verify)]
const DIGIT_SIZE: u32 = 16;
#[cfg_attr(verus_only, verus_verify)]
const BUCKETS: usize = 0x1_0000;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires bits < 64,
    ensures ret == bucket_of(*e, bits as int), ret < 0x1_0000,
))]
fn bucket(e: &RevindexEntry, bits: u32) -> usize {
    (e.offset >> bits) as usize & (BUCKETS - 1)
}

/// One round: sorts `entries` into `to` by one digit, and keeps the order of those with the same digit.
#[cfg_attr(verus_only, verus_spec(
    requires
        bits < 64,
        entries.len() <= u32::MAX,
        old(to).len() == entries.len(),
        old(pos).len() == 0x1_0000,
    ensures
        final(to).len() == entries.len(),
        final(pos).len() == 0x1_0000,
        stable(entries@, final(to)@, bits as int),
))]
fn sort_by_digit(entries: &[RevindexEntry], to: &mut [RevindexEntry], pos: &mut [u32], bits: u32) {
    // We want pos[i] to store the index of the last element that
    // will go in bucket "i" (actually one past the last element).
    // To do this, we first count the items that will go in each
    // bucket, which gives us a relative offset from the last
    // bucket. We can then cumulatively add the index from the
    // previous bucket to get the true index.
    pos.fill(0);
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            bits < 64,
            i <= entries.len() <= u32::MAX,
            pos.len() == 0x1_0000,
            forall|b: int| 0 <= b < 0x1_0000 ==> #[trigger] pos[b] == equal(entries@, bits as int, b, i as int),
        decreases entries.len() - i,
    ))]
    while i < entries.len() {
        pos[bucket(&entries[i], bits)] += 1;
        i += 1;
    }
    let mut b = 1;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            1 <= b <= 0x1_0000,
            entries.len() <= u32::MAX,
            pos.len() == 0x1_0000,
            forall|c: int| 0 <= c < b ==> #[trigger] pos[c] == less(entries@, bits as int, c + 1, entries.len() as int),
            forall|c: int| b <= c < 0x1_0000 ==> #[trigger] pos[c] == equal(entries@, bits as int, c, entries.len() as int),
        decreases 0x1_0000 - b,
    ))]
    while b < BUCKETS {
        pos[b] += pos[b - 1];
        b += 1;
    }
    // Now we can drop the elements into their correct buckets, going
    // backwards to keep the sort stable.
    let mut i = entries.len();
    #[cfg_attr(verus_only, verus_spec(
        invariant
            bits < 64,
            i <= entries.len() <= u32::MAX,
            to.len() == entries.len(),
            pos.len() == 0x1_0000,
            forall|b: int| 0 <= b < 0x1_0000 ==> #[trigger] pos[b] == counted(entries@, bits as int, b, i as int),
            i > 0 ==> counted(entries@, bits as int, bucket_of(entries[i - 1], bits as int), i as int)
                == place(entries@, bits as int, i - 1) + 1,
            placed(entries@, to@, bits as int, i as int),
        decreases i,
    ))]
    while i > 0 {
        i -= 1;
        let e = entries[i];
        let b = bucket(&e, bits);
        pos[b] -= 1;
        to[pos[b] as usize] = e;
    }
}

/// This is a least-significant-digit radix sort.
///
/// It sorts the entries by their offset. `max` must be at least as large as the
/// largest offset, and lets us quit the sort early.
#[cfg_attr(verus_only, verus_spec(
    requires
        old(entries).len() <= u32::MAX,
        offsets_up_to(old(entries)@, max as int),
        0 <= max,
    ensures
        permutation(old(entries)@, final(entries)@),
        all_sorted(final(entries)@),
))]
pub fn sort_revindex(entries: &mut Vec<RevindexEntry>, max: i64) {
    let mut pos = vec![0u32; BUCKETS];
    let mut to = vec![RevindexEntry { offset: 0, nr: 0 }; entries.len()];

    // If (max >> bits) is zero, then we know that the radix digit we are
    // on (and any higher) will be zero for all entries, and our loop will
    // be a no-op, as everybody lands in the same zero-th bucket.
    let mut bits = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            entries.len() == old(entries).len() <= u32::MAX,
            to.len() == entries.len(),
            pos.len() == 0x1_0000,
            0 <= max,
            bits == 0 || bits == 16 || bits == 32 || bits == 48 || bits == 64,
            offsets_up_to(old(entries)@, max as int),
            permutation(old(entries)@, entries@),
            sorted_by(entries@, bits as int),
        decreases 64 - bits,
    ))]
    while bits < i64::BITS && max >> bits != 0 {
        sort_by_digit(entries, &mut to, &mut pos, bits);
        std::mem::swap(entries, &mut to);
        bits += DIGIT_SIZE;
    }
}
