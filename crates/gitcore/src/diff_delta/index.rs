/*
 * This code was greatly inspired by parts of LibXDiff from Davide Libenzi
 * http://www.xmailserver.org/xdiff-lib.html
 *
 * Rewritten for GIT by Nicolas Pitre <nico@fluxnic.net>, (C) 2005-2007
 *
 * This code is free software; you can redistribute it and/or modify
 * it under the terms of the GNU General Public License version 2 as
 * published by the Free Software Foundation.
 */

//! The index of a source buffer, `create_delta_index()`. Ported from diff-delta.c. compat/verify/delta.rs proves what the attributes for
//! Verus say, which other compilers do not see.

use super::rabin;
#[cfg(verus_only)]
use {
    crate::{buckets, chain, culled, culling, entries_fit, inside, kept, linked, packing, reaches, total},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::bucket_is_there; }

/// maximum hash entry list for the same hash bucket
#[cfg_attr(verus_only, verus_verify)]
pub const HASH_LIMIT: u32 = 64;

#[cfg_attr(verus_only, verus_verify)]
pub const RABIN_WINDOW: usize = 16;

#[derive(Clone, Copy)]
#[cfg_attr(verus_only, verus_verify)]
pub struct IndexEntry {
    /// Offset in the source buffer. The index covers at most the first 4 GiB.
    pub ptr: u32,
    pub val: u32,
}

#[derive(Clone, Copy)]
#[cfg_attr(verus_only, verus_verify)]
pub struct UnpackedIndexEntry {
    pub entry: IndexEntry,
    pub next: u32,
}

/// The end of a list.
#[cfg_attr(verus_only, verus_verify)]
pub const NONE: u32 = u32::MAX;

/// The blocks of a source buffer by hash.
#[cfg_attr(verus_only, verus_verify)]
pub struct Index {
    pub hash_mask: u32,
    /// Start of each bucket in `entries`, plus the end of the last one.
    pub hash: Vec<u32>,
    pub entries: Vec<IndexEntry>,
}

/// The hash of `buf[start..end]`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end <= buf.len(),
    ensures ret < 0x8000_0000,
))]
pub fn hash_of(buf: &[u8], start: usize, end: usize) -> u32 {
    let mut val = 0;
    let mut i = start;
    #[cfg_attr(verus_only, verus_spec(
        invariant start <= i <= end <= buf.len(), val < 0x8000_0000,
        decreases end - i,
    ))]
    while i < end {
        val = rabin(val, buf[i]);
        i += 1;
    }
    val
}

/// Leaves exactly `HASH_LIMIT` entries in a list of `count`, which begins at `head`.
#[cfg_attr(verus_only, verus_spec(
    with
        Ghost(mask): Ghost<u32>,
    requires
        linked(old(unpacked)@, mask),
        old(unpacked).len() < 0x1000_0000,
        head < old(unpacked).len(),
        chain(old(unpacked)@, head) == count,
        HASH_LIMIT < count <= old(unpacked).len(),
    ensures
        culled(old(unpacked)@, final(unpacked)@, mask, head),
        chain(final(unpacked)@, head) == HASH_LIMIT,
))]
fn cull(unpacked: &mut [UnpackedIndexEntry], head: u32, count: u32) {
    // Assume that this loop is gone through exactly
    // HASH_LIMIT times and is entered and left with
    // acc==0.  So the first statement in the loop
    // contributes (hash_count[i]-HASH_LIMIT)*HASH_LIMIT
    // to the accumulator, and the inner loop consequently
    // is run (hash_count[i]-HASH_LIMIT) times, removing
    // one element from the list each time.  Since acc
    // balances out to 0 at the final run, the inner loop
    // body can't be left with entry==NULL.  So we indeed
    // encounter entry==NULL in the outer loop only.
    let excess = (count - HASH_LIMIT) as i32;
    let mut entry = head;
    let mut acc: i32 = 0;
    #[cfg(verus_only)]
    proof! {
        crate::culling_begins(unpacked@, mask, head, count as int);
    }
    #[cfg_attr(verus_only, verus_spec(
        invariant
            HASH_LIMIT < count < 0x1000_0000,
            linked(old(unpacked)@, mask),
            excess == count - HASH_LIMIT,
            culled(old(unpacked)@, unpacked@, mask, head),
            chain(old(unpacked)@, head) == count,
            culling(unpacked@, head, entry, count as int, acc as int),
            -64 < acc <= 0,
        decreases chain(unpacked@, entry),
    ))]
    while entry != NONE {
        #[cfg(verus_only)]
        proof! {
            crate::chain_counts(unpacked@, mask, entry);
            crate::culling_goes_on(unpacked@, mask, head, entry, count as int, acc as int);
            if acc + excess > 0 {
                crate::culling_leaves_out(unpacked@, mask, head, entry, count as int, acc as int);
            }
        }
        acc += excess;
        if acc > 0 {
            let keep = entry;
            #[cfg_attr(verus_only, verus_spec(
                invariant
                    HASH_LIMIT < count < 0x1000_0000,
                    linked(old(unpacked)@, mask),
                    linked(unpacked@, mask),
                    entry < unpacked.len(),
                    -64 < acc <= excess,
                    excess == count - HASH_LIMIT,
                    kept(unpacked@, head, keep, entry, count as int, acc as int),
                    reaches(unpacked@, keep, entry),
                decreases acc + 64,
            ))]
            while acc > 0 {
                #[cfg(verus_only)]
                proof! {
                    crate::leaves_out_one_more(unpacked@, mask, head, keep, entry, count as int, acc as int);
                    crate::reaches_one_more(unpacked@, mask, keep, entry);
                }
                entry = unpacked[entry as usize].next;
                acc -= HASH_LIMIT as i32;
            }
            // Now at the last entry that is left out.
            let next = unpacked[entry as usize].next;
            #[cfg(verus_only)]
            proof_decl! {
                let ghost before = unpacked@;
            }
            unpacked[keep as usize].next = next;
            #[cfg(verus_only)]
            proof! {
                crate::culling_after(old(unpacked)@, before, unpacked@, mask, head, keep, entry, count as int, acc as int);
            }
        }
        entry = unpacked[entry as usize].next;
    }
    #[cfg(verus_only)]
    proof! {
        crate::culling_ends(unpacked@, head, count as int, acc as int);
    }
}

