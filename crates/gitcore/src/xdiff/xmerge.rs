/*
 *  LibXDiff by Davide Libenzi ( File Differential Library )
 *  Copyright (C) 2003-2006 Davide Libenzi, Johannes E. Schindelin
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

//! Three-way file merge. Ported from xdiff/xmerge.c.

use super::xdiffi::{xdl_compact_and_build_script, xdl_do_diff};
use super::xutils::xdl_recmatch;
use super::{
    DEFAULT_CONFLICT_MARKER_SIZE, XDL_MERGE_DIFF3, XDL_MERGE_EAGER, XDL_MERGE_MINIMAL, XDL_MERGE_ZEALOUS,
    XDL_MERGE_ZEALOUS_DIFF3, XRecord, XdChange, XdFile, XdfEnv, XdiffError, XmParam, XpParam,
};
use crate::ctype::isalnum;

/// The outcome of [`xdl_merge`].
#[derive(Debug, PartialEq, Eq)]
pub struct MergeResult {
    /// Number of conflicts left in `buf`.
    pub conflicts: i32,
    pub buf: Vec<u8>,
}

/// `xdmerge_t`
struct XdMerge {
    /// 0 = conflict,
    /// 1 = no conflict, take first,
    /// 2 = no conflict, take second.
    /// 3 = no conflict, take both.
    mode: i32,
    /// These point at the respective postimages.  E.g. <i1,chg1> is
    /// how side #1 wants to change the common ancestor; if there is no
    /// overlap, lines before i1 in the postimage of side #1 appear
    /// in the merge result as a region touched by neither side.
    i1: isize,
    i2: isize,
    chg1: isize,
    chg2: isize,
    /// These point at the preimage; of course there is just one
    /// preimage, that is from the shared common ancestor.
    i0: isize,
    chg0: isize,
}

fn xdl_append_merge(
    changes: &mut Vec<XdMerge>,
    mode: i32,
    i0: isize,
    chg0: isize,
    i1: isize,
    chg1: isize,
    i2: isize,
    chg2: isize,
) {
    if let Some(m) = changes.last_mut() {
        if i1 <= m.i1 + m.chg1 || i2 <= m.i2 + m.chg2 {
            if mode != m.mode {
                m.mode = 0;
            }
            m.chg0 = i0 + chg0 - m.i0;
            m.chg1 = i1 + chg1 - m.i1;
            m.chg2 = i2 + chg2 - m.i2;
            return;
        }
    }
    changes.push(XdMerge { mode, i1, i2, chg1, chg2, i0, chg0 });
}

/// Whether `line_count` lines of both postimages match.
fn xdl_merge_cmp_lines(
    xe1: &XdfEnv<'_>,
    i1: isize,
    xe2: &XdfEnv<'_>,
    i2: isize,
    line_count: isize,
    flags: u64,
) -> bool {
    (0..line_count).all(|i| xdl_recmatch(xe1.xdf2.line(i1 + i), xe2.xdf2.line(i2 + i), flags))
}

fn add_nl(dest: &mut Vec<u8>, needs_cr: bool) {
    if needs_cr {
        dest.push(b'\r');
    }
    dest.push(b'\n');
}

/// `xdl_recs_copy()` and, for `xdf1`, `xdl_orig_copy()`
fn xdl_recs_copy(xdf: &XdFile<'_>, i: isize, count: isize, needs_cr: bool, complete: bool, dest: &mut Vec<u8>) {
    if count < 1 {
        return;
    }
    let lines = xdf.lines(i, count);
    dest.extend_from_slice(lines);
    if complete && lines.last() != Some(&b'\n') {
        add_nl(dest, needs_cr);
    }
}

/// Returns whether the i'th line ends in CR/LF rather than LF-only (if it is
/// the last line and has no eol, the preceding line, if any), and `None` if
/// the line ending cannot be determined.
fn is_eol_crlf(file: &XdFile<'_>, i: isize) -> Option<bool> {
    let ends_in_crlf = |XRecord { start, size, .. }: XRecord| size > 1 && file.buf[start + size - 2] == b'\r';

    if i < file.nrec() - 1 {
        // All lines before the last *must* end in LF
        return Some(ends_in_crlf(file.recs[i as usize]));
    }
    if file.recs.is_empty() {
        // Cannot determine eol style from empty file
        return None;
    }
    if file.line(i).last() == Some(&b'\n') {
        // Last line; ends in LF; Is it CR/LF?
        return Some(ends_in_crlf(file.recs[i as usize]));
    }
    if i == 0 {
        // The only line has no eol
        return None;
    }
    // Determine eol from second-to-last line
    Some(ends_in_crlf(file.recs[i as usize - 1]))
}

fn is_cr_needed(xe1: &XdfEnv<'_>, xe2: &XdfEnv<'_>, m: &XdMerge) -> bool {
    // Match post-images' preceding, or first, lines' end-of-line style
    let mut needs_cr = is_eol_crlf(&xe1.xdf2, if m.i1 != 0 { m.i1 - 1 } else { 0 });
    if needs_cr != Some(false) {
        needs_cr = is_eol_crlf(&xe2.xdf2, if m.i2 != 0 { m.i2 - 1 } else { 0 });
    }
    // Look at pre-image's first line, unless we already settled on LF
    if needs_cr != Some(false) {
        needs_cr = is_eol_crlf(&xe1.xdf1, 0);
    }
    // If still undecided, use LF-only
    needs_cr.unwrap_or(false)
}

fn add_marker(dest: &mut Vec<u8>, c: u8, marker_size: usize, label: &[u8], needs_cr: bool) {
    dest.resize(dest.len() + marker_size, c);
    if !label.is_empty() {
        dest.push(b' ');
        dest.extend_from_slice(label);
    }
    add_nl(dest, needs_cr);
}

fn fill_conflict_hunk(
    xe1: &XdfEnv<'_>,
    xe2: &XdfEnv<'_>,
    xmp: &XmParam<'_>,
    i: isize,
    m: &XdMerge,
    dest: &mut Vec<u8>,
) {
    let needs_cr = is_cr_needed(xe1, xe2, m);
    let marker_size = if xmp.marker_size <= 0 { DEFAULT_CONFLICT_MARKER_SIZE } else { xmp.marker_size } as usize;

    // Before conflicting part
    xdl_recs_copy(&xe1.xdf2, i, m.i1 - i, false, false, dest);
    add_marker(dest, b'<', marker_size, xmp.file1, needs_cr);

    // Postimage from side #1
    xdl_recs_copy(&xe1.xdf2, m.i1, m.chg1, needs_cr, true, dest);

    if xmp.style == XDL_MERGE_DIFF3 || xmp.style == XDL_MERGE_ZEALOUS_DIFF3 {
        // Shared preimage
        add_marker(dest, b'|', marker_size, xmp.ancestor, needs_cr);
        xdl_recs_copy(&xe1.xdf1, m.i0, m.chg0, needs_cr, true, dest);
    }

    add_marker(dest, b'=', marker_size, b"", needs_cr);

    // Postimage from side #2
    xdl_recs_copy(&xe2.xdf2, m.i2, m.chg2, needs_cr, true, dest);
    add_marker(dest, b'>', marker_size, xmp.file2, needs_cr);
}

fn xdl_fill_merge_buffer(
    xe1: &XdfEnv<'_>,
    xe2: &XdfEnv<'_>,
    xmp: &XmParam<'_>,
    changes: &mut [XdMerge],
    dest: &mut Vec<u8>,
) {
    let mut i = 0;

    for m in changes {
        if xmp.favor != 0 && m.mode == 0 {
            m.mode = xmp.favor;
        }

        if m.mode == 0 {
            fill_conflict_hunk(xe1, xe2, xmp, i, m, dest);
        } else if m.mode & 3 != 0 {
            // Before conflicting part
            xdl_recs_copy(&xe1.xdf2, i, m.i1 - i, false, false, dest);
            // Postimage from side #1
            if m.mode & 1 != 0 {
                let needs_cr = is_cr_needed(xe1, xe2, m);
                xdl_recs_copy(&xe1.xdf2, m.i1, m.chg1, needs_cr, m.mode & 2 != 0, dest);
            }
            // Postimage from side #2
            if m.mode & 2 != 0 {
                xdl_recs_copy(&xe2.xdf2, m.i2, m.chg2, false, false, dest);
            }
        } else {
            continue;
        }
        i = m.i1 + m.chg1;
    }
    xdl_recs_copy(&xe1.xdf2, i, xe1.xdf2.nrec() - i, false, false, dest);
}

/// Remove any common lines from the beginning and end of the conflicted region.
fn xdl_refine_zdiff3_conflicts(xe1: &XdfEnv<'_>, xe2: &XdfEnv<'_>, changes: &mut [XdMerge], xpp: &XpParam<'_>) {
    let recmatch = |i1, i2| xdl_recmatch(xe1.xdf2.line(i1), xe2.xdf2.line(i2), xpp.flags);
    for m in changes {
        // let's handle just the conflicts
        if m.mode != 0 {
            continue;
        }

        while m.chg1 != 0 && m.chg2 != 0 && recmatch(m.i1, m.i2) {
            m.chg1 -= 1;
            m.chg2 -= 1;
            m.i1 += 1;
            m.i2 += 1;
        }
        while m.chg1 != 0 && m.chg2 != 0 && recmatch(m.i1 + m.chg1 - 1, m.i2 + m.chg2 - 1) {
            m.chg1 -= 1;
            m.chg2 -= 1;
        }
    }
}

/// Sometimes, changes are not quite identical, but differ in only a few
/// lines. Try hard to show only these few lines as conflicting.
fn xdl_refine_conflicts(
    xe1: &XdfEnv<'_>,
    xe2: &XdfEnv<'_>,
    changes: Vec<XdMerge>,
    xpp: &XpParam<'_>,
) -> Result<Vec<XdMerge>, XdiffError> {
    let mut refined = Vec::with_capacity(changes.len());
    for mut m in changes {
        // let's handle just the conflicts;
        // no sense refining a conflict when one side is empty
        if m.mode != 0 || m.chg1 == 0 || m.chg2 == 0 {
            refined.push(m);
            continue;
        }

        let mut xe = xdl_do_diff(xe1.xdf2.lines(m.i1, m.chg1), xe2.xdf2.lines(m.i2, m.chg2), xpp)?;
        let xscr = xdl_compact_and_build_script(&mut xe, xpp.flags)?;
        if xscr.is_empty() {
            // If this happens, the changes are identical.
            m.mode = 4;
            refined.push(m);
            continue;
        }
        // The preimage range is only used by the diff3 styles, which do not
        // get here; C leaves it uninitialized in the added elements.
        refined.extend(xscr.iter().map(|x| XdMerge {
            mode: 0,
            i1: x.i1 + m.i1,
            i2: x.i2 + m.i2,
            chg1: x.chg1,
            chg2: x.chg2,
            i0: m.i0,
            chg0: m.chg0,
        }));
    }
    Ok(refined)
}

fn lines_contain_alnum(xe: &XdfEnv<'_>, i: isize, chg: isize) -> bool {
    chg > 0 && xe.xdf2.lines(i, chg).iter().any(|&c| isalnum(c))
}

/// If there are less than 3 non-conflicting lines between conflicts,
/// it appears simpler -- because it takes up less (or as many) lines --
/// if the lines are moved into the conflicts.
fn xdl_simplify_non_conflicts(xe1: &XdfEnv<'_>, changes: Vec<XdMerge>, simplify_if_no_alnum: bool) -> Vec<XdMerge> {
    let mut simplified: Vec<XdMerge> = Vec::with_capacity(changes.len());
    for next_m in changes {
        if let Some(m) = simplified.last_mut() {
            let begin = m.i1 + m.chg1;
            let end = next_m.i1;

            if m.mode == 0
                && next_m.mode == 0
                && (end - begin <= 3 || (simplify_if_no_alnum && !lines_contain_alnum(xe1, begin, end - begin)))
            {
                // Merge both hunks, marking everything between them
                // as conflicting, too.
                m.chg1 = next_m.i1 + next_m.chg1 - m.i1;
                m.chg2 = next_m.i2 + next_m.chg2 - m.i2;
                continue;
            }
        }
        simplified.push(next_m);
    }
    simplified
}

/// level == 0: mark all overlapping changes as conflict
/// level == 1: mark overlapping changes as conflict only if not identical
/// level == 2: analyze non-identical changes for minimal conflict set
/// level == 3: analyze non-identical changes for minimal conflict set, but
///             treat hunks not containing any letter or number as conflicting
fn xdl_do_merge(
    xe1: &XdfEnv<'_>,
    xscr1: &[XdChange],
    xe2: &XdfEnv<'_>,
    xscr2: &[XdChange],
    xmp: &XmParam<'_>,
) -> Result<MergeResult, XdiffError> {
    let xpp = &xmp.xpp;
    let mut level = xmp.level;
    let style = xmp.style;

    // XDL_MERGE_DIFF3 does not attempt to refine conflicts by looking
    // at common areas of sides 1 & 2, because the base (side 0) does
    // not match and is being shown.  Similarly, simplification of
    // non-conflicts is also skipped due to the skipping of conflict
    // refinement.
    //
    // XDL_MERGE_ZEALOUS_DIFF3, on the other hand, will attempt to
    // refine conflicts looking for common areas of sides 1 & 2.
    // However, since the base is being shown and does not match,
    // it will only look for common areas at the beginning or end
    // of the conflict block.  Since XDL_MERGE_ZEALOUS_DIFF3's
    // conflict refinement is much more limited in this fashion, the
    // conflict simplification will be skipped.
    if style == XDL_MERGE_DIFF3 || style == XDL_MERGE_ZEALOUS_DIFF3 {
        // "diff3 -m" output does not make sense for anything
        // more aggressive than XDL_MERGE_EAGER.
        level = level.min(XDL_MERGE_EAGER);
    }

    let mut changes = Vec::new();
    let (mut rest1, mut rest2) = (xscr1.iter().peekable(), xscr2.iter().peekable());

    while let (Some(&x1), Some(&x2)) = (rest1.peek(), rest2.peek()) {
        if x1.i1 + x1.chg1 < x2.i1 {
            let i2 = x2.i2 - x2.i1 + x1.i1;
            xdl_append_merge(&mut changes, 1, x1.i1, x1.chg1, x1.i2, x1.chg2, i2, x1.chg1);
            rest1.next();
            continue;
        }
        if x2.i1 + x2.chg1 < x1.i1 {
            let i1 = x1.i2 - x1.i1 + x2.i1;
            xdl_append_merge(&mut changes, 2, x2.i1, x2.chg1, i1, x2.chg1, x2.i2, x2.chg2);
            rest2.next();
            continue;
        }
        if level == XDL_MERGE_MINIMAL
            || x1.i1 != x2.i1
            || x1.chg1 != x2.chg1
            || x1.chg2 != x2.chg2
            || !xdl_merge_cmp_lines(xe1, x1.i2, xe2, x2.i2, x1.chg2, xpp.flags)
        {
            // conflict
            let off = x1.i1 - x2.i1;
            let ffo = off + x1.chg1 - x2.chg1;

            let (mut i0, mut i1, mut i2) = (x1.i1, x1.i2, x2.i2);
            if off > 0 {
                i0 -= off;
                i1 -= off;
            } else {
                i2 += off;
            }
            let mut chg0 = x1.i1 + x1.chg1 - i0;
            let mut chg1 = x1.i2 + x1.chg2 - i1;
            let mut chg2 = x2.i2 + x2.chg2 - i2;
            if ffo < 0 {
                chg0 -= ffo;
                chg1 -= ffo;
            } else {
                chg2 += ffo;
            }
            xdl_append_merge(&mut changes, 0, i0, chg0, i1, chg1, i2, chg2);
        }

        let end1 = x1.i1 + x1.chg1;
        let end2 = x2.i1 + x2.chg1;

        if end1 >= end2 {
            rest2.next();
        }
        if end2 >= end1 {
            rest1.next();
        }
    }
    for x1 in rest1 {
        let i2 = x1.i1 + xe2.xdf2.nrec() - xe2.xdf1.nrec();
        xdl_append_merge(&mut changes, 1, x1.i1, x1.chg1, x1.i2, x1.chg2, i2, x1.chg1);
    }
    for x2 in rest2 {
        let i1 = x2.i1 + xe1.xdf2.nrec() - xe1.xdf1.nrec();
        xdl_append_merge(&mut changes, 2, x2.i1, x2.chg1, i1, x2.chg1, x2.i2, x2.chg2);
    }

    // refine conflicts
    if style == XDL_MERGE_ZEALOUS_DIFF3 {
        xdl_refine_zdiff3_conflicts(xe1, xe2, &mut changes, xpp);
    } else if XDL_MERGE_ZEALOUS <= level {
        changes = xdl_refine_conflicts(xe1, xe2, changes, xpp)?;
        changes = xdl_simplify_non_conflicts(xe1, changes, XDL_MERGE_ZEALOUS < level);
    }

    // output
    let mut buf = Vec::with_capacity(xe1.xdf2.buf.len().max(xe2.xdf2.buf.len()));
    xdl_fill_merge_buffer(xe1, xe2, xmp, &mut changes, &mut buf);

    // were there conflicts?
    let conflicts = changes.iter().filter(|m| m.mode == 0).count() as i32;
    Ok(MergeResult { conflicts, buf })
}

/// Merges the changes from `orig` to `mf1` and from `orig` to `mf2`.
pub fn xdl_merge(orig: &[u8], mf1: &[u8], mf2: &[u8], xmp: &XmParam<'_>) -> Result<MergeResult, XdiffError> {
    let xpp = &xmp.xpp;

    let mut xe1 = xdl_do_diff(orig, mf1, xpp)?;
    let mut xe2 = xdl_do_diff(orig, mf2, xpp)?;
    let xscr1 = xdl_compact_and_build_script(&mut xe1, xpp.flags)?;
    let xscr2 = xdl_compact_and_build_script(&mut xe2, xpp.flags)?;

    if xscr1.is_empty() {
        Ok(MergeResult { conflicts: 0, buf: mf2.to_vec() })
    } else if xscr2.is_empty() {
        Ok(MergeResult { conflicts: 0, buf: mf1.to_vec() })
    } else {
        xdl_do_merge(&xe1, &xscr1, &xe2, &xscr2, xmp)
    }
}
