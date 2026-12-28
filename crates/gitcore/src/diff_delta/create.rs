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

//! The encoder of deltas, `create_delta()`. Ported from diff-delta.c. compat/verify/delta.rs proves what the attributes for Verus say,
//! which other compilers do not see.

use super::index::{Index, RABIN_WINDOW, hash_of};
use super::{rabin, rabin_without};
#[cfg(verus_only)]
use {
    crate::{copies, encoded, is_delta, matched, writing},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::create_laws; }

/// Appends a size of the header, seven bits at a time.
#[cfg_attr(verus_only, verus_spec(
    ensures final(out)@ == old(out)@ + encoded(size),
))]
fn append_size(out: &mut Vec<u8>, size: usize) {
    let mut l = size;
    #[cfg_attr(verus_only, verus_spec(
        invariant out@ + encoded(l) == old(out)@ + encoded(size),
        decreases l,
    ))]
    while l >= 0x80 {
        out.push((l & 0x7f) as u8 | 0x80);
        l >>= 7usize;
    }
    out.push(l as u8);
}

/// Fills in the count in front of the last `inscnt` bytes.
#[cfg_attr(verus_only, verus_spec(
    requires inscnt < old(out).len(), inscnt <= 0x7f,
    ensures final(out)@ == old(out)@.update(old(out).len() - inscnt - 1, inscnt as u8),
))]
fn set_inscnt(out: &mut [u8], inscnt: usize) {
    let slot = out.len() - inscnt - 1;
    out[slot] = inscnt as u8;
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires a.len() == b.len(),
    ensures ret <= a.len(), a@.take(ret as int) == b@.take(ret as int),
))]
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let mut n = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant n <= a.len(), a.len() == b.len(), a@.take(n as int) =~= b@.take(n as int),
        decreases a.len() - n,
    ))]
    while n < a.len() && a[n] == b[n] {
        n += 1;
    }
    n
}

/// Appends a parameter of a copy, unless it is zero, and tells so in `cmd`.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret == if byte != 0 { cmd | bit } else { cmd },
        final(out)@ == if byte != 0 { old(out)@.push(byte) } else { old(out)@ },
))]
fn put_param(out: &mut Vec<u8>, cmd: u8, bit: u8, byte: u8) -> u8 {
    if byte == 0 {
        return cmd;
    }
    out.push(byte);
    cmd | bit
}

/// Appends the instruction to copy `msize` bytes from offset `moff`.
#[cfg_attr(verus_only, verus_spec(
    requires moff <= 0xffff_ffff, 1 <= msize <= 0x10000,
    ensures copies(old(out)@, final(out)@, moff as int, msize as int),
))]
fn append_copy(out: &mut Vec<u8>, moff: usize, msize: usize) {
    let op = out.len();
    out.push(0);
    let mut i = put_param(out, 0x80, 0x01, (moff & 0xff) as u8);
    i = put_param(out, i, 0x02, (moff >> 8usize & 0xff) as u8);
    i = put_param(out, i, 0x04, (moff >> 16usize & 0xff) as u8);
    i = put_param(out, i, 0x08, (moff >> 24usize & 0xff) as u8);
    i = put_param(out, i, 0x10, (msize & 0xff) as u8);
    i = put_param(out, i, 0x20, (msize >> 8usize & 0xff) as u8);
    out[op] = i;
    #[cfg(verus_only)]
    proof! {
        assert(0x80u8 & 0x01 == 0 && 0x80u8 & 0x02 == 0 && 0x80u8 & 0x04 == 0 && 0x80u8 & 0x08 == 0 && 0x80u8 & 0x10 == 0
            && 0x80u8 & 0x20 == 0 && 0x80u8 & 0x40 == 0 && 0x80u8 & 0x80 != 0) by (bit_vector);
        crate::copy_is_right(old(out)@, out@, i, moff, msize);
    }
}

