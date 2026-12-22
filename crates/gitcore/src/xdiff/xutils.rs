/*
 *  LibXDiff by Davide Libenzi ( File Differential Library )
 *  Copyright (C) 2003	Davide Libenzi
 *
 *  This library is free software; you can redistribute it and/or
 *  modify it under the terms of the GNU Lesser General Public
 *  License as published by the Free Software Foundation; either
 *  version 2.1 of the License, or (at your option) any later version.
 *
 *  This library is distributed in the hope that it will be useful,
 *  but WITHOUT ANY WARRANTY; without even the implied warranty of
 *  MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 *  Lesser General Public License for more details.
 *
 *  You should have received a copy of the GNU Lesser General Public
 *  License along with this library; if not, see
 *  <http://www.gnu.org/licenses/>.
 *
 *  Davide Libenzi <davidel@xmailserver.org>
 *
 */

//! Hashing, matching and output helpers. Ported from xdiff/xutils.c.

use super::xdiffi::xdl_do_diff;
use super::{
    XDF_IGNORE_CR_AT_EOL, XDF_IGNORE_WHITESPACE, XDF_IGNORE_WHITESPACE_AT_EOL, XDF_IGNORE_WHITESPACE_CHANGE,
    XDF_WHITESPACE_FLAGS, XdEmitCb, XdFile, XdiffError, XpParam,
};
use crate::ctype::isspace;

/// Position of the first `c` in `s`, using the platform's vectorized search.
pub(crate) fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    if s.is_empty() {
        return None;
    }
    // SAFETY: the pointer and length describe the readable slice `s`.
    let p = unsafe { libc::memchr(s.as_ptr().cast(), i32::from(c), s.len()) };
    if p.is_null() { None } else { Some(p as usize - s.as_ptr() as usize) }
}

/// Classical integer square root approximation using shifts.
pub(super) fn xdl_bogosqrt(mut n: u64) -> u64 {
    let mut i = 1;
    while n > 0 {
        i <<= 1;
        n >>= 2;
    }
    i
}

pub(super) fn xdl_emit_diffrec(rec: &[u8], pre: &[u8], ecb: &mut dyn XdEmitCb) -> Result<(), XdiffError> {
    let mut mb: [&[u8]; 3] = [pre, rec, b""];
    let mut i = 2;
    if rec.last().is_some_and(|&c| c != b'\n') {
        mb[2] = b"\n\\ No newline at end of file\n";
        i += 1;
    }
    if ecb.out_line(&mb[..i]) < 0 { Err(XdiffError) } else { Ok(()) }
}

pub(super) fn xdl_guess_lines(mf: &[u8], sample: usize) -> usize {
    let (mut nl, mut cur) = (0, 0);
    while nl < sample && cur < mf.len() {
        nl += 1;
        cur = memchr(b'\n', &mf[cur..]).map_or(mf.len(), |p| cur + p + 1);
    }
    if nl > 0 && cur > 0 {
        nl = mf.len() / (cur / nl);
    }
    nl + 1
}

pub fn xdl_blankline(line: &[u8], flags: u64) -> bool {
    if flags & XDF_WHITESPACE_FLAGS == 0 {
        return line.len() <= 1;
    }
    line.iter().all(|&c| isspace(c))
}

/// Have we eaten everything on the line, except for an optional CR at the
/// very end?
fn ends_with_optional_cr(l: &[u8], i: usize) -> bool {
    let complete = l.last() == Some(&b'\n');
    let s = l.len() - usize::from(complete);
    // do not ignore CR at the end of an incomplete line
    s == i || (complete && s == i + 1 && l[i] == b'\r')
}

fn skip_ws(l: &[u8], mut i: usize) -> usize {
    while i < l.len() && isspace(l[i]) {
        i += 1;
    }
    i
}

