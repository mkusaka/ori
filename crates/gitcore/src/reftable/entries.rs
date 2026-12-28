// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Reading the records of a block one after the other, and the search for a key. Ported from block.c and record.c.
//! compat/verify/reftable.rs proves what the attributes for Verus say, which other compilers do not see.

use super::error::{Error, Result};
use super::search::binsearch;
use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{
        before, begins, ends, entry_at, found, goes_on, key_at, key_lengths, less, records, restart, restarts_increase,
        room_for_seven, seven_bits, sound, step, var_int, var_int_from, written,
    },
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! {

/// The number of bytes that the value of a record takes, by its key, its type, what follows, and the size of a hash.
pub type Size = spec_fn(Seq<u8>, u8, Seq<u8>, usize) -> Option<int>;

pub trait ReadRecord {
    spec fn size(&self) -> Size;

    /// Whether a record that was read with this key has it as its own.
    spec fn keeps(&self) -> spec_fn(Seq<u8>) -> bool;

    spec fn held(&self) -> Seq<u8>;

    fn read(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> (ret: Result<usize>)
        ensures
            final(self).size() == old(self).size(),
            final(self).keeps() == old(self).keeps(),
            match ret {
                Ok(n) => {
                    &&& n <= src.len()
                    &&& old(self).size()(key@, extra, src@, hash_size) == Some(n as int)
                    &&& old(self).keeps()(key@) ==> final(self).held() == key@
                },
                Err(_) => old(self).size()(key@, extra, src@, hash_size) is None,
            },
    ;

    fn own_key(&self, dest: &mut Vec<u8>)
        ensures
            final(dest)@ == self.held(),
    ;
}

}

/// What reading a block needs from a record.
#[cfg(not(verus_only))]
pub trait ReadRecord {
    /// Reads the value that follows a key. Returns the number of its bytes.
    fn read(&mut self, key: &[u8], extra: u8, src: &[u8], hash_size: usize) -> Result<usize>;
    /// Stores the key of the record in `dest`.
    fn own_key(&self, dest: &mut Vec<u8>);
}

/// Decodes a varint from the start of `buf`. Returns its value and length.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures match ret {
        Ok((val, n)) => var_int(buf@) == Some((val, n as int)) && 0 < n <= buf.len(),
        Err(_) => var_int(buf@) is None,
    },
))]
pub fn get_var_int(buf: &[u8]) -> Result<(u64, usize)> {
    let mut c = *buf.first().ok_or(Error::General)?;
    let mut n = 1;
    let mut val = u64::from(c & 0x7f);

    #[cfg_attr(verus_only, verus_spec(
        invariant
            0 < n <= buf.len(),
            var_int(buf@) == var_int_from(buf@, n as int, val, c),
        decreases buf.len() - n,
    ))]
    while c & 0x80 != 0 {
        // We use a micro-optimization here: whenever we see that the 0x80 bit
        // is set, we know that the remainder of the value cannot be 0. The
        // zero-values thus don't need to be encoded at all, which is why we
        // subtract 1 when encoding and add 1 when decoding.
        //
        // This allows us to save a byte in some edge cases.
        val = val.wrapping_add(1);
        if val == 0 || val & (!0 << (64 - 7)) != 0 {
            return Err(Error::General); // overflow
        }
        c = *buf.get(n).ok_or(Error::General)?;
        n += 1;
        #[cfg(verus_only)]
        proof! { room_for_seven(val); seven_bits(c); }
        val = (val << 7) + u64::from(c & 0x7f);
    }

    Ok((val, n))
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct KeyLen {
    pub prefix_len: u64,
    pub suffix_len: u64,
    pub extra: u8,
    /// Number of bytes the lengths occupy.
    pub consumed: usize,
}

/// Decodes a record's key lengths.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures match ret {
        Ok(k) => key_lengths(buf@) == Some(k) && 0 < k.consumed <= buf.len(),
        Err(_) => key_lengths(buf@) is None,
    },
))]
pub fn decode_keylen(buf: &[u8]) -> Result<KeyLen> {
    let (prefix_len, n) = get_var_int(buf)?;
    let (suffix_len, m) = get_var_int(&buf[n..])?;
    Ok(KeyLen { prefix_len, suffix_len: suffix_len >> 3, extra: (suffix_len & 0x7) as u8, consumed: n + m })
}

