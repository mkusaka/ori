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

//! The Myers diff, change compaction and the diff entry points. Ported from
//! xdiff/xdiffi.c.

use super::xemit::{xdl_emit_diff, xdl_get_hunk};
use super::xhistogram::xdl_do_histogram_diff;
use super::xpatience::xdl_do_patience_diff;
use super::xprepare::xdl_prepare_env;
use super::xutils::{xdl_blankline, xdl_bogosqrt, xdl_fall_back_diff};
use super::{
    HunkFunc, XDF_DIFF_ALGORITHM_MASK, XDF_HISTOGRAM_DIFF, XDF_IGNORE_BLANK_LINES, XDF_INDENT_HEURISTIC,
    XDF_NEED_MINIMAL, XDF_PATIENCE_DIFF, XdChange, XdEmitCb, XdEmitConf, XdFile, XdfEnv, XdiffError, XpParam,
    xdf_diff_alg,
};
use crate::ctype::isspace;

const XDL_MAX_COST_MIN: isize = 256;
const XDL_HEUR_MIN_COST: isize = 256;
const XDL_LINE_MAX: isize = isize::MAX;
const XDL_SNAKE_CNT: isize = 20;
const XDL_K_HEUR: isize = 4;

/// `xdpsplit_t`
struct Split {
    i1: isize,
    i2: isize,
    min_lo: bool,
    min_hi: bool,
}

/// One K vector, indexed by possibly negative diagonal numbers.
struct Diags<'k> {
    v: &'k mut [isize],
    base: isize,
}

impl std::ops::Index<isize> for Diags<'_> {
    type Output = isize;
    fn index(&self, d: isize) -> &isize {
        &self.v[(d + self.base) as usize]
    }
}

impl std::ops::IndexMut<isize> for Diags<'_> {
    fn index_mut(&mut self, d: isize) -> &mut isize {
        &mut self.v[(d + self.base) as usize]
    }
}

/// The state shared by the recursive calls: the hashes of the lines left
/// after `xdl_cleanup_records()` (`get_hash()`), the K vectors and
/// `xdalgoenv_t`.
struct Myers<'k> {
    ha1: Vec<usize>,
    ha2: Vec<usize>,
    kvdf: Diags<'k>,
    kvdb: Diags<'k>,
    mxcost: isize,
}