/// Compares two lines under the `XDF_WHITESPACE_FLAGS` in `flags`.
pub fn xdl_recmatch(l1: &[u8], l2: &[u8], flags: u64) -> bool {
    if l1 == l2 {
        return true;
    }
    if flags & XDF_WHITESPACE_FLAGS == 0 {
        return false;
    }

    let (s1, s2) = (l1.len(), l2.len());
    let (mut i1, mut i2) = (0, 0);

    // -w matches everything that matches with -b, and -b in turn
    // matches everything that matches with --ignore-space-at-eol,
    // which in turn matches everything that matches with --ignore-cr-at-eol.
    //
    // Each flavor of ignoring needs different logic to skip whitespaces
    // while we have both sides to compare.
    if flags & XDF_IGNORE_WHITESPACE != 0 {
        loop {
            i1 = skip_ws(l1, i1);
            i2 = skip_ws(l2, i2);
            if i1 >= s1 || i2 >= s2 {
                break;
            }
            if l1[i1] != l2[i2] {
                return false;
            }
            i1 += 1;
            i2 += 1;
        }
    } else if flags & XDF_IGNORE_WHITESPACE_CHANGE != 0 {
        while i1 < s1 && i2 < s2 {
            if isspace(l1[i1]) && isspace(l2[i2]) {
                // Skip matching spaces and try again
                i1 = skip_ws(l1, i1);
                i2 = skip_ws(l2, i2);
                continue;
            }
            if l1[i1] != l2[i2] {
                return false;
            }
            i1 += 1;
            i2 += 1;
        }
    } else {
        // Find the first difference and see how the line ends
        while i1 < s1 && i2 < s2 && l1[i1] == l2[i2] {
            i1 += 1;
            i2 += 1;
        }
        if flags & XDF_IGNORE_WHITESPACE_AT_EOL == 0 {
            return ends_with_optional_cr(l1, i1) && ends_with_optional_cr(l2, i2);
        }
    }

    // After running out of one side, the remaining side must have
    // nothing but whitespace for the lines to match.  Note that
    // ignore-whitespace-at-eol case may break out of the loop
    // while there still are characters remaining on both lines.
    skip_ws(l1, i1) == s1 && skip_ws(l2, i2) == s2
}

fn mix_xor(ha: u64, c: u8) -> u64 {
    ha.wrapping_add(ha << 5) ^ u64::from(c)
}

fn xdl_hash_record_with_whitespace(data: &[u8], flags: u64) -> (u64, usize) {
    let mut ha: u64 = 5381;
    let top = data.len();
    let cr_at_eol_only = flags & XDF_WHITESPACE_FLAGS == XDF_IGNORE_CR_AT_EOL;
    let mut ptr = 0;

    while ptr < top && data[ptr] != b'\n' {
        let c = data[ptr];
        if cr_at_eol_only {
            // do not ignore CR at the end of an incomplete line
            if c == b'\r' && ptr + 1 < top && data[ptr + 1] == b'\n' {
                ptr += 1;
                continue;
            }
        } else if isspace(c) {
            let start = ptr;
            while ptr + 1 < top && isspace(data[ptr + 1]) && data[ptr + 1] != b'\n' {
                ptr += 1;
            }
            let at_eol = top <= ptr + 1 || data[ptr + 1] == b'\n';
            if flags & XDF_IGNORE_WHITESPACE != 0 {
                // already handled
            } else if flags & XDF_IGNORE_WHITESPACE_CHANGE != 0 && !at_eol {
                ha = mix_xor(ha, b' ');
            } else if flags & XDF_IGNORE_WHITESPACE_AT_EOL != 0 && !at_eol {
                ha = data[start..=ptr].iter().fold(ha, |ha, &c| mix_xor(ha, c));
            }
            ptr += 1;
            continue;
        }
        ha = mix_xor(ha, c);
        ptr += 1;
    }
    (ha, if ptr < top { ptr + 1 } else { ptr })
}