/// Decodes into `last_key`, which is expected to contain the decoded key of the
/// preceding record, if any. Returns the number of bytes read and the extra
/// bits.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures match ret {
        Ok((n, extra)) => key_at(old(last_key)@, buf@) == Some((final(last_key)@, extra, n as int)) && 0 < n <= buf.len(),
        Err(_) => key_at(old(last_key)@, buf@) is None,
    },
))]
pub fn decode_key(last_key: &mut Vec<u8>, buf: &[u8]) -> Result<(usize, u8)> {
    let k = decode_keylen(buf)?;
    let suffix_len = usize::try_from(k.suffix_len).map_err(|_| Error::General)?;
    let suffix = buf[k.consumed..].get(..suffix_len).ok_or(Error::General)?;
    if k.prefix_len > last_key.len() as u64 {
        return Err(Error::General);
    }
    last_key.truncate(k.prefix_len as usize);
    last_key.extend_from_slice(suffix);
    Ok((k.consumed + suffix_len, k.extra))
}

/// The part of a block with the records, and the restart points behind it.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct Entries<'a> {
    /// The whole block.
    pub data: &'a [u8],
    /// Offset of the first record.
    pub start: usize,
    /// Offset of the restart points.
    pub restart_off: usize,
    pub restart_count: usize,
    pub hash_size: usize,
}

impl<'a> Entries<'a> {
    /// The records from `off` on.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures match ret {
            Some(buf) => off <= self.restart_off <= self.data.len() && buf@ == self.data@.subrange(off as int, self.restart_off as int),
            None => !(off <= self.restart_off <= self.data.len()),
        },
    ))]
    pub fn records_from(&self, off: usize) -> Option<&'a [u8]> {
        self.data.get(off..self.restart_off)
    }

    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            sound(*self),
            idx < self.restart_count,
        ensures
            ret matches Ok(off) && off == restart(*self, idx as int),
    ))]
    pub fn restart_offset(&self, idx: usize) -> Result<usize> {
        let p = self.restart_off + 3 * idx;
        let p = self.data.get(p..p + 3).ok_or(Error::Format)?;
        Ok(usize::from(p[0]) << 16 | usize::from(p[1]) << 8 | usize::from(p[2]))
    }

    /// Whether `needle` is less than the key at a restart point.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            sound(*self),
            idx < self.restart_count,
        ensures match ret {
            Ok(is_less) => entry_at(*self, restart(*self, idx as int)) matches Some(key) && is_less == less(needle@, key),
            Err(_) => entry_at(*self, restart(*self, idx as int)) is None,
        },
    ))]
    pub fn restart_needle_less(&self, idx: usize, needle: &[u8]) -> Result<bool> {
        // The restart offset must point to a record, which is stored before the
        // restart table. Verify that this is the case.
        let off = self.restart_offset(idx)?;
        let buf = self.records_from(off).ok_or(Error::Format)?;
        if buf.is_empty() {
            return Err(Error::Format);
        }

        // Records at restart points are stored without prefix compression, so
        // there is no need to fully decode the record key here. This removes
        // the need for allocating memory.
        let k = decode_keylen(buf).map_err(|_| Error::Format)?;
        if k.prefix_len != 0 {
            return Err(Error::Format);
        }
        let suffix_len = usize::try_from(k.suffix_len).map_err(|_| Error::Format)?;
        let key = buf[k.consumed..].get(..suffix_len).ok_or(Error::Format)?;

        #[cfg(verus_only)]
        proof! { assert(key@ =~= records(*self, off as int).subrange(k.consumed as int, k.consumed + k.suffix_len)); }
        Ok(matches!(needle.cmp(key), Ordering::Less))
    }
}

/// Iterator for records contained in a single block, which is passed to each
/// call.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Default)]
pub struct BlockIter {
    /// Offset within the block of the next entry to read.
    pub(super) next_off: usize,
    /// Key for the last entry we read.
    pub(super) last_key: Vec<u8>,
}