impl Myers<'_> {
    fn same(&self, i1: isize, i2: isize) -> bool {
        self.ha1[i1 as usize] == self.ha2[i2 as usize]
    }

    /// See "An O(ND) Difference Algorithm and its Variations", by Eugene Myers.
    /// Basically considers a "box" (off1, off2, lim1, lim2) and scan from both
    /// the forward diagonal starting from (off1, off2) and the backward diagonal
    /// starting from (lim1, lim2). If the K values on the same diagonal crosses
    /// returns the furthest point of reach. We might encounter expensive edge cases
    /// using this algorithm, so a little bit of heuristic is needed to cut the
    /// search and to return a suboptimal point.
    fn split(&mut self, off1: isize, lim1: isize, off2: isize, lim2: isize, need_min: bool) -> Split {
        let (dmin, dmax) = (off1 - lim2, lim1 - off2);
        let (fmid, bmid) = (off1 - off2, lim1 - lim2);
        let odd = (fmid - bmid) & 1 != 0;
        let (mut fmin, mut fmax) = (fmid, fmid);
        let (mut bmin, mut bmax) = (bmid, bmid);

        // Set initial diagonal values for both forward and backward path.
        self.kvdf[fmid] = off1;
        self.kvdb[bmid] = lim1;

        let mut ec = 1;
        loop {
            let mut got_snake = false;

            // We need to extend the diagonal "domain" by one. If the next
            // values exits the box boundaries we need to change it in the
            // opposite direction because (max - min) must be a power of
            // two.
            //
            // Also we initialize the external K value to -1 so that we can
            // avoid extra conditions in the check inside the core loop.
            if fmin > dmin {
                fmin -= 1;
                self.kvdf[fmin - 1] = -1;
            } else {
                fmin += 1;
            }
            if fmax < dmax {
                fmax += 1;
                self.kvdf[fmax + 1] = -1;
            } else {
                fmax -= 1;
            }

            let mut d = fmax;
            while d >= fmin {
                let (below, above) = (self.kvdf[d - 1], self.kvdf[d + 1]);
                let mut i1 = if below >= above { below + 1 } else { above };
                let prev1 = i1;
                let mut i2 = i1 - d;
                while i1 < lim1 && i2 < lim2 && self.same(i1, i2) {
                    i1 += 1;
                    i2 += 1;
                }
                if i1 - prev1 > XDL_SNAKE_CNT {
                    got_snake = true;
                }
                self.kvdf[d] = i1;
                if odd && bmin <= d && d <= bmax && self.kvdb[d] <= i1 {
                    return Split { i1, i2, min_lo: true, min_hi: true };
                }
                d -= 2;
            }

            // As above, for the backward path.
            if bmin > dmin {
                bmin -= 1;
                self.kvdb[bmin - 1] = XDL_LINE_MAX;
            } else {
                bmin += 1;
            }
            if bmax < dmax {
                bmax += 1;
                self.kvdb[bmax + 1] = XDL_LINE_MAX;
            } else {
                bmax -= 1;
            }

            let mut d = bmax;
            while d >= bmin {
                let (below, above) = (self.kvdb[d - 1], self.kvdb[d + 1]);
                let mut i1 = if below < above { below } else { above - 1 };
                let prev1 = i1;
                let mut i2 = i1 - d;
                while i1 > off1 && i2 > off2 && self.same(i1 - 1, i2 - 1) {
                    i1 -= 1;
                    i2 -= 1;
                }
                if prev1 - i1 > XDL_SNAKE_CNT {
                    got_snake = true;
                }
                self.kvdb[d] = i1;
                if !odd && fmin <= d && d <= fmax && i1 <= self.kvdf[d] {
                    return Split { i1, i2, min_lo: true, min_hi: true };
                }
                d -= 2;
            }

            if need_min {
                ec += 1;
                continue;
            }

            // If the edit cost is above the heuristic trigger and if
            // we got a good snake, we sample current diagonals to see
            // if some of them have reached an "interesting" path. Our
            // measure is a function of the distance from the diagonal
            // corner (i1 + i2) penalized with the distance from the
            // mid diagonal itself. If this value is above the current
            // edit cost times a magic factor (XDL_K_HEUR) we consider
            // it interesting.
            if got_snake && ec > XDL_HEUR_MIN_COST {
                let (mut best, mut spl) = (0, None);
                let mut d = fmax;
                while d >= fmin {
                    let dd = (d - fmid).abs();
                    let i1 = self.kvdf[d];
                    let i2 = i1 - d;
                    let v = (i1 - off1) + (i2 - off2) - dd;

                    if v > XDL_K_HEUR * ec
                        && v > best
                        && off1 + XDL_SNAKE_CNT <= i1
                        && i1 < lim1
                        && off2 + XDL_SNAKE_CNT <= i2
                        && i2 < lim2
                        && (1..=XDL_SNAKE_CNT).all(|k| self.same(i1 - k, i2 - k))
                    {
                        best = v;
                        spl = Some(Split { i1, i2, min_lo: true, min_hi: false });
                    }
                    d -= 2;
                }
                if let Some(spl) = spl {
                    return spl;
                }

                let mut d = bmax;
                while d >= bmin {
                    let dd = (d - bmid).abs();
                    let i1 = self.kvdb[d];
                    let i2 = i1 - d;
                    let v = (lim1 - i1) + (lim2 - i2) - dd;

                    if v > XDL_K_HEUR * ec
                        && v > best
                        && off1 < i1
                        && i1 <= lim1 - XDL_SNAKE_CNT
                        && off2 < i2
                        && i2 <= lim2 - XDL_SNAKE_CNT
                        && (0..XDL_SNAKE_CNT).all(|k| self.same(i1 + k, i2 + k))
                    {
                        best = v;
                        spl = Some(Split { i1, i2, min_lo: false, min_hi: true });
                    }
                    d -= 2;
                }
                if let Some(spl) = spl {
                    return spl;
                }
            }

            // Enough is enough. We spent too much time here and now we
            // collect the furthest reaching path using the (i1 + i2)
            // measure.
            if ec >= self.mxcost {
                let (mut fbest, mut fbest1) = (-1, -1);
                let mut d = fmax;
                while d >= fmin {
                    let mut i1 = self.kvdf[d].min(lim1);
                    let mut i2 = i1 - d;
                    if lim2 < i2 {
                        i1 = lim2 + d;
                        i2 = lim2;
                    }
                    if fbest < i1 + i2 {
                        fbest = i1 + i2;
                        fbest1 = i1;
                    }
                    d -= 2;
                }

                let (mut bbest, mut bbest1) = (XDL_LINE_MAX, XDL_LINE_MAX);
                let mut d = bmax;
                while d >= bmin {
                    let mut i1 = self.kvdb[d].max(off1);
                    let mut i2 = i1 - d;
                    if i2 < off2 {
                        i1 = off2 + d;
                        i2 = off2;
                    }
                    if i1 + i2 < bbest {
                        bbest = i1 + i2;
                        bbest1 = i1;
                    }
                    d -= 2;
                }

                return if (lim1 + lim2) - bbest < fbest - (off1 + off2) {
                    Split { i1: fbest1, i2: fbest - fbest1, min_lo: true, min_hi: false }
                } else {
                    Split { i1: bbest1, i2: bbest - bbest1, min_lo: false, min_hi: true }
                };
            }
            ec += 1;
        }
    }

    /// Rule: "Divide et Impera" (divide & conquer). Recursively split the box in
    /// sub-boxes by calling the box splitting function. Note that the real job
    /// (marking changed lines) is done in the two boundary reaching checks.
    fn recs_cmp(
        &mut self,
        xdf1: &mut XdFile<'_>,
        mut off1: isize,
        mut lim1: isize,
        xdf2: &mut XdFile<'_>,
        mut off2: isize,
        mut lim2: isize,
        mut need_min: bool,
    ) {
        loop {
            // Shrink the box by walking through each diagonal snake (SW and NE).
            while off1 < lim1 && off2 < lim2 && self.same(off1, off2) {
                off1 += 1;
                off2 += 1;
            }
            while off1 < lim1 && off2 < lim2 && self.same(lim1 - 1, lim2 - 1) {
                lim1 -= 1;
                lim2 -= 1;
            }

            // If one dimension is empty, then all records on the other one must
            // be obviously changed.
            if off1 == lim1 {
                for i in off2..lim2 {
                    xdf2.set_changed(xdf2.reference_index[i as usize] as isize, true);
                }
                return;
            }
            if off2 == lim2 {
                for i in off1..lim1 {
                    xdf1.set_changed(xdf1.reference_index[i as usize] as isize, true);
                }
                return;
            }

            // Divide ...
            let spl = self.split(off1, lim1, off2, lim2, need_min);
            // ... et Impera.
            self.recs_cmp(xdf1, off1, spl.i1, xdf2, off2, spl.i2, spl.min_lo);
            off1 = spl.i1;
            off2 = spl.i2;
            need_min = spl.min_hi;
        }
    }
}