/// The djb2 hash, two characters per iteration.
fn xdl_hash_record_verbatim(data: &[u8]) -> (u64, usize) {
    let mut ha: u64 = 5381;
    let (pairs, rest) = data.as_chunks::<2>();
    let mut pos = 0;
    for pair in pairs {
        let (c0, c1) = (u64::from(pair[0]), u64::from(pair[1]));
        if pair[0] == b'\n' {
            return (ha, pos + 1);
        }
        if pair[1] == b'\n' {
            return (ha.wrapping_mul(33).wrapping_add(c0), pos + 2);
        }
        ha = ha.wrapping_mul(33 * 33).wrapping_add(c0 * 33 + c1);
        pos += 2;
    }
    if let [c0] = *rest {
        if c0 != b'\n' {
            ha = ha.wrapping_mul(33).wrapping_add(u64::from(c0));
        }
    }
    (ha, data.len())
}

/// Hashes the first line of `data`; also returns the line's length including
/// its newline.
pub fn xdl_hash_record(data: &[u8], flags: u64) -> (u64, usize) {
    if flags & XDF_WHITESPACE_FLAGS != 0 {
        xdl_hash_record_with_whitespace(data, flags)
    } else {
        xdl_hash_record_verbatim(data)
    }
}

pub(super) fn xdl_hashbits(size: u32) -> u32 {
    let (mut val, mut bits) = (1u32, 0);
    while val < size && bits < u32::BITS {
        val = val.wrapping_shl(1);
        bits += 1;
    }
    bits.max(1)
}

/// `XDL_HASHLONG()`
pub(super) fn xdl_hashlong(v: u64, bits: u32) -> usize {
    (v.wrapping_add(v >> bits) & ((1u64 << bits) - 1)) as usize
}

fn xdl_format_hunk_hdr(
    s1: i64,
    c1: i64,
    s2: i64,
    c2: i64,
    func: &[u8],
    ecb: &mut dyn XdEmitCb,
) -> Result<(), XdiffError> {
    use std::io::Write;
    const BUF_SIZE: usize = 128;
    let mut buf = Vec::with_capacity(BUF_SIZE);
    for (lead, s, c) in [("@@ -", s1, c1), (" +", s2, c2)] {
        let _ = write!(buf, "{lead}{}", if c != 0 { s } else { s - 1 });
        if c != 1 {
            let _ = write!(buf, ",{c}");
        }
    }
    buf.extend_from_slice(b" @@");
    if !func.is_empty() {
        buf.push(b' ');
        let len = func.len().min(BUF_SIZE - buf.len() - 1);
        buf.extend_from_slice(&func[..len]);
    }
    buf.push(b'\n');
    if ecb.out_line(&[&buf]) < 0 { Err(XdiffError) } else { Ok(()) }
}

pub(super) fn xdl_emit_hunk_hdr(
    s1: i64,
    c1: i64,
    s2: i64,
    c2: i64,
    func: &[u8],
    ecb: &mut dyn XdEmitCb,
) -> Result<(), XdiffError> {
    let old_begin = if c1 != 0 { s1 } else { s1 - 1 };
    let new_begin = if c2 != 0 { s2 } else { s2 - 1 };
    match ecb.out_hunk(old_begin, c1, new_begin, c2, func) {
        None => xdl_format_hunk_hdr(s1, c1, s2, c2, func, ecb),
        Some(ret) if ret < 0 => Err(XdiffError),
        Some(_) => Ok(()),
    }
}

/// Diffs a range of lines on its own and copies the outcome back.
pub(super) fn xdl_fall_back_diff<'a>(
    xdf1: &mut XdFile<'a>,
    xdf2: &mut XdFile<'a>,
    xpp: &XpParam<'_>,
    line1: isize,
    count1: isize,
    line2: isize,
    count2: isize,
) -> Result<(), XdiffError> {
    // Note: ideally, we would reuse the prepared environment, but
    // the libxdiff interface does not (yet) allow for diffing only
    // ranges of lines instead of the whole files.
    let env = xdl_do_diff(xdf1.lines(line1 - 1, count1), xdf2.lines(line2 - 1, count2), xpp)?;
    for (dst, src, line, count) in [(xdf1, &env.xdf1, line1, count1), (xdf2, &env.xdf2, line2, count2)] {
        let (line, count) = (line as usize, count as usize);
        dst.changed[line..line + count].copy_from_slice(&src.changed[1..=count]);
    }
    Ok(())
}