/// `create_delta()`: encodes `trg` relative to the indexed buffer. Returns
/// `None` for an empty target, or if `max_size` is not zero and the delta
/// is larger.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        old(progress)@.0.len() == 0,
        src.len() <= isize::MAX,
        trg.len() <= isize::MAX,
        index.fits(src.len() as int),
    ensures
        match ret {
            Some(delta) => final(progress)@.0 == delta@ && is_delta(src@, trg@, delta@)
                && (max_size == 0 || delta.len() <= max_size),
            None => trg.len() == 0 || crate::exceeded(src@, trg@, max_size, final(progress)@),
        },
))]
pub fn create(
    src: &[u8],
    index: &Index,
    trg: &[u8],
    max_size: usize,
    #[cfg(verus_only)] progress: &mut Ghost<crate::Progress>,
) -> Option<Vec<u8>> {
    if trg.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(if max_size != 0 && max_size < 8192 { max_size } else { 8192 });

    // store reference and target buffer size
    append_size(&mut out, src.len());
    append_size(&mut out, trg.len());

    // The count of a literal run precedes it and is filled in later.
    out.push(0);
    let mut data = if trg.len() < RABIN_WINDOW { trg.len() } else { RABIN_WINDOW };
    out.extend_from_slice(&trg[..data]);
    let mut val = hash_of(trg, 0, data);
    let mut inscnt = data;

    let mut moff = 0;
    let mut msize = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            0 < src.len() + 1 <= isize::MAX + 1,
            trg.len() <= isize::MAX,
            index.fits(src.len() as int),
            writing(src@, trg@, out@, data as int, inscnt as int),
            inscnt < 0x7f,
            val < 0x8000_0000,
            data >= RABIN_WINDOW || data == trg.len(),
            matched(src@, trg@, moff as int, data as int, msize as int),
            msize > 0 ==> moff <= 0xffff_ffff,
        decreases trg.len() - data,
    ))]
    while data < trg.len() {
        if msize < 4096 {
            val = rabin(rabin_without(val, trg[data - RABIN_WINDOW]), trg[data]);
            let i = (val & index.hash_mask) as usize;
            let mut next = index.hash[i] as usize;
            let end = index.hash[i + 1] as usize;
            #[cfg_attr(verus_only, verus_spec(
                invariant
                    src.len() <= isize::MAX,
                    trg.len() <= isize::MAX,
                    index.fits(src.len() as int),
                    data < trg.len(),
                    end <= index.entries.len(),
                    matched(src@, trg@, moff as int, data as int, msize as int),
                    msize > 0 ==> moff <= 0xffff_ffff,
                decreases end - next,
            ))]
            while next < end {
                let entry = index.entries[next];
                next += 1;
                if entry.val != val {
                    continue;
                }
                let start = entry.ptr as usize;
                // As in C, whose size has 32 bits.
                let mut ref_size = (src.len() - start) & 0xffff_ffff;
                if ref_size > trg.len() - data {
                    ref_size = trg.len() - data;
                }
                if ref_size <= msize {
                    break;
                }
                let len = common_prefix(&src[start..start + ref_size], &trg[data..data + ref_size]);
                if msize < len {
                    // this is our best match so far
                    msize = len;
                    moff = start;
                    #[cfg(verus_only)]
                    proof! {
                        crate::prefix_is_matched(src@, trg@, start as int, data as int, ref_size as int, len as int);
                    }
                    if msize >= 4096 {
                        // good enough
                        break;
                    }
                }
            }
        }

        if msize < 4 {
            if inscnt == 0 {
                out.push(0);
            }
            out.push(trg[data]);
            data += 1;
            inscnt += 1;
            #[cfg(verus_only)]
            proof! {
                assert(writing(src@, trg@, out@, data as int, inscnt as int));
            }
            if inscnt == 0x7f {
                set_inscnt(&mut out, inscnt);
                inscnt = 0;
            }
            msize = 0;
        } else {
            #[cfg(verus_only)]
            proof_decl! {
                let ghost (data0, msize0) = (data, msize);
            }
            if inscnt != 0 {
                #[cfg_attr(verus_only, verus_spec(
                    invariant
                        src.len() <= isize::MAX,
                        trg.len() <= isize::MAX,
                        data0 + msize0 == data + msize,
                        data0 - data < 0x7f - inscnt,
                        inscnt < 0x7f,
                        4 <= msize,
                        moff <= 0xffff_ffff,
                        writing(src@, trg@, out@, data as int, inscnt as int),
                        matched(src@, trg@, moff as int, data as int, msize as int),
                    invariant_except_break
                        1 <= inscnt,
                    decreases inscnt,
                ))]
                while moff != 0 && src[moff - 1] == trg[data - 1] {
                    // we can match one byte back
                    msize += 1;
                    moff -= 1;
                    data -= 1;
                    out.pop();
                    inscnt -= 1;
                    if inscnt == 0 {
                        out.pop(); // remove count slot
                        break;
                    }
                }
                if inscnt != 0 {
                    set_inscnt(&mut out, inscnt);
                }
                inscnt = 0;
            }

            // A copy op is currently limited to 64KB (pack v2)
            let left = msize.saturating_sub(0x10000);
            msize -= left;

            #[cfg(verus_only)]
            proof! {
                assert(matched(src@, trg@, moff as int, data as int, msize + left));
                assert(matched(src@, trg@, moff as int, data as int, msize as int));
                assert(writing(src@, trg@, out@, data as int, 0));
            }

            append_copy(&mut out, moff, msize);

            data += msize;
            moff += msize;
            msize = left;

            if moff > 0xffff_ffff {
                msize = 0;
            }

            if msize < 4096 {
                val = hash_of(trg, data - RABIN_WINDOW, data);
            }
        }

        #[cfg(verus_only)]
        proof! {
            *progress.borrow_mut() = (out@, data as int, inscnt as int);
        }
        if max_size != 0 && out.len() > max_size {
            return None;
        }
    }

    if inscnt != 0 {
        set_inscnt(&mut out, inscnt);
    }
    #[cfg(verus_only)]
    proof! {
        assert(writing(src@, trg@, out@, data as int, 0));
        *progress.borrow_mut() = (out@, data as int, 0);
    }

    if max_size != 0 && out.len() > max_size {
        return None;
    }
    Some(out)
}