impl BlockIter {
    /// Reads the next record. Returns false at the end of the block.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures
            final(rec).size() == old(rec).size(),
            final(rec).keeps() == old(rec).keeps(),
            match ret {
                Ok(true) => {
                    &&& step(*entries, old(rec).size(), old(self).last_key@, old(self).next_off as int)
                        == Some((final(self).last_key@, final(self).next_off as int))
                    &&& old(rec).keeps()(final(self).last_key@) ==> final(rec).held() == final(self).last_key@
                },
                Ok(false) => old(self).next_off >= entries.restart_off && *final(self) == *old(self),
                Err(_) => old(self).next_off < entries.restart_off
                    && step(*entries, old(rec).size(), old(self).last_key@, old(self).next_off as int) is None,
            },
    ))]
    pub(super) fn next_entry<R: ReadRecord>(&mut self, entries: &Entries, rec: &mut R) -> Result<bool> {
        if self.next_off >= entries.restart_off {
            return Ok(false);
        }
        let buf = entries.records_from(self.next_off).ok_or(Error::Format)?;

        let (mut n, extra) = decode_key(&mut self.last_key, buf).map_err(|_| Error::General)?;
        if self.last_key.is_empty() {
            return Err(Error::Format);
        }
        n += rec.read(&self.last_key, extra, &buf[n..], entries.hash_size).map_err(|_| Error::General)?;

        self.next_off += n;
        Ok(true)
    }

    /// Positions the iterator at the desired record key. It is not an error in
    /// case the record cannot be found. If so, a subsequent call to `next()`
    /// will yield the record after it, or the end of the block.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires
            written(*entries, old(rec).size(), old(rec).keeps()),
        ensures
            ret is Ok,
            found(*entries, old(rec).size(), want@, final(self).last_key@, final(self).next_off as int),
    ))]
    pub(super) fn seek_entry<R: ReadRecord>(&mut self, entries: &Entries, rec: &mut R, want: &[u8]) -> Result<()> {
        // Perform a binary search over the block's restart points, which avoids
        // doing a linear scan over the whole block. Like this, we identify the
        // section of the block that should contain our key.
        //
        // Note that we explicitly search for the first restart point _greater_
        // than the sought-after record, not _greater or equal_ to it. In case
        // the sought-after record is located directly at the restart point we
        // would otherwise start doing the linear search at the preceding
        // restart point. While that works alright, we would end up scanning too
        // many records.
        #[cfg(verus_only)]
        proof! { restarts_increase(*entries, old(rec).size(), old(rec).keeps(), want@); }
        let i = binsearch(
            entries.restart_count,
            #[cfg_attr(verus_only, verus_spec(ret =>
                requires
                    sound(*entries),
                    idx < entries.restart_count,
                ensures match ret {
                    Ok(is_less) => entry_at(*entries, restart(*entries, idx as int)) matches Some(key) && is_less == less(want@, key),
                    Err(_) => entry_at(*entries, restart(*entries, idx as int)) is None,
                },
            ))]
            |idx: usize| -> Result<bool> { entries.restart_needle_less(idx, want) },
        )?;

        // Now there are multiple cases:
        //
        //   - `i == 0`: The wanted record is smaller than the record found at
        //     the first restart point. As the first restart point is the first
        //     record in the block, our wanted record cannot be located in this
        //     block at all. We still need to position the iterator so that the
        //     next call to `next()` will yield an end-of-iterator signal.
        //
        //   - `i == restart_count`: The wanted record was not found at any of
        //     the restart points. As there is no restart point at the end of
        //     the section the record may thus be contained in the last block.
        //
        //   - `i > 0`: The wanted record must be contained in the section
        //     before the found restart point. We thus do a linear search
        //     starting from the preceding restart point.
        self.next_off = if i > 0 { entries.restart_offset(i - 1)? } else { entries.start };
        #[cfg(verus_only)]
        proof! { begins(*entries, old(rec).size(), old(rec).keeps(), want@, self.last_key@, self.next_off as int, i as int); }

        // We're looking for the last entry less than the wanted key so that the
        // next call to `next()` would yield the wanted record. We thus don't
        // want to position our iterator at the sought after record, but one
        // before. To do so, we have to go one entry too far and then back up.
        #[cfg_attr(verus_only, verus_spec(
            invariant
                written(*entries, old(rec).size(), old(rec).keeps()),
                rec.size() == old(rec).size(),
                rec.keeps() == old(rec).keeps(),
                before(*entries, old(rec).size(), want@, self.last_key@, self.next_off as int),
            decreases entries.restart_off - self.next_off,
        ))]
        loop {
            let prev_off = self.next_off;
            #[cfg(verus_only)]
            proof_decl! { let ghost last = self.last_key@; }

            if !self.next_entry(entries, rec)? {
                #[cfg(verus_only)]
                proof! { ends(*entries, old(rec).size(), want@, last, prev_off as int); }
                self.next_off = prev_off;
                return Ok(());
            }

            #[cfg(verus_only)]
            proof! {
                goes_on(*entries, old(rec).size(), old(rec).keeps(), want@, last, prev_off as int, self.last_key@, self.next_off as int);
            }
            rec.own_key(&mut self.last_key);

            // Check whether the current key is greater or equal to the
            // sought-after key. In case it is greater we know that the record
            // does not exist in the block and can thus abort early. In case it
            // is equal to the sought-after key we have found the desired
            // record.
            //
            // Note that we store the next record's key directly in `last_key`
            // without restoring the key of the preceding record in case we need
            // to go one record back. This is safe to do as `next()` would
            // return the ref whose key is equal to `last_key` now, and
            // naturally all keys share a prefix with themselves.
            if !matches!(self.last_key.as_slice().cmp(want), Ordering::Less) {
                self.next_off = prev_off;
                return Ok(());
            }
        }
    }
}