pub(super) fn xdl_do_diff<'a>(mf1: &'a [u8], mf2: &'a [u8], xpp: &XpParam<'_>) -> Result<XdfEnv<'a>, XdiffError> {
    let mut xe = xdl_prepare_env(mf1, mf2, xpp);

    match xdf_diff_alg(xpp.flags) {
        XDF_PATIENCE_DIFF => {
            xdl_do_patience_diff(xpp, &mut xe)?;
            return Ok(xe);
        }
        XDF_HISTOGRAM_DIFF => {
            xdl_do_histogram_diff(xpp, &mut xe)?;
            return Ok(xe);
        }
        _ => {}
    }

    // Allocate and setup K vectors to be used by the differential
    // algorithm.
    //
    // One is to store the forward path and one to store the backward path.
    let (nreff1, nreff2) = (xe.xdf1.reference_index.len(), xe.xdf2.reference_index.len());
    let ndiags = nreff1 + nreff2 + 3;
    let mut kvd = vec![0; 2 * ndiags + 2];
    let (kvdf, kvdb) = kvd.split_at_mut(ndiags);
    let base = nreff2 as isize + 1;
    let hashes =
        |xdf: &XdFile<'_>| -> Vec<usize> { xdf.reference_index.iter().map(|&i| xdf.mph(i as isize)).collect() };

    let mut myers = Myers {
        ha1: hashes(&xe.xdf1),
        ha2: hashes(&xe.xdf2),
        kvdf: Diags { v: kvdf, base },
        kvdb: Diags { v: kvdb, base },
        mxcost: (xdl_bogosqrt(ndiags as u64) as isize).max(XDL_MAX_COST_MIN),
    };
    let need_min = xpp.flags & XDF_NEED_MINIMAL != 0;
    myers.recs_cmp(&mut xe.xdf1, 0, nreff1 as isize, &mut xe.xdf2, 0, nreff2 as isize, need_min);
    Ok(xe)
}