/// `create_delta_index()`: indexes a buffer, which is not empty.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires 0 < buf.len() <= isize::MAX,
    ensures ret.fits(buf.len() as int),
))]
pub fn create_index(buf: &[u8]) -> Index {
    // Determine index hash size.  Note that indexing skips the
    // first byte to allow for optimizing the Rabin's polynomial
    // initialization in create_delta().
    let mut blocks = (buf.len() - 1) / RABIN_WINDOW;
    if buf.len() >= 0xffff_ffff {
        // Current delta format can't encode offsets into
        // reference buffer with more than 32 bits.
        blocks = 0xffff_fffe / RABIN_WINDOW;
    }
    let mut hsize: usize = 16;
    #[cfg_attr(verus_only, verus_spec(
        invariant blocks < 0x1000_0000, 16 <= hsize < 0x1000_0000,
        decreases 0x1000_0000 - hsize,
    ))]
    while hsize < blocks / 4 {
        hsize *= 2;
    }
    let hmask = hsize as u32 - 1;

    let mut hash = vec![NONE; hsize];
    let mut unpacked: Vec<UnpackedIndexEntry> = Vec::with_capacity(blocks);
    let mut hash_count = vec![0u32; hsize];

    // then populate the index
    let mut prev_val: u32 = 0xffff_ffff;
    let mut block = blocks;
    #[cfg(verus_only)]
    proof! {
        crate::index_begins(unpacked@, hash@, hmask, hsize as int);
    }
    #[cfg_attr(verus_only, verus_spec(
        invariant
            block <= blocks < 0x1000_0000,
            blocks * RABIN_WINDOW < buf.len(),
            unpacked.len() + block <= blocks,
            prev_val != 0xffff_ffff ==> unpacked.len() > 0,
            hsize == hmask + 1,
            hash.len() == hsize,
            hash_count.len() == hsize,
            linked(unpacked@, hmask),
            buckets(unpacked@, hash@, hmask),
            entries_fit(unpacked@, buf.len() as int),
            forall|i: int| 0 <= i < hsize ==> #[trigger] hash_count[i] == chain(unpacked@, hash[i]),
            total(unpacked@, hash@, hsize as int) == unpacked.len(),
        decreases block,
    ))]
    while block > 0 {
        block -= 1;
        let data = block * RABIN_WINDOW;
        let val = hash_of(buf, data + 1, data + RABIN_WINDOW + 1);
        let ptr = (data + RABIN_WINDOW) as u32;
        #[cfg(verus_only)]
        proof_decl! {
            let ghost (before, hash_before) = (unpacked@, hash@);
        }
        if val == prev_val {
            // keep the lowest of consecutive identical blocks
            let last = unpacked.len() - 1;
            unpacked[last].entry.ptr = ptr;
            #[cfg(verus_only)]
            proof! {
                crate::block_moved(before, unpacked@, hash@, hmask);
            }
        } else {
            prev_val = val;
            let i = (val & hmask) as usize;
            let new = unpacked.len() as u32;
            let next = hash[i];
            unpacked.push(UnpackedIndexEntry { entry: IndexEntry { ptr, val }, next });
            hash[i] = new;
            #[cfg(verus_only)]
            proof! {
                crate::block_added(before, unpacked@, hash_before, hash@, hmask, i as int);
                crate::total_grows(before, hmask, hash_before, i as int, hsize as int);
                crate::one_bucket(before, hmask, hash_before, i as int, hsize as int);
            }
            hash_count[i] += 1;
        }
    }
    let mut entries = unpacked.len();

    // Determine a limit on the number of entries in the same hash
    // bucket.  This guards us against pathological data sets causing
    // really bad hash distribution with most entries in the same hash
    // bucket that would bring us to O(m*n) computing costs (m and n
    // corresponding to reference and target buffer sizes).
    //
    // Make sure none of the hash buckets has more entries than
    // we're willing to test.  Otherwise we cull the entry list
    // uniformly to still preserve a good repartition across
    // the reference buffer.
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= hsize,
            unpacked.len() < 0x1000_0000,
            hsize == hmask + 1,
            hash.len() == hsize,
            hash_count.len() == hsize,
            linked(unpacked@, hmask),
            buckets(unpacked@, hash@, hmask),
            entries_fit(unpacked@, buf.len() as int),
            forall|j: int| i <= j < hsize ==> #[trigger] hash_count[j] == chain(unpacked@, hash[j]),
            total(unpacked@, hash@, hsize as int) == entries,
            entries <= unpacked.len(),
        decreases hsize - i,
    ))]
    while i < hsize {
        let count = hash_count[i];
        if count > HASH_LIMIT {
            #[cfg(verus_only)]
            proof_decl! {
                let ghost before = unpacked@;
                crate::chain_counts(before, hmask, hash[i as int]);
                crate::one_bucket(before, hmask, hash@, i as int, hsize as int);
            }
            // We leave exactly HASH_LIMIT entries in the bucket
            #[cfg(verus_only)]
            proof_with! { Ghost(hmask) }
            cull(&mut unpacked, hash[i], count);
            #[cfg(verus_only)]
            proof! {
                crate::bucket_culled(before, unpacked@, hash@, hmask, i as int, buf.len() as int);
            }
            entries -= (count - HASH_LIMIT) as usize;
        }
        i += 1;
    }

    // Now create the packed index in array form
    // rather than linked lists.
    let mut packed_hash = Vec::with_capacity(hsize + 1);
    let mut packed = Vec::with_capacity(entries);
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= hsize,
            unpacked.len() < 0x1000_0000,
            hsize == hmask + 1,
            hash.len() == hsize,
            linked(unpacked@, hmask),
            buckets(unpacked@, hash@, hmask),
            entries_fit(unpacked@, buf.len() as int),
            total(unpacked@, hash@, hsize as int) == entries <= unpacked.len(),
            packed.len() == total(unpacked@, hash@, i as int),
            packing(packed_hash@, packed@, i as int, buf.len() as int),
        decreases hsize - i,
    ))]
    while i < hsize {
        // Coalesce all entries belonging to one linked list
        // into consecutive array entries.
        #[cfg(verus_only)]
        proof! {
            crate::total_grows(unpacked@, hmask, hash@, i as int, hsize as int);
        }
        packed_hash.push(packed.len() as u32);
        let mut entry = hash[i];
        #[cfg_attr(verus_only, verus_spec(
            invariant
                unpacked.len() < 0x1000_0000,
                linked(unpacked@, hmask),
                entries_fit(unpacked@, buf.len() as int),
                inside(unpacked@, entry),
                packed.len() + chain(unpacked@, entry) == total(unpacked@, hash@, i + 1),
                packing(packed_hash@, packed@, i + 1, buf.len() as int),
            decreases chain(unpacked@, entry),
        ))]
        while entry != NONE {
            #[cfg(verus_only)]
            proof! {
                crate::chain_counts(unpacked@, hmask, entry);
            }
            let e = unpacked[entry as usize];
            packed.push(e.entry);
            entry = e.next;
        }
        i += 1;
    }
    // Sentinel value to indicate the length of the last hash bucket
    packed_hash.push(packed.len() as u32);

    Index { hash_mask: hmask, hash: packed_hash, entries: packed }
}
