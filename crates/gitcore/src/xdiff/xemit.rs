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

//! Hunk selection and output. Ported from xdiff/xemit.c.

use super::xutils::{xdl_emit_diffrec, xdl_emit_hunk_hdr};
use super::{
    XDL_EMIT_FUNCCONTEXT, XDL_EMIT_FUNCNAMES, XDL_EMIT_NO_HUNK_HDR, XdChange, XdEmitCb, XdEmitConf, XdFile, XdfEnv,
    XdiffError,
};
use crate::ctype::{isalpha, isspace};

fn xdl_emit_record(xdf: &XdFile<'_>, ri: isize, pre: &[u8], ecb: &mut dyn XdEmitCb) -> Result<(), XdiffError> {
    xdl_emit_diffrec(xdf.line(ri), pre, ecb)
}

/// Starting at the passed change atom, find the latest change atom to be included
/// inside the differential hunk according to the specified configuration.
/// Also skip the first changes if they must be discarded. Returns the first
/// and the last change of the hunk.
pub(super) fn xdl_get_hunk(xscr: &[XdChange], start: usize, xecfg: &XdEmitConf<'_>) -> Option<(usize, usize)> {
    if xecfg.ctxlen < 0 {
        BUG!("negative context length: {}", xecfg.ctxlen);
    }
    if xecfg.interhunkctxlen < 0 {
        BUG!("negative inter-hunk context length: {}", xecfg.interhunkctxlen);
    }

    let max_common = xecfg.ctxlen.saturating_add(xecfg.ctxlen).saturating_add(xecfg.interhunkctxlen) as isize;
    let max_ignorable = xecfg.ctxlen as isize;
    let end1 = |xch: &XdChange| xch.i1 + xch.chg1;

    // remove ignorable changes that are too far before other changes
    let mut first = start;
    let mut xchp = start;
    while xchp < xscr.len() && xscr[xchp].ignore {
        let xch = xchp + 1;
        if xch == xscr.len() || xscr[xch].i1 - end1(&xscr[xchp]) >= max_ignorable {
            first = xch;
        }
        xchp = xch;
    }

    if first >= xscr.len() {
        return None;
    }

    let mut lxch = first;
    let mut ignored = 0; // number of ignored blank lines

    for i in first + 1..xscr.len() {
        let (xchp, xch) = (i - 1, &xscr[i]);
        let distance = xch.i1 - end1(&xscr[xchp]);
        if distance > max_common {
            break;
        }

        if distance < max_ignorable && (!xch.ignore || lxch == xchp) {
            lxch = i;
            ignored = 0;
        } else if distance < max_ignorable && xch.ignore {
            ignored += xch.chg2;
        } else if lxch != xchp && xch.i1 + ignored - end1(&xscr[lxch]) > max_common {
            break;
        } else if !xch.ignore {
            lxch = i;
            ignored = 0;
        } else {
            ignored += xch.chg2;
        }
    }

    Some((first, lxch))
}

fn def_ff(rec: &[u8], buf: &mut [u8]) -> Option<usize> {
    let &c = rec.first()?;
    // identifiers, including those from VMS and other esoterico
    if !(isalpha(c) || c == b'_' || c == b'$') {
        return None;
    }
    let mut len = rec.len().min(buf.len());
    while 0 < len && isspace(rec[len - 1]) {
        len -= 1;
    }
    buf[..len].copy_from_slice(&rec[..len]);
    Some(len)
}

fn match_func_rec(xdf: &XdFile<'_>, xecfg: &XdEmitConf<'_>, ri: isize, buf: &mut [u8]) -> Option<usize> {
    let line = xdf.line(ri);
    match &xecfg.find_func {
        None => def_ff(line, buf),
        Some(f) => f(line, buf),
    }
}

fn is_func_rec(xdf: &XdFile<'_>, xecfg: &XdEmitConf<'_>, ri: isize) -> bool {
    match_func_rec(xdf, xecfg, ri, &mut [0; 1]).is_some()
}

struct FuncLine {
    len: usize,
    buf: [u8; 80],
}

fn get_func_line(
    xe: &XdfEnv<'_>,
    xecfg: &XdEmitConf<'_>,
    func_line: Option<&mut FuncLine>,
    start: isize,
    limit: isize,
) -> isize {
    let step = if start > limit { -1 } else { 1 };
    let mut dummy = [0; 1];
    let (buf, len_out) = match func_line {
        Some(f) => (&mut f.buf[..], Some(&mut f.len)),
        None => (&mut dummy[..], None),
    };

    let mut l = start;
    while l != limit && 0 <= l && l < xe.xdf1.nrec() {
        if let Some(len) = match_func_rec(&xe.xdf1, xecfg, l, buf) {
            if let Some(len_out) = len_out {
                *len_out = len;
            }
            return l;
        }
        l += step;
    }
    -1
}

fn is_empty_rec(xdf: &XdFile<'_>, ri: isize) -> bool {
    xdf.line(ri).iter().all(|&c| isspace(c))
}