/// If a line is indented more than this, get_indent() just returns this value.
/// This avoids having to do absurd amounts of work for data that are not
/// human-readable text, and also ensures that the output of get_indent fits
/// within an int.
const MAX_INDENT: i32 = 200;

/// Return the amount of indentation of the specified line, treating TAB as 8
/// columns. Return -1 if line is empty or contains only whitespace. Clamp the
/// output value at MAX_INDENT.
fn get_indent(line: &[u8]) -> i32 {
    let mut ret = 0;

    for &c in line {
        if !isspace(c) {
            return ret;
        } else if c == b' ' {
            ret += 1;
        } else if c == b'\t' {
            ret += 8 - ret % 8;
        }
        // ignore other whitespace characters

        if ret >= MAX_INDENT {
            return MAX_INDENT;
        }
    }

    // The line contains only whitespace.
    -1
}

/// If more than this number of consecutive blank rows are found, just return
/// this value. This avoids requiring O(N^2) work for pathological cases, and
/// also ensures that the output of score_split fits in an int.
const MAX_BLANKS: i32 = 20;

/// Characteristics measured about a hypothetical split position.
struct SplitMeasurement {
    /// Is the split at the end of the file (aside from any blank lines)?
    end_of_file: bool,
    /// How much is the line immediately following the split indented (or -1
    /// if the line is blank):
    indent: i32,
    /// How many consecutive lines above the split are blank?
    pre_blank: i32,
    /// How much is the nearest non-blank line above the split indented (or
    /// -1 if there is no such line)?
    pre_indent: i32,
    /// How many lines after the line following the split are blank?
    post_blank: i32,
    /// How much is the nearest non-blank line after the line following the
    /// split indented (or -1 if there is no such line)?
    post_indent: i32,
}

#[derive(Clone, Copy, Default)]
struct SplitScore {
    /// The effective indent of this split (smaller is preferred).
    effective_indent: i32,
    /// Penalty for this split (smaller is preferred).
    penalty: i32,
}

/// Counts blank lines up to the first line with text and returns that line's
/// indentation as well.
fn measure_blanks(xdf: &XdFile<'_>, lines: impl Iterator<Item = isize>) -> (i32, i32) {
    let mut blank = 0;
    for i in lines {
        let indent = get_indent(xdf.line(i));
        if indent != -1 {
            return (blank, indent);
        }
        blank += 1;
        if blank == MAX_BLANKS {
            return (blank, 0);
        }
    }
    (blank, -1)
}

/// Returns information about a hypothetical split of xdf above line split.
fn measure_split(xdf: &XdFile<'_>, split: isize) -> SplitMeasurement {
    let end_of_file = split >= xdf.nrec();
    let (pre_blank, pre_indent) = measure_blanks(xdf, (0..split).rev());
    let (post_blank, post_indent) = measure_blanks(xdf, split + 1..xdf.nrec());
    SplitMeasurement {
        end_of_file,
        indent: if end_of_file { -1 } else { get_indent(xdf.line(split)) },
        pre_blank,
        pre_indent,
        post_blank,
        post_indent,
    }
}

// The empirically-determined weight factors used by score_split() below.
// Larger values means that the position is a less favorable place to split.
//
// Note that scores are only ever compared against each other, so multiplying
// all of these weight/penalty values by the same factor wouldn't change the
// heuristic's behavior. Still, we need to set that arbitrary scale *somehow*.
// In practice, these numbers are chosen to be large enough that they can be
// adjusted relative to each other with sufficient precision despite using
// integer math.

/// Penalty if there are no non-blank lines before the split
const START_OF_FILE_PENALTY: i32 = 1;

/// Penalty if there are no non-blank lines after the split
const END_OF_FILE_PENALTY: i32 = 21;

/// Multiplier for the number of blank lines around the split
const TOTAL_BLANK_WEIGHT: i32 = -30;

/// Multiplier for the number of blank lines after the split
const POST_BLANK_WEIGHT: i32 = 6;

/// Penalties applied if the line is indented more than its predecessor
const RELATIVE_INDENT_PENALTY: i32 = -4;
const RELATIVE_INDENT_WITH_BLANK_PENALTY: i32 = 10;

