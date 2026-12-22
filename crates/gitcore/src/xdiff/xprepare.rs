/*
 *  LibXDiff by Davide Libenzi ( File Differential Library )
 *  Copyright (C) 2003  Davide Libenzi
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

//! Line splitting and classification. Ported from xdiff/xprepare.c.

use super::xutils::{xdl_bogosqrt, xdl_guess_lines, xdl_hash_record, xdl_hashbits, xdl_hashlong, xdl_recmatch};
use super::{XDF_HISTOGRAM_DIFF, XDF_NEED_MINIMAL, XDF_PATIENCE_DIFF, XRecord, XdFile, XdfEnv, XpParam, xdf_diff_alg};

const XDL_KPDIS_RUN: isize = 4;
const XDL_MAX_EQLIMIT: u64 = 1024;
const XDL_SIMSCAN_WINDOW: isize = 100;
const XDL_GUESS_NLINES1: usize = 256;
const XDL_GUESS_NLINES2: usize = 20;

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Discard,
    Keep,
    Investigate,
}

/// `xdlclass_t`; the class index is its position in the classifier.
struct XdlClass<'a> {
    line_hash: u64,
    line: &'a [u8],
    next: u32,
    len1: usize,
    len2: usize,
}

struct XdlClassifier<'a> {
    hbits: u32,
    rchash: Vec<u32>,
    rcrecs: Vec<XdlClass<'a>>,
    flags: u64,
}

impl<'a> XdlClassifier<'a> {
    fn new(size: usize, flags: u64) -> Self {
        let hbits = xdl_hashbits(size as u32);
        XdlClassifier { hbits, rchash: vec![NONE; 1 << hbits], rcrecs: Vec::with_capacity(size), flags }
    }

    fn classify_record(&mut self, pass: u32, line: &'a [u8], line_hash: u64) -> usize {
        let hi = xdl_hashlong(line_hash, self.hbits);
        let mut idx = self.rchash[hi];
        while idx != NONE {
            let rcrec = &self.rcrecs[idx as usize];
            if rcrec.line_hash == line_hash && xdl_recmatch(rcrec.line, line, self.flags) {
                break;
            }
            idx = rcrec.next;
        }
        if idx == NONE {
            idx = self.rcrecs.len() as u32;
            self.rcrecs.push(XdlClass { line_hash, line, next: self.rchash[hi], len1: 0, len2: 0 });
            self.rchash[hi] = idx;
        }
        let rcrec = &mut self.rcrecs[idx as usize];
        if pass == 1 {
            rcrec.len1 += 1;
        } else {
            rcrec.len2 += 1;
        }
        idx as usize
    }
}

fn xdl_prepare_ctx<'a>(
    pass: u32,
    buf: &'a [u8],
    narec: usize,
    xpp: &XpParam<'_>,
    cf: &mut XdlClassifier<'a>,
) -> XdFile<'a> {
    let mut recs = Vec::with_capacity(narec);
    let mut start = 0;
    while start < buf.len() {
        let (hav, size) = xdl_hash_record(&buf[start..], xpp.flags);
        let minimal_perfect_hash = cf.classify_record(pass, &buf[start..start + size], hav);
        recs.push(XRecord { start, size, minimal_perfect_hash });
        start += size;
    }
    let nrec = recs.len();
    XdFile {
        buf,
        recs,
        dstart: 0,
        dend: nrec as isize - 1,
        changed: vec![false; nrec + 2],
        reference_index: Vec::new(),
    }
}

fn xdl_clean_mmatch(action: &[Action], i: isize) -> bool {
    let (mut s, mut e) = (0, action.len() as isize - 1);

    // Limits the window that is examined during the similar-lines
    // scan. The loops below stops when action[i - r] == KEEP
    // (line that has no match), but there are corner cases where
    // the loop proceed all the way to the extremities by causing
    // huge performance penalties in case of big files.
    if i - s > XDL_SIMSCAN_WINDOW {
        s = i - XDL_SIMSCAN_WINDOW;
    }
    if e - i > XDL_SIMSCAN_WINDOW {
        e = i + XDL_SIMSCAN_WINDOW;
    }

    // Scans the lines before 'i' to find a run of lines that either
    // have no match (action[j] == DISCARD) or have multiple matches
    // (action[j] == INVESTIGATE). Note that we always call this
    // function with action[i] == INVESTIGATE, so the current line
    // (i) is already a multimatch line.
    let (mut rdis0, mut rpdis0) = (0, 1);
    for a in action[s as usize..i as usize].iter().rev() {
        match a {
            Action::Discard => rdis0 += 1,
            Action::Investigate => rpdis0 += 1,
            Action::Keep => break,
        }
    }
    // If the run before the line 'i' found only multimatch lines,
    // we return false and hence we don't make the current line (i)
    // discarded. We want to discard multimatch lines only when
    // they appear in the middle of runs with nomatch lines
    // (action[j] == DISCARD).
    if rdis0 == 0 {
        return false;
    }
    let (mut rdis1, mut rpdis1) = (0, 1);
    for a in &action[i as usize + 1..=e as usize] {
        match a {
            Action::Discard => rdis1 += 1,
            Action::Investigate => rpdis1 += 1,
            Action::Keep => break,
        }
    }
    // If the run after the line 'i' found only multimatch lines,
    // we return false and hence we don't make the current line (i)
    // discarded.
    if rdis1 == 0 {
        return false;
    }
    rdis1 += rdis0;
    rpdis1 += rpdis0;

    rpdis1 * XDL_KPDIS_RUN < rpdis1 + rdis1
}

/// Handles one side of `xdl_cleanup_records()`; `matches` returns the number
/// of occurrences of a class in the other file.
fn cleanup_side(xdf: &mut XdFile<'_>, need_min: bool, matches: impl Fn(usize) -> usize) {
    let off = xdf.dstart as usize;
    let end = (xdf.dend + 1) as usize;
    let mlim = if need_min {
        // i.e. infinity
        isize::MAX as usize
    } else {
        xdl_bogosqrt(xdf.recs.len() as u64).min(XDL_MAX_EQLIMIT) as usize
    };
    let action: Vec<Action> = xdf.recs[off..end]
        .iter()
        .map(|rec| match matches(rec.minimal_perfect_hash) {
            0 => Action::Discard,
            nm if nm < mlim => Action::Keep,
            _ => Action::Investigate,
        })
        .collect();

    // Use the temporary array to decide if changed[i] should remain
    // false, or become true.
    xdf.reference_index = Vec::with_capacity(action.len());
    for (i, &a) in action.iter().enumerate() {
        let discard = match a {
            Action::Discard => true,
            Action::Keep => false,
            Action::Investigate => xdl_clean_mmatch(&action, i as isize),
        };
        if discard {
            xdf.changed[i + off + 1] = true;
        } else {
            xdf.reference_index.push(i + off);
        }
    }
}

/// Try to reduce the problem complexity, discard records that have no
/// matches on the other file. Also, lines that have multiple matches
/// might be potentially discarded if they appear in a run of discardable.
fn xdl_cleanup_records(cf: &XdlClassifier<'_>, xdf1: &mut XdFile<'_>, xdf2: &mut XdFile<'_>) {
    let need_min = cf.flags & XDF_NEED_MINIMAL != 0;
    cleanup_side(xdf1, need_min, |mph| cf.rcrecs[mph].len2);
    cleanup_side(xdf2, need_min, |mph| cf.rcrecs[mph].len1);
}

/// Early trim initial and terminal matching records.
fn xdl_trim_ends(xdf1: &mut XdFile<'_>, xdf2: &mut XdFile<'_>) {
    let same = |(a, b): &(&XRecord, &XRecord)| a.minimal_perfect_hash == b.minimal_perfect_hash;
    let lim = xdf1.recs.len().min(xdf2.recs.len());

    let i = xdf1.recs.iter().zip(&xdf2.recs).take_while(same).count();
    xdf1.dstart = i as isize;
    xdf2.dstart = i as isize;

    let i = xdf1.recs.iter().rev().zip(xdf2.recs.iter().rev()).take(lim - i).take_while(same).count() as isize;
    xdf1.dend = xdf1.nrec() - i - 1;
    xdf2.dend = xdf2.nrec() - i - 1;
}

pub(super) fn xdl_prepare_env<'a>(mf1: &'a [u8], mf2: &'a [u8], xpp: &XpParam<'_>) -> XdfEnv<'a> {
    let alg = xdf_diff_alg(xpp.flags);

    // For histogram diff, we can afford a smaller sample size and
    // thus a poorer estimate of the number of lines, as the hash
    // table (rhash) won't be filled up/grown. The number of lines
    // (nrecs) will be updated correctly anyway by
    // xdl_prepare_ctx().
    let sample = if alg == XDF_HISTOGRAM_DIFF { XDL_GUESS_NLINES2 } else { XDL_GUESS_NLINES1 };

    let enl1 = xdl_guess_lines(mf1, sample) + 1;
    let enl2 = xdl_guess_lines(mf2, sample) + 1;

    let mut cf = XdlClassifier::new(enl1 + enl2 + 1, xpp.flags);
    let mut xdf1 = xdl_prepare_ctx(1, mf1, enl1, xpp, &mut cf);
    let mut xdf2 = xdl_prepare_ctx(2, mf2, enl2, xpp, &mut cf);

    if alg != XDF_PATIENCE_DIFF && alg != XDF_HISTOGRAM_DIFF {
        xdl_trim_ends(&mut xdf1, &mut xdf2);
        xdl_cleanup_records(&cf, &mut xdf1, &mut xdf2);
    }
    XdfEnv { xdf1, xdf2 }
}