/// Computes where the pre-context of the hunk starting at change `first`
/// begins in both files. With function context this may reach back to an
/// ignored change after `scan_start`; `first` is then moved to it.
fn pre_context(
    xe: &XdfEnv<'_>,
    xscr: &[XdChange],
    xecfg: &XdEmitConf<'_>,
    scan_start: usize,
    first: &mut usize,
) -> (isize, isize) {
    let ctxlen = xecfg.ctxlen as isize;
    let mut xchp = scan_start;
    loop {
        let xch = &xscr[*first];
        let mut s1 = (xch.i1 - ctxlen).max(0);
        let mut s2 = (xch.i2 - ctxlen).max(0);

        if xecfg.flags & XDL_EMIT_FUNCCONTEXT == 0 {
            return (s1, s2);
        }
        let mut i1 = xch.i1;

        // Appended chunk?
        if i1 >= xe.xdf1.nrec() {
            // We don't need additional context if
            // a whole function was added.
            if (xch.i2..xe.xdf2.nrec()).any(|i2| is_func_rec(&xe.xdf2, xecfg, i2)) {
                return (s1, s2);
            }

            // Otherwise get more context from the
            // pre-image.
            i1 = xe.xdf1.nrec() - 1;
        }

        let mut fs1 = get_func_line(xe, xecfg, None, i1, -1);
        while fs1 > 0 && !is_empty_rec(&xe.xdf1, fs1 - 1) && !is_func_rec(&xe.xdf1, xecfg, fs1 - 1) {
            fs1 -= 1;
        }
        if fs1 < 0 {
            fs1 = 0;
        }
        if fs1 < s1 {
            s2 = (s2 - (s1 - fs1)).max(0);
            s1 = fs1;

            // Did we extend context upwards into an
            // ignored change?
            while xchp != *first && xscr[xchp].i1 + xscr[xchp].chg1 <= s1 && xscr[xchp].i2 + xscr[xchp].chg2 <= s2 {
                xchp += 1;
            }

            // If so, show it after all.
            if xchp != *first {
                *first = xchp;
                continue;
            }
        }
        return (s1, s2);
    }
}

/// Computes where the post-context of the hunk ending at change `last` ends in
/// both files. With function context the hunk may absorb the changes that
/// follow; `last` is then advanced.
fn post_context(xe: &XdfEnv<'_>, xscr: &[XdChange], xecfg: &XdEmitConf<'_>, last: &mut usize) -> (isize, isize) {
    let ctxlen = xecfg.ctxlen as isize;
    let (nrec1, nrec2) = (xe.xdf1.nrec(), xe.xdf2.nrec());
    loop {
        let xche = &xscr[*last];
        let (end1, end2) = (xche.i1 + xche.chg1, xche.i2 + xche.chg2);
        let lctx = ctxlen.min(nrec1 - end1).min(nrec2 - end2);

        let mut e1 = end1 + lctx;
        let mut e2 = end2 + lctx;

        if xecfg.flags & XDL_EMIT_FUNCCONTEXT != 0 {
            let mut fe1 = get_func_line(xe, xecfg, None, end1, nrec1);
            while fe1 > 0 && is_empty_rec(&xe.xdf1, fe1 - 1) {
                fe1 -= 1;
            }
            if fe1 < 0 {
                fe1 = nrec1;
            }
            if fe1 > e1 {
                e2 = (e2 + (fe1 - e1)).min(nrec2);
                e1 = fe1;
            }

            // Overlap with next change?  Then include it
            // in the current hunk and start over to find
            // its new end.
            if let Some(next) = xscr.get(*last + 1) {
                let l = next.i1.min(nrec1 - 1);
                if l - ctxlen <= e1 || get_func_line(xe, xecfg, None, l, e1) < 0 {
                    *last += 1;
                    continue;
                }
            }
        }
        return (e1, e2);
    }
}

pub(super) fn xdl_emit_diff(
    xe: &XdfEnv<'_>,
    xscr: &[XdChange],
    ecb: &mut dyn XdEmitCb,
    xecfg: &XdEmitConf<'_>,
) -> Result<(), XdiffError> {
    let mut funclineprev = -1;
    let mut func_line = FuncLine { len: 0, buf: [0; 80] };

    let mut start = 0;
    while let Some((mut first, mut last)) = xdl_get_hunk(xscr, start, xecfg) {
        let (s1, mut s2) = pre_context(xe, xscr, xecfg, start, &mut first);
        let (e1, e2) = post_context(xe, xscr, xecfg, &mut last);

        // Emit current hunk header.
        if xecfg.flags & XDL_EMIT_FUNCNAMES != 0 {
            get_func_line(xe, xecfg, Some(&mut func_line), s1 - 1, funclineprev);
            funclineprev = s1 - 1;
        }
        if xecfg.flags & XDL_EMIT_NO_HUNK_HDR == 0 {
            xdl_emit_hunk_hdr(
                (s1 + 1) as i64,
                (e1 - s1) as i64,
                (s2 + 1) as i64,
                (e2 - s2) as i64,
                &func_line.buf[..func_line.len],
                ecb,
            )?;
        }

        // Emit pre-context.
        while s2 < xscr[first].i2 {
            xdl_emit_record(&xe.xdf2, s2, b" ", ecb)?;
            s2 += 1;
        }

        let (mut s1, mut s2) = (xscr[first].i1, xscr[first].i2);
        for xch in &xscr[first..=last] {
            // Merge previous with current change atom.
            while s1 < xch.i1 && s2 < xch.i2 {
                xdl_emit_record(&xe.xdf2, s2, b" ", ecb)?;
                s1 += 1;
                s2 += 1;
            }

            // Removes lines from the first file.
            for i in xch.i1..xch.i1 + xch.chg1 {
                xdl_emit_record(&xe.xdf1, i, b"-", ecb)?;
            }

            // Adds lines from the second file.
            for i in xch.i2..xch.i2 + xch.chg2 {
                xdl_emit_record(&xe.xdf2, i, b"+", ecb)?;
            }

            s1 = xch.i1 + xch.chg1;
            s2 = xch.i2 + xch.chg2;
        }

        // Emit post-context.
        for i in s2..e2 {
            xdl_emit_record(&xe.xdf2, i, b" ", ecb)?;
        }

        start = last + 1;
    }
    Ok(())
}