/// Penalties applied if the line is indented less than both its predecessor and
/// its successor
const RELATIVE_OUTDENT_PENALTY: i32 = 24;
const RELATIVE_OUTDENT_WITH_BLANK_PENALTY: i32 = 17;

/// Penalties applied if the line is indented less than its predecessor but not
/// less than its successor
const RELATIVE_DEDENT_PENALTY: i32 = 23;
const RELATIVE_DEDENT_WITH_BLANK_PENALTY: i32 = 17;

/// We only consider whether the sum of the effective indents for splits are
/// less than (-1), equal to (0), or greater than (+1) each other. The resulting
/// value is multiplied by the following weight and combined with the penalty to
/// determine the better of two scores.
const INDENT_WEIGHT: i32 = 60;

/// How far do we slide a hunk at most?
const INDENT_HEURISTIC_MAX_SLIDING: isize = 100;

/// Compute a badness score for the hypothetical split whose measurements are
/// stored in m. The weight factors were determined empirically using the tools
/// and corpus described in
///
/// <https://github.com/mhagger/diff-slider-tools>
///
/// Also see that project if you want to improve the weights based on, for
/// example, a larger or more diverse corpus.
fn score_add_split(m: &SplitMeasurement, s: &mut SplitScore) {
    if m.pre_indent == -1 && m.pre_blank == 0 {
        s.penalty += START_OF_FILE_PENALTY;
    }

    if m.end_of_file {
        s.penalty += END_OF_FILE_PENALTY;
    }

    // Set post_blank to the number of blank lines following the split,
    // including the line immediately after the split:
    let post_blank = if m.indent == -1 { 1 + m.post_blank } else { 0 };
    let total_blank = m.pre_blank + post_blank;

    // Penalties based on nearby blank lines:
    s.penalty += TOTAL_BLANK_WEIGHT * total_blank;
    s.penalty += POST_BLANK_WEIGHT * post_blank;

    let indent = if m.indent != -1 { m.indent } else { m.post_indent };
    let any_blanks = total_blank != 0;

    // Note that the effective indent is -1 at the end of the file:
    s.effective_indent += indent;

    if indent == -1 || m.pre_indent == -1 {
        // No additional adjustments needed.
    } else if indent > m.pre_indent {
        // The line is indented more than its predecessor.
        s.penalty += if any_blanks { RELATIVE_INDENT_WITH_BLANK_PENALTY } else { RELATIVE_INDENT_PENALTY };
    } else if indent == m.pre_indent {
        // The line has the same indentation level as its predecessor.
        // No additional adjustments needed.
    } else if m.post_indent != -1 && m.post_indent > indent {
        // The line is indented less than its predecessor. It could be
        // the block terminator of the previous block, but it could
        // also be the start of a new block (e.g., an "else" block, or
        // maybe the previous block didn't have a block terminator).
        // Try to distinguish those cases based on what comes next:
        //
        // The following line is indented more. So it is likely
        // that this line is the start of a block.
        s.penalty += if any_blanks { RELATIVE_OUTDENT_WITH_BLANK_PENALTY } else { RELATIVE_OUTDENT_PENALTY };
    } else {
        // That was probably the end of a block.
        s.penalty += if any_blanks { RELATIVE_DEDENT_WITH_BLANK_PENALTY } else { RELATIVE_DEDENT_PENALTY };
    }
}

fn score_cmp(s1: &SplitScore, s2: &SplitScore) -> i32 {
    // -1 if s1.effective_indent < s2->effective_indent, etc.
    let cmp_indents = s1.effective_indent.cmp(&s2.effective_indent) as i32;

    INDENT_WEIGHT * cmp_indents + (s1.penalty - s2.penalty)
}

/// Represent a group of changed lines in an xdfile_t (i.e., a contiguous group
/// of lines that was inserted or deleted from the corresponding version of the
/// file). We consider there to be such a group at the beginning of the file, at
/// the end of the file, and between any two unchanged lines, though most such
/// groups will usually be empty.
///
/// If the first line in a group is equal to the line following the group, then
/// the group can be slid down. Similarly, if the last line in a group is equal
/// to the line preceding the group, then the group can be slid up. See
/// slide_down() and slide_up().
///
/// Note that loops that are testing for changed lines do not need index
/// bounding since the array is prepared with a false at position -1 and N.
#[derive(Clone, Copy, PartialEq)]
struct Group {
    /// The index of the first changed line in the group, or the index of
    /// the unchanged line above which the (empty) group is located.
    start: isize,
    /// The index of the first unchanged line after the group. For an empty
    /// group, end is equal to start.
    end: isize,
}

