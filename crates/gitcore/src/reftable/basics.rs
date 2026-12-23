// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Miscellaneous utilities. Ported from basics.c and basics.h.
//!
//! The replaceable allocator (`reftable_set_alloc()`) and `reftable_buf` have
//! no counterpart: `Vec<u8>` takes their place. Buffers whose size comes from
//! disk are still allocated fallibly.

use super::error::{Error, Result};

/// Hash functions understood by the reftable library. The values are arbitrary
/// and somewhat random, as upstream.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum Hash {
    #[default]
    Sha1 = 89,
    Sha256 = 247,
}

pub const HASH_SIZE_SHA1: usize = 20;
pub const HASH_SIZE_SHA256: usize = 32;
pub const HASH_SIZE_MAX: usize = HASH_SIZE_SHA256;

/// Format IDs that identify the hash function used by a reftable. They end up
/// on disk and thus mustn't change: "sha1" and "s256" in big endian.
pub const FORMAT_ID_SHA1: u32 = 0x7368_6131;
pub const FORMAT_ID_SHA256: u32 = 0x7332_3536;

impl Hash {
    /// `hash_size()`.
    pub const fn size(self) -> usize {
        match self {
            Hash::Sha1 => HASH_SIZE_SHA1,
            Hash::Sha256 => HASH_SIZE_SHA256,
        }
    }
}

/// The part of `s` that a C string function would see.
pub(super) fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// A zeroed buffer whose size is not trusted.
pub(super) fn try_zeroed(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    crate::wrapper::may_run_out_of_memory(|| v.try_reserve_exact(len)).map_err(|_| Error::OutOfMemory)?;
    v.resize(len, 0);
    Ok(v)
}

pub fn put_be16(out: &mut [u8], i: u16) {
    out[..2].copy_from_slice(&i.to_be_bytes());
}

pub fn put_be24(out: &mut [u8], i: u32) {
    out[..3].copy_from_slice(&i.to_be_bytes()[1..]);
}

pub fn put_be32(out: &mut [u8], i: u32) {
    out[..4].copy_from_slice(&i.to_be_bytes());
}

pub fn put_be64(out: &mut [u8], i: u64) {
    out[..8].copy_from_slice(&i.to_be_bytes());
}

fn get_be<const N: usize>(p: &[u8]) -> Result<u64> {
    let p = p.get(..N).ok_or(Error::Format)?;
    Ok(p.iter().fold(0, |v, &c| v << 8 | u64::from(c)))
}

/// Unlike in C, the readers check that the bytes are there.
pub fn get_be16(p: &[u8]) -> Result<u16> {
    get_be::<2>(p).map(|v| v as u16)
}

pub fn get_be24(p: &[u8]) -> Result<u32> {
    get_be::<3>(p).map(|v| v as u32)
}

pub fn get_be32(p: &[u8]) -> Result<u32> {
    get_be::<4>(p).map(|v| v as u32)
}

pub fn get_be64(p: &[u8]) -> Result<u64> {
    get_be::<8>(p)
}

/// Finds the smallest index `i` in `[0, sz)` at which `f(i)` is true, assuming
/// that `f` is ascending. Returns `sz` if `f(i)` is false for all indices. An
/// error from `f` aborts the search.
pub fn binsearch(sz: usize, mut f: impl FnMut(usize) -> Result<bool>) -> Result<usize> {
    let mut lo = 0;
    let mut hi = sz;

    if sz == 0 {
        return Ok(0);
    }

    // Invariants:
    //
    //  (hi == sz) || f(hi) == true
    //  (lo == 0 && f(0) == true) || f(lo) == false
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if f(mid)? {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    if lo != 0 {
        return Ok(hi);
    }

    Ok(if f(0)? { 0 } else { 1 })
}

/// Parses a newline-separated list of names. Empty names are discarded.
pub fn parse_names(buf: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    let mut p = buf;
    while !p.is_empty() {
        // strchr() does not look past a NUL byte.
        let next = p.iter().position(|&c| c == b'\n' || c == 0).ok_or(Error::Format)?;
        if p[next] == 0 {
            return Err(Error::Format);
        }
        if next > 0 {
            names.push(p[..next].to_vec());
        }
        p = &p[next + 1..];
    }
    Ok(names)
}

/// Finds the longest shared prefix size of `a` and `b`.
pub fn common_prefix_size(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}