impl Group {
    /// The first group in xdf.
    fn first(xdf: &XdFile<'_>) -> Group {
        let mut g = Group { start: 0, end: 0 };
        while xdf.is_changed(g.end) {
            g.end += 1;
        }
        g
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// Move to the next (possibly empty) group in xdf and return true. If
    /// already at the end of the file, do nothing and return false.
    fn next(&mut self, xdf: &XdFile<'_>) -> bool {
        if self.end == xdf.nrec() {
            return false;
        }
        self.start = self.end + 1;
        self.end = self.start;
        while xdf.is_changed(self.end) {
            self.end += 1;
        }
        true
    }

    /// Move to the previous (possibly empty) group in xdf and return true.
    /// If already at the beginning of the file, do nothing and return false.
    fn previous(&mut self, xdf: &XdFile<'_>) -> bool {
        if self.start == 0 {
            return false;
        }
        self.end = self.start - 1;
        self.start = self.end;
        while xdf.is_changed(self.start - 1) {
            self.start -= 1;
        }
        true
    }

    /// If the group can be slid toward the end of the file, do so, and if it
    /// bumps into a following group, expand this group to include it. Return
    /// whether the group was slid.
    fn slide_down(&mut self, xdf: &mut XdFile<'_>) -> bool {
        if self.end >= xdf.nrec() || xdf.mph(self.start) != xdf.mph(self.end) {
            return false;
        }
        xdf.set_changed(self.start, false);
        self.start += 1;
        xdf.set_changed(self.end, true);
        self.end += 1;
        while xdf.is_changed(self.end) {
            self.end += 1;
        }
        true
    }

    /// If the group can be slid toward the beginning of the file, do so, and
    /// if it bumps into a previous group, expand this group to include it.
    /// Return whether the group was slid.
    fn slide_up(&mut self, xdf: &mut XdFile<'_>) -> bool {
        if self.start <= 0 || xdf.mph(self.start - 1) != xdf.mph(self.end - 1) {
            return false;
        }
        self.start -= 1;
        xdf.set_changed(self.start, true);
        self.end -= 1;
        xdf.set_changed(self.end, false);
        while xdf.is_changed(self.start - 1) {
            self.start -= 1;
        }
        true
    }
}

/// Move back and forward change groups for a consistent and pretty diff output.
/// This also helps in finding joinable change groups and reducing the diff
/// size.
pub(super) fn xdl_change_compact<'a>(
    xdf: &mut XdFile<'a>,
    xdfo: &mut XdFile<'a>,
    flags: u64,
) -> Result<(), XdiffError> {
    let mut g = Group::first(xdf);
    let mut go = Group::first(xdfo);

    loop {
        // If the group is empty in the to-be-compacted file, skip it:
        if !g.is_empty() {
            compact_group(xdf, xdfo, &mut g, &mut go, flags)?;
        }

        // Move past the just-processed group:
        if !g.next(xdf) {
            break;
        }
        if !go.next(xdfo) {
            BUG!("group sync broken moving to next group");
        }
    }

    if go.next(xdfo) {
        BUG!("group sync broken at end of file");
    }
    Ok(())
}

fn compact_group<'a>(
    xdf: &mut XdFile<'a>,
    xdfo: &mut XdFile<'a>,
    g: &mut Group,
    go: &mut Group,
    flags: u64,
) -> Result<(), XdiffError> {
    let g_orig = *g;
    let mut groupsize;
    let mut earliest_end;
    let mut end_matching_other;

    // Now shift the change up and then down as far as possible in
    // each direction. If it bumps into any other changes, merge
    // them and restart the process.
    loop {
        groupsize = g.end - g.start;

        // Keep track of the last "end" index that causes this
        // group to align with a group of changed lines in the
        // other file. -1 indicates that we haven't found such
        // a match yet:
        end_matching_other = -1;

        // Shift the group backward as much as possible:
        while g.slide_up(xdf) {
            if !go.previous(xdfo) {
                BUG!("group sync broken sliding up");
            }
        }

        // This is this highest that this group can be shifted.
        // Record its end index:
        earliest_end = g.end;

        if !go.is_empty() {
            end_matching_other = g.end;
        }

        // Now shift the group forward as far as possible:
        while g.slide_down(xdf) {
            if !go.next(xdfo) {
                BUG!("group sync broken sliding down");
            }

            if !go.is_empty() {
                end_matching_other = g.end;
            }
        }
        if groupsize == g.end - g.start {
            break;
        }
    }

    // If the group can be shifted, then we can possibly use this
    // freedom to produce a more intuitive diff.
    //
    // The group is currently shifted as far down as possible, so
    // the heuristics below only have to handle upwards shifts.
    if g.end == earliest_end {
        // no shifting was possible
    } else if end_matching_other != -1 {
        // Move the possibly merged group of changes back to
        // line up with the last group of changes from the
        // other file that it can align with. This avoids breaking
        // a single change into a separate addition/deletion.
        while go.is_empty() {
            if !g.slide_up(xdf) {
                BUG!("match disappeared");
            }
            if !go.previous(xdfo) {
                BUG!("group sync broken sliding to match");
            }
        }
    } else if flags & XDF_INDENT_HEURISTIC != 0 {
        // Indent heuristic: a group of pure add/delete lines
        // implies two splits, one between the end of the
        // "before" context and the start of the group, and
        // another between the end of the group and the
        // beginning of the "after" context. Some splits are
        // aesthetically better and some are worse. We compute
        // a badness "score" for each split, and add the scores
        // for the two splits to define a "score" for each
        // position that the group can be shifted to. Then we
        // pick the shift with the lowest score.
        let first = earliest_end.max(g.end - groupsize - 1).max(g.end - INDENT_HEURISTIC_MAX_SLIDING);
        let mut best: Option<(isize, SplitScore)> = None;
        for shift in first..=g.end {
            let mut score = SplitScore::default();
            score_add_split(&measure_split(xdf, shift), &mut score);
            score_add_split(&measure_split(xdf, shift - groupsize), &mut score);
            if best.as_ref().is_none_or(|(_, best_score)| score_cmp(&score, best_score) <= 0) {
                best = Some((shift, score));
            }
        }
        let best_shift = best.map_or(-1, |(shift, _)| shift);

        while g.end > best_shift {
            if !g.slide_up(xdf) {
                BUG!("best shift unreached");
            }
            if !go.previous(xdfo) {
                BUG!("group sync broken sliding to blank line");
            }
        }
    }

    // If we merged change groups during shifting, the new
    // combined group could now have matching lines in both files,
    // even if the original separate groups did not. Re-diff the
    // new group to find these matching lines to mark them as
    // unchanged.
    //
    // Only do this if the corresponding group in the other file is
    // non-empty, as it's trivial otherwise.
    //
    // Only do this for histogram diff as its LCS algorithm allows
    // for this scenario. In contrast, patience diff finds LCS
    // of unique lines that groups cannot be shifted across.
    // Myer's diff (standalone or used as fall-back in patience
    // diff) already finds minimal edits so it is not possible for
    // shifted groups to result in a smaller diff. (Without
    // XDF_NEED_MINIMAL, Myer's isn't technically guaranteed to be
    // minimal, but it should be so most of the time)
    if !go.is_empty() && xdf_diff_alg(flags) == XDF_HISTOGRAM_DIFF && *g != g_orig {
        let xpp = XpParam { flags: flags & !XDF_DIFF_ALGORITHM_MASK, ..Default::default() };
        xdl_fall_back_diff(xdf, xdfo, &xpp, g.start + 1, g.end - g.start, go.start + 1, go.end - go.start)?;
    }
    Ok(())
}

/// Trivial. Collects "groups" of changes and creates an edit script.
pub(super) fn xdl_build_script(xe: &XdfEnv<'_>) -> Vec<XdChange> {
    let mut xscr = Vec::new();
    let (mut i1, mut i2) = (xe.xdf1.nrec(), xe.xdf2.nrec());

    while i1 >= 0 || i2 >= 0 {
        if xe.xdf1.is_changed(i1 - 1) || xe.xdf2.is_changed(i2 - 1) {
            let (l1, l2) = (i1, i2);
            while xe.xdf1.is_changed(i1 - 1) {
                i1 -= 1;
            }
            while xe.xdf2.is_changed(i2 - 1) {
                i2 -= 1;
            }
            xscr.push(XdChange { i1, i2, chg1: l1 - i1, chg2: l2 - i2, ignore: false });
        }
        i1 -= 1;
        i2 -= 1;
    }
    xscr.reverse();
    xscr
}

fn xdl_call_hunk_func(
    xscr: &[XdChange],
    xecfg: &XdEmitConf<'_>,
    hunk_func: &mut HunkFunc<'_>,
) -> Result<(), XdiffError> {
    let mut next = 0;
    while let Some((first, last)) = xdl_get_hunk(xscr, next, xecfg) {
        let (xch, xche) = (&xscr[first], &xscr[last]);
        if hunk_func(
            xch.i1 as i64,
            (xche.i1 + xche.chg1 - xch.i1) as i64,
            xch.i2 as i64,
            (xche.i2 + xche.chg2 - xch.i2) as i64,
        ) < 0
        {
            return Err(XdiffError);
        }
        next = last + 1;
    }
    Ok(())
}

/// Whether `pred` holds for every line the change removes or adds.
fn all_lines(xch: &XdChange, xe: &XdfEnv<'_>, pred: impl Fn(&[u8]) -> bool) -> bool {
    (xch.i1..xch.i1 + xch.chg1).all(|i| pred(xe.xdf1.line(i)))
        && (xch.i2..xch.i2 + xch.chg2).all(|i| pred(xe.xdf2.line(i)))
}

fn xdl_mark_ignorable_lines(xscr: &mut [XdChange], xe: &XdfEnv<'_>, flags: u64) {
    for xch in xscr {
        xch.ignore = all_lines(xch, xe, |line| xdl_blankline(line, flags));
    }
}

fn xdl_mark_ignorable_regex(xscr: &mut [XdChange], xe: &XdfEnv<'_>, xpp: &XpParam<'_>) {
    for xch in xscr {
        // Do not override --ignore-blank-lines.
        if !xch.ignore {
            xch.ignore = all_lines(xch, xe, |line| xpp.ignore_regex.iter().any(|re| re.is_match(line)));
        }
    }
}

fn prepare_script<'a>(
    mf1: &'a [u8],
    mf2: &'a [u8],
    xpp: &XpParam<'_>,
) -> Result<(XdfEnv<'a>, Vec<XdChange>), XdiffError> {
    let mut xe = xdl_do_diff(mf1, mf2, xpp)?;
    let mut xscr = xdl_compact_and_build_script(&mut xe, xpp.flags)?;
    if xpp.flags & XDF_IGNORE_BLANK_LINES != 0 {
        xdl_mark_ignorable_lines(&mut xscr, &xe, xpp.flags);
    }
    if !xpp.ignore_regex.is_empty() {
        xdl_mark_ignorable_regex(&mut xscr, &xe, xpp);
    }
    Ok((xe, xscr))
}

/// The steps every caller of `xdl_do_diff()` performs on its result.
pub(super) fn xdl_compact_and_build_script(xe: &mut XdfEnv<'_>, flags: u64) -> Result<Vec<XdChange>, XdiffError> {
    xdl_change_compact(&mut xe.xdf1, &mut xe.xdf2, flags)?;
    xdl_change_compact(&mut xe.xdf2, &mut xe.xdf1, flags)?;
    Ok(xdl_build_script(xe))
}

/// Emits the differences between `mf1` and `mf2` through `ecb`.
pub fn xdl_diff(
    mf1: &[u8],
    mf2: &[u8],
    xpp: &XpParam<'_>,
    xecfg: &XdEmitConf<'_>,
    ecb: &mut dyn XdEmitCb,
) -> Result<(), XdiffError> {
    let (xe, xscr) = prepare_script(mf1, mf2, xpp)?;
    xdl_emit_diff(&xe, &xscr, ecb, xecfg)
}

/// `xdl_diff()` with `xecfg->hunk_func` set: reports line ranges only.
pub fn xdl_diff_hunks(
    mf1: &[u8],
    mf2: &[u8],
    xpp: &XpParam<'_>,
    xecfg: &XdEmitConf<'_>,
    hunk_func: &mut HunkFunc<'_>,
) -> Result<(), XdiffError> {
    let (_, xscr) = prepare_script(mf1, mf2, xpp)?;
    xdl_call_hunk_func(&xscr, xecfg, hunk_func)
}
