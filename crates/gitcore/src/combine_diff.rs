//! Diffs of a merge result against all of its parents. Ported from
//! combine-diff.c.

use crate::alloc::CommitRef;
use crate::commit::list_iter;
use crate::convert::convert_to_git;
use crate::ctype::{isalpha, isspace};
use crate::diff::{
    ColorDiff, CombineDiffParent, CombineDiffPath, DIFF_FORMAT_CALLBACK, DIFF_FORMAT_DIFFSTAT, DIFF_FORMAT_DIRSTAT,
    DIFF_FORMAT_NAME, DIFF_FORMAT_NAME_STATUS, DIFF_FORMAT_NO_OUTPUT, DIFF_FORMAT_NUMSTAT, DIFF_FORMAT_PATCH,
    DIFF_FORMAT_RAW, DIFF_FORMAT_SHORTSTAT, DIFF_FORMAT_SUMMARY, DIFF_PICKAXE_KIND_OBJFIND, DIFF_PICKAXE_KINDS_MASK,
    DIFF_STATUS_ADDED, DIFF_STATUS_COPIED, DIFF_STATUS_RENAMED, DiffOptions, diff_aligned_abbrev, diff_flush,
    diff_get_color, diff_unmodified_pair, diffcore_std, fill_textconv,
};
use crate::diffcore::{DiffFilepair, DiffFilespec, DiffQueue};
use crate::diffcore_order::{diffcore_order, order_objects};
use crate::environment::{DEFAULT_ABBREV, GLOBAL_CONV_FLAGS_EOL};
use crate::hash::ObjectId;
use crate::object::{ObjectType, canon_mode, s_isdir, s_isgitlink};
use crate::object_name::repo_find_unique_abbrev;
use crate::oidset::OidSet;
use crate::quote::{quote_two_c_style, write_name_quoted};
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::{Repository, the_repository};
use crate::revision::RevInfo;
use crate::stdio::stdout;
use crate::strbuf::readlink;
use crate::tree::base_name_compare;
use crate::tree_diff::{diff_tree_oid, diff_tree_paths};
use crate::usage::{b, set_errno};
use crate::userdiff::{UserdiffDriver, userdiff_find_by_name, userdiff_find_by_path, userdiff_get_textconv};
use crate::wrapper::lstat;
use crate::xdiff::{XDF_IGNORE_WHITESPACE, XDF_IGNORE_WHITESPACE_CHANGE, XDF_WHITESPACE_FLAGS, XdEmitConf, XpParam};
use crate::xdiff_interface::{buffer_is_binary, xdi_diff_outf};
use std::cmp::Ordering;
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::rc::Rc;

fn compare_paths(one: &CombineDiffPath, two: &DiffFilespec) -> Ordering {
    let two_mode = two.mode.get();
    if !s_isdir(one.mode) && !s_isdir(two_mode) {
        return one.path[..].cmp(&two.path());
    }
    base_name_compare(&one.path, one.mode, &two.path(), two_mode)
}

fn parent_of_pair(pair: &DiffFilepair, combined_all_paths: bool) -> CombineDiffParent {
    let status = pair.status.get();
    let filename_changed = matches!(status, DIFF_STATUS_RENAMED | DIFF_STATUS_COPIED);
    CombineDiffParent {
        status,
        mode: pair.one.mode.get(),
        oid: pair.one.oid.get(),
        path: (combined_all_paths && filename_changed).then(|| pair.one.path().to_vec()),
    }
}

fn intersect_paths(
    curr: Vec<CombineDiffPath>,
    q: &DiffQueue,
    n: usize,
    num_parent: usize,
    combined_all_paths: bool,
) -> Vec<CombineDiffPath> {
    if n == 0 {
        return q
            .iter()
            .filter(|pair| !diff_unmodified_pair(pair))
            .map(|pair| {
                let unset =
                    CombineDiffParent { status: 0, mode: 0, oid: the_repository().hash_algo().null_oid(), path: None };
                let mut parent = vec![unset; num_parent];
                parent[0] = parent_of_pair(pair, combined_all_paths);
                CombineDiffPath {
                    path: pair.two.path().to_vec(),
                    mode: pair.two.mode.get(),
                    oid: pair.two.oid.get(),
                    parent,
                }
            })
            .collect();
    }

    // paths in curr and q are both sorted in the tree order.
    let mut q = q.iter().peekable();
    let mut paths = curr;
    paths.retain_mut(|p| {
        loop {
            match q.peek().map_or(Ordering::Less, |pair| compare_paths(p, &pair.two)) {
                // p->path not in q->queue[]; drop it
                Ordering::Less => return false,
                // q->queue[i] not in p->path; skip it
                Ordering::Greater => _ = q.next(),
                Ordering::Equal => {
                    p.parent[n] = parent_of_pair(q.next().expect("it was peeked"), combined_all_paths);
                    return true;
                }
            }
        }
    });
    paths
}

/// `struct lline`: lines lost from parent
struct LLine {
    parent_map: u64,
    line: Vec<u8>,
}

/// `struct sline`: lines surviving in the merge result
#[derive(Default)]
struct SLine {
    /// Accumulated and coalesced lost lines
    lost: Vec<LLine>,
    /// Lines lost from current parent (before coalescing)
    plost: Vec<LLine>,
    /// Where the line begins and ends in the result.
    bol: Option<usize>,
    len: usize,
    /// bit 0 up to (N-1) are on if the parent has this line (i.e.
    /// we did not change it).
    /// bit N is used for "interesting" lines, including context.
    /// bit (N+1) is used for "do not show deletion before this".
    flag: u64,
}

/// The lines of the result, and those that hang the lost lines at the end.
struct SLines {
    /// `cnt + 2` of them.
    lines: Vec<SLine>,
    /// `p_lno` of each line: `num_parent` of them for each.
    p_lno: Vec<u64>,
    cnt: usize,
    num_parent: usize,
}

fn bit(n: usize) -> u64 {
    1u64.wrapping_shl(n as u32)
}

impl SLines {
    fn p_lno(&mut self, lno: usize, n: usize) -> &mut u64 {
        &mut self.p_lno[lno * self.num_parent + n]
    }

    /// `all_mask`
    fn all_mask(&self) -> u64 {
        bit(self.num_parent).wrapping_sub(1)
    }

    fn mark(&self) -> u64 {
        bit(self.num_parent)
    }

    fn no_pre_delete(&self) -> u64 {
        bit(self.num_parent + 1)
    }
}

fn match_string_spaces(mut line1: &[u8], mut line2: &[u8], flags: u64) -> bool {
    fn trim(mut line: &[u8]) -> &[u8] {
        while let [rest @ .., c] = line
            && isspace(*c)
        {
            line = rest;
        }
        line
    }

    if flags & XDF_WHITESPACE_FLAGS != 0 {
        line1 = trim(line1);
        line2 = trim(line2);
    }

    if flags & (XDF_IGNORE_WHITESPACE | XDF_IGNORE_WHITESPACE_CHANGE) == 0 {
        return line1 == line2;
    }

    while let ([rest1 @ .., c1], [rest2 @ .., c2]) = (line1, line2) {
        // The lines without their last characters, which are compared below.
        let (mut end1, mut end2) = (rest1.len(), rest2.len());
        if isspace(*c1) || isspace(*c2) {
            if flags & XDF_IGNORE_WHITESPACE_CHANGE != 0 && (!isspace(*c1) || !isspace(*c2)) {
                return false;
            }
            while end1 > 0 && isspace(line1[end1]) {
                end1 -= 1;
            }
            while end2 > 0 && isspace(line2[end2]) {
                end2 -= 1;
            }
        }
        if line1[end1] != line2[end2] {
            return false;
        }
        line1 = &line1[..end1];
        line2 = &line2[..end2];
    }

    if flags & XDF_IGNORE_WHITESPACE != 0 {
        // Consume remaining spaces
        line1 = trim(line1);
        line2 = trim(line2);
    }

    // We matched full line1 and line2
    line1.is_empty() && line2.is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoalesceDirection {
    Match,
    Base,
    New,
}

/// Coalesce new lines into base by finding LCS
fn coalesce_lines(base: Vec<LLine>, newline: Vec<LLine>, parent: usize, flags: u64) -> Vec<LLine> {
    use CoalesceDirection::{Base, Match, New};

    if newline.is_empty() {
        return base;
    }
    if base.is_empty() {
        return newline;
    }

    // Coalesce new lines into base by finding the LCS
    // - Create the table to run dynamic programming
    // - Compute the LCS
    // - Then reverse read the direction structure:
    //   - If we have MATCH, assign parent to base flag, and consume
    //   both baseend and newend
    //   - Else if we have BASE, consume baseend
    //   - Else if we have NEW, insert newend lline into base and
    //   consume newend
    let width = newline.len() + 1;
    let mut directions = vec![New; (base.len() + 1) * width];
    let mut previous = vec![0u32; width];
    for (i, base_line) in base.iter().enumerate() {
        let row = &mut directions[(i + 1) * width..][..width];
        row[0] = Base;
        let mut current = vec![0u32; width];
        for (j, new_line) in newline.iter().enumerate() {
            (current[j + 1], row[j + 1]) = if match_string_spaces(&base_line.line, &new_line.line, flags) {
                (previous[j] + 1, Match)
            } else if current[j] >= previous[j + 1] {
                (current[j], New)
            } else {
                (previous[j + 1], Base)
            };
        }
        previous = current;
    }

    // At this point, baseend and newend are the ends of each list
    let mut result = Vec::with_capacity(base.len() + newline.len());
    let (mut i, mut j) = (base.len(), newline.len());
    let (mut base, mut newline) = (base, newline);
    while i != 0 || j != 0 {
        match directions[i * width + j] {
            Match => {
                let mut line = base.pop().expect("i counts the lines");
                line.parent_map |= bit(parent);
                result.push(line);
                newline.pop();
                i -= 1;
                j -= 1;
            }
            New => {
                result.extend(newline.pop());
                j -= 1;
            }
            Base => {
                result.extend(base.pop());
                i -= 1;
            }
        }
    }
    result.reverse();
    result
}

fn grab_blob(
    r: &'static Repository,
    oid: &ObjectId,
    mode: u32,
    textconv: Option<&UserdiffDriver>,
    path: &[u8],
) -> Vec<u8> {
    if s_isgitlink(mode) {
        return format!("Subproject commit {oid}\n").into_bytes();
    }
    if oid.is_null() {
        // deleted blob
        return Vec::new();
    }
    if textconv.is_some() {
        let df = DiffFilespec::new(path);
        df.fill(oid, true, mode);
        return fill_textconv(r, textconv, &df).to_vec();
    }
    match r.objects().read_object(oid) {
        None => die!("unable to read {}", oid),
        Some((ObjectType::Blob, blob)) => blob,
        Some(_) => die!("object '{}' is not a blob!", oid),
    }
}

struct CombineDiffState<'a> {
    lno: usize,
    nmask: u64,
    lines: &'a mut [SLine],
    lost_bucket: Option<usize>,
}

fn consume_hunk(state: &mut CombineDiffState<'_>, _ob: i64, _on: i64, nb: i64, nn: i64, _func: &[u8]) {
    state.lno = nb as usize;
    state.lost_bucket = Some(if nn == 0 {
        // @@ -X,Y +N,0 @@ removed Y lines
        // that would have come *after* line N
        // in the result.  Our lost buckets hang
        // to the line after the removed lines,
        //
        // Note that this is correct even when N == 0,
        // in which case the hunk removes the first
        // line in the file.
        nb as usize
    } else {
        nb as usize - 1
    });
}

fn consume_line(state: &mut CombineDiffState<'_>, line: &[u8]) -> bool {
    let Some(lost_bucket) = state.lost_bucket else {
        return false; // not in any hunk yet
    };
    match line {
        [b'-', line @ ..] => {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            state.lines[lost_bucket].plost.push(LLine { parent_map: state.nmask, line: line.to_vec() });
        }
        [b'+', ..] => {
            state.lines[state.lno - 1].flag |= state.nmask;
            state.lno += 1;
        }
        _ => {}
    }
    false
}

fn combine_diff(
    r: &'static Repository,
    parent: &CombineDiffParent,
    result: &[u8],
    sline: &mut SLines,
    n: usize,
    textconv: Option<&UserdiffDriver>,
    path: &[u8],
    flags: u64,
) {
    let nmask = bit(n);
    let parent_file = grab_blob(r, &parent.oid, parent.mode, textconv, path);
    let xpp = XpParam { flags, ..XpParam::default() };
    let mut state = CombineDiffState { nmask, lines: &mut sline.lines, lno: 1, lost_bucket: None };
    let xecfg = XdEmitConf::default();
    if xdi_diff_outf(&parent_file, result, Some(&consume_hunk), Some(&consume_line), &mut state, &xpp, &xecfg).is_err()
    {
        die!("unable to generate combined diff for {}", parent.oid);
    }

    // Assign line numbers for this parent.
    //
    // sline[lno].p_lno[n] records the first line number
    // (counting from 1) for parent N if the final hunk display
    // started by showing sline[lno] (possibly showing the lost
    // lines attached to it first).
    let mut p_lno = 1;
    for lno in 0..=sline.cnt {
        *sline.p_lno(lno, n) = p_lno;

        // Coalesce new lines
        let sl = &mut sline.lines[lno];
        if !sl.plost.is_empty() {
            sl.lost = coalesce_lines(std::mem::take(&mut sl.lost), std::mem::take(&mut sl.plost), n, flags);
        }

        // How many lines would this sline advance the p_lno?
        // '-' means parent had it
        p_lno += sl.lost.iter().filter(|ll| ll.parent_map & nmask != 0).count() as u64;
        if lno < sline.cnt && sl.flag & nmask == 0 {
            p_lno += 1; // no '+' means parent had it
        }
    }
    *sline.p_lno(sline.cnt + 1, n) = p_lno; // trailer
}

impl SLine {
    fn interesting(&self, all_mask: u64) -> bool {
        // If some parents lost lines here, or if we have added to
        // some parent, it is interesting.
        self.flag & all_mask != 0 || !self.lost.is_empty()
    }
}

fn adjust_hunk_tail(sline: &[SLine], all_mask: u64, hunk_begin: usize, i: usize) -> usize {
    // i points at the first uninteresting line.  If the last line
    // of the hunk was interesting only because it has some
    // deletion, then it is not all that interesting for the
    // purpose of giving trailing context lines.  This is because
    // we output '-' line and then unmodified sline[i-1] itself in
    // that case which gives us one extra context line.
    if hunk_begin < i && sline[i - 1].flag & all_mask == 0 { i - 1 } else { i }
}

/// We have examined up to i-1 and are about to look at i.
/// Find next interesting or uninteresting line.  Here,
/// "interesting" does not mean interesting(), but marked by
/// the give_context() function below (i.e. it includes context
/// lines that are not interesting to interesting() function
/// that are surrounded by interesting() ones.
fn find_next(sline: &[SLine], mark: u64, i: usize, cnt: usize, look_for_uninteresting: bool) -> usize {
    (i..=cnt).find(|&i| (sline[i].flag & mark == 0) == look_for_uninteresting).unwrap_or(i.max(cnt + 1))
}

fn give_context(sline: &mut SLines, context: usize) -> bool {
    let (all_mask, mark, no_pre_delete) = (sline.all_mask(), sline.mark(), sline.no_pre_delete());
    let cnt = sline.cnt;
    let sline = &mut sline.lines[..];

    // Two groups of interesting lines may have a short gap of
    // uninteresting lines.  Connect such groups to give them a
    // bit of context.
    //
    // We first start from what the interesting() function says,
    // and mark them with "mark", and paint context lines with the
    // mark.  So interesting() would still say false for such context
    // lines but they are treated as "interesting" in the end.
    let mut i = find_next(sline, mark, 0, cnt, false);
    if cnt < i {
        return false;
    }

    while i <= cnt {
        // Paint a few lines before the first interesting line.
        for sl in &mut sline[i.saturating_sub(context)..i] {
            if sl.flag & mark == 0 {
                sl.flag |= no_pre_delete;
            }
            sl.flag |= mark;
        }

        loop {
            // we know up to i is to be included.  where does the
            // next uninteresting one start?
            let j = find_next(sline, mark, i, cnt, true);
            if cnt < j {
                return true; // the rest are all interesting
            }

            // lookahead context lines
            let k = find_next(sline, mark, j, cnt, false);
            let j = adjust_hunk_tail(sline, all_mask, i, j);

            // j is the first uninteresting line. If k is interesting and
            // [j,k) are not, but the gap is small, paint them interesting.
            // If there is no overlap beyond it within context lines, paint
            // the trailing edge a bit.
            let gap_is_small = k < j.saturating_add(context);
            let end = if gap_is_small { k } else { j.saturating_add(context).min(cnt + 1) };
            i = k;
            sline[j..end].iter_mut().for_each(|sl| sl.flag |= mark);
            if !gap_is_small {
                break;
            }
        }
    }
    true
}

/// Is a hunk really interesting?  We check if there are only two versions
/// and the result matches one of them.  That is, we look at:
///   (+) line, which records lines added to which parents;
///       this line appears in the result.
///   (-) line, which records from what parents the line
///       was removed; this line does not appear in the result.
/// then check the set of parents the result has difference
/// from, from all lines.  If there are lines that have
/// different set of parents that the result has differences
/// from, that means we have more than two versions.
///
/// Even when we have only two versions, if the result does
/// not match any of the parents, the it should be considered
/// interesting.  In such a case, we would have all '+' line.
/// After passing the above "two versions" test, that would
/// appear as "the same set of parents" to be "all parents".
fn hunk_is_interesting(hunk: &[SLine], all_mask: u64) -> bool {
    let mut same_diff = 0;
    for sl in hunk {
        let this_diff = Some(sl.flag & all_mask).filter(|diff| *diff != 0);
        for this_diff in this_diff.into_iter().chain(sl.lost.iter().map(|ll| ll.parent_map)) {
            // This has some changes, or we lost this line from these parents;
            // who are they?  Are they the same?
            if same_diff == 0 {
                same_diff = this_diff;
            } else if same_diff != this_diff {
                return true;
            }
        }
    }
    same_diff == all_mask
}

fn make_hunks(sline: &mut SLines, dense: bool, context: usize) -> bool {
    let (all_mask, mark, cnt) = (sline.all_mask(), sline.mark(), sline.cnt);
    let lines = &mut sline.lines[..];

    for sl in &mut lines[..=cnt] {
        if sl.interesting(all_mask) {
            sl.flag |= mark;
        } else {
            sl.flag &= !mark;
        }
    }
    if !dense {
        return give_context(sline, context);
    }

    // Look at each hunk, and if we have changes from only one
    // parent, or the changes are the same from all but one
    // parent, mark that uninteresting.
    let mut i = 0;
    while i <= cnt {
        let hunk_begin = find_next(lines, mark, i, cnt, false);
        if cnt < hunk_begin {
            break; // No more interesting hunks
        }
        let mut j = hunk_begin + 1;
        while j <= cnt {
            if lines[j].flag & mark == 0 {
                // Look beyond the end to see if there
                // is an interesting line after this
                // hunk within context span.
                let la = adjust_hunk_tail(lines, all_mask, hunk_begin, j).saturating_add(context).min(cnt + 1);
                match (j..la).rev().find(|&la| lines[la].flag & mark != 0) {
                    Some(la) => j = la,
                    None => break,
                }
            }
            j += 1;
        }
        let hunk = &mut lines[hunk_begin..j];
        if !hunk_is_interesting(hunk, all_mask) {
            // This hunk is not that interesting after all
            hunk.iter_mut().for_each(|sl| sl.flag &= !mark);
        }
        i = j;
    }

    give_context(sline, context)
}

fn hunk_comment_line(result: &[u8], bol: Option<usize>) -> Option<usize> {
    bol.filter(|bol| result.get(*bol).is_some_and(|&ch| isalpha(ch) || ch == b'_' || ch == b'$'))
}

/// The line is cut at a NUL, as `%s` does.
fn show_line_to_eol(out: &mut Vec<u8>, line: &[u8], reset: &[u8]) {
    let (line, cr) = match line {
        [line @ .., b'\r'] => (line, &b"\r"[..]),
        _ => (line, &b""[..]),
    };
    let line = line.split(|c| *c == 0).next().unwrap_or_default();
    out.extend_from_slice(&[line, reset, cr, b"\n"].concat());
}

fn dump_sline(sline: &mut SLines, result: &[u8], line_prefix: &[u8], opt: &DiffOptions) {
    let mark = sline.mark();
    let (cnt, num_parent, context) = (sline.cnt, sline.num_parent, opt.context);
    let color = |ix| diff_get_color(opt.use_color, ix);
    let c_frag = color(ColorDiff::Fraginfo);
    let c_func = color(ColorDiff::Funcinfo);
    let c_new = color(ColorDiff::FileNew);
    let c_old = color(ColorDiff::FileOld);
    let c_context = color(ColorDiff::Context);
    let c_reset = color(ColorDiff::Reset);
    let combine_marker = vec![b'@'; num_parent + 1];
    let mut out = Vec::new();
    let mut lno = 0;

    loop {
        let mut hunk_comment = None;
        while lno <= cnt && sline.lines[lno].flag & mark == 0 {
            hunk_comment = hunk_comment_line(result, sline.lines[lno].bol).or(hunk_comment);
            lno += 1;
        }
        if cnt < lno {
            break;
        }
        let hunk_end = find_next(&sline.lines, mark, lno + 1, cnt, true);
        let mut rlines = (hunk_end - lno) as u64;
        if cnt < hunk_end {
            rlines -= 1; // pointing at the last delete hunk
        }

        let mut null_context = 0;
        if context == 0 {
            // Even when running with --unified=0, all
            // lines in the hunk needs to be processed in
            // the loop below in order to show the
            // deletion recorded in lost_head.  However,
            // we do not want to show the resulting line
            // with all blank context markers in such a
            // case.  Compensate.
            null_context =
                sline.lines[lno..hunk_end].iter().filter(|sl| sl.flag & mark.wrapping_sub(1) == 0).count() as u64;
            rlines = rlines.wrapping_sub(null_context);
        }

        out.extend_from_slice(&[line_prefix, c_frag, &combine_marker].concat());
        for i in 0..num_parent {
            let (l0, l1) = (*sline.p_lno(lno, i), *sline.p_lno(hunk_end, i));
            addf!(out, " -{l0},{}", l1.wrapping_sub(l0).wrapping_sub(null_context));
        }
        addf!(out, " +{},{rlines} ", lno + 1);
        out.extend_from_slice(&combine_marker);

        if let Some(hunk_comment) = hunk_comment {
            let comment = &result[hunk_comment..];
            let comment = &comment[..comment.len().min(40)];
            let end = comment.iter().position(|ch| matches!(ch, 0 | b'\n')).unwrap_or(comment.len());
            let comment_end = comment[..end].iter().rposition(|ch| !isspace(*ch)).unwrap_or(0);
            if comment_end != 0 {
                out.extend_from_slice(&[c_reset, c_context, b" ", c_reset, c_func].concat());
            }
            out.extend_from_slice(&comment[..comment_end]);
        }

        out.extend_from_slice(c_reset);
        out.push(b'\n');
        while lno < hunk_end {
            let sl = &sline.lines[lno];
            lno += 1;
            if sl.flag & sline.no_pre_delete() == 0 {
                for ll in &sl.lost {
                    out.extend_from_slice(line_prefix);
                    out.extend_from_slice(c_old);
                    out.extend((0..num_parent).map(|j| if ll.parent_map & bit(j) != 0 { b'-' } else { b' ' }));
                    // The length of a lost line is that of a C string.
                    let line = ll.line.split(|c| *c == 0).next().unwrap_or_default();
                    show_line_to_eol(&mut out, line, c_reset);
                }
            }
            if cnt < lno {
                break;
            }
            out.extend_from_slice(line_prefix);
            if sl.flag & mark.wrapping_sub(1) == 0 {
                // This sline was here to hang the
                // lost lines in front of it.
                if context == 0 {
                    continue;
                }
                out.extend_from_slice(c_context);
            } else {
                out.extend_from_slice(c_new);
            }
            out.extend((0..num_parent).map(|j| if sl.flag & bit(j) != 0 { b'+' } else { b' ' }));
            let bol = sl.bol.expect("lines of the result have a beginning");
            show_line_to_eol(&mut out, &result[bol..bol + sl.len], c_reset);
        }
    }
    stdout().write(&out);
}

fn reuse_combine_diff(sline: &mut SLines, i: usize, j: usize) {
    // We have already examined parent j and we know parent i
    // and parent j are the same, so reuse the combined result
    // of parent j for parent i.
    let (imask, jmask) = (bit(i), bit(j));
    let cnt = sline.cnt;
    for sl in &mut sline.lines[..=cnt] {
        for ll in &mut sl.lost {
            if ll.parent_map & jmask != 0 {
                ll.parent_map |= imask;
            }
        }
        if sl.flag & jmask != 0 {
            sl.flag |= imask;
        }
    }
    // including the overall size of the file (sline[cnt])
    for p_lno in sline.p_lno.chunks_exact_mut(sline.num_parent) {
        p_lno[i] = p_lno[j];
    }
}

fn show_combined_header(
    elem: &CombineDiffPath,
    rev: &mut RevInfo,
    line_prefix: &[u8],
    mode_differs: bool,
    show_file_header: bool,
) {
    let abbrev =
        if rev.diffopt.flags.full_index { the_repository().hash_algo().hexsz() as i32 } else { DEFAULT_ABBREV.get() };
    let a_prefix = rev.diffopt.a_prefix.clone().unwrap_or_else(|| b"a/".to_vec());
    let b_prefix = rev.diffopt.b_prefix.clone().unwrap_or_else(|| b"b/".to_vec());
    let c_meta = rev.diffopt.color(ColorDiff::Metainfo);
    let c_reset = rev.diffopt.color(ColorDiff::Reset);
    let mut added = false;
    let mut deleted = false;
    let mut out = Vec::new();

    // `dump_quoted_path()`
    let dump_quoted_path = |out: &mut Vec<u8>, head: &[u8], prefix: &[u8], path: &[u8]| {
        out.extend_from_slice(&[line_prefix, c_meta, head].concat());
        quote_two_c_style(out, prefix, path, 0);
        out.extend_from_slice(c_reset);
        out.push(b'\n');
    };

    if rev.loginfo.is_some() && !rev.no_commit_id {
        rev.show_log();
    }

    let head: &[u8] = if rev.dense_combined_merges { b"diff --cc " } else { b"diff --combined " };
    dump_quoted_path(&mut out, head, b"", &elem.path);
    out.extend_from_slice(&[line_prefix, c_meta, b"index "].concat());
    let parents: Vec<String> =
        elem.parent.iter().map(|parent| repo_find_unique_abbrev(the_repository(), &parent.oid, abbrev)).collect();
    addf!(
        out,
        "{}..{}{}\n",
        parents.join(","),
        repo_find_unique_abbrev(the_repository(), &elem.oid, abbrev),
        b(c_reset)
    );

    if mode_differs {
        deleted = elem.mode == 0;

        // We say it was added if nobody had it
        added = !deleted && elem.parent.iter().all(|parent| parent.status == DIFF_STATUS_ADDED);
        if added {
            addf!(out, "{}{}new file mode {:06o}", b(line_prefix), b(c_meta), elem.mode);
        } else {
            if deleted {
                addf!(out, "{}{}deleted file ", b(line_prefix), b(c_meta));
            }
            let modes: Vec<String> = elem.parent.iter().map(|parent| format!("{:06o}", parent.mode)).collect();
            addf!(out, "mode {}", modes.join(","));
            if elem.mode != 0 {
                addf!(out, "..{:06o}", elem.mode);
            }
        }
        out.extend_from_slice(c_reset);
        out.push(b'\n');
    }

    if show_file_header {
        if rev.combined_all_paths {
            for parent in &elem.parent {
                if parent.status == DIFF_STATUS_ADDED {
                    dump_quoted_path(&mut out, b"--- ", b"", b"/dev/null");
                } else {
                    dump_quoted_path(&mut out, b"--- ", &a_prefix, parent.path.as_ref().unwrap_or(&elem.path));
                }
            }
        } else if added {
            dump_quoted_path(&mut out, b"--- ", b"", b"/dev/null");
        } else {
            dump_quoted_path(&mut out, b"--- ", &a_prefix, &elem.path);
        }
        if deleted {
            dump_quoted_path(&mut out, b"+++ ", b"", b"/dev/null");
        } else {
            dump_quoted_path(&mut out, b"+++ ", &b_prefix, &elem.path);
        }
    }
    stdout().write(&out);
}

/// Used by diff-tree to read from the working tree. The inner `None` is for a
/// deleted file.
fn read_working_tree_file(
    elem: &mut CombineDiffPath,
    opt: &DiffOptions,
    has_symlinks: bool,
    textconv: Option<&UserdiffDriver>,
) -> Result<Option<Vec<u8>>, ()> {
    let Some(st) = lstat(&elem.path) else { return Ok(None) };

    let st_mode = u32::from(st.st_mode);
    if st_mode & 0o170_000 == 0o120_000 {
        let Some(target) = readlink(&elem.path) else {
            error_errno!("readlink({})", b(&elem.path));
            return Err(());
        };
        elem.mode = canon_mode(st_mode);
        return Ok(Some(target));
    }
    if s_isdir(st_mode) {
        let oid = repo_resolve_gitlink_ref(the_repository(), &elem.path, b"HEAD").unwrap_or(elem.oid);
        return Ok(Some(grab_blob(opt.repo, &oid, elem.mode, None, b"")));
    }
    if textconv.is_some() {
        let df = DiffFilespec::new(&elem.path[..]);
        df.fill(&the_repository().hash_algo().null_oid(), false, st_mode);
        return Ok(Some(fill_textconv(opt.repo, textconv, &df).to_vec()));
    }
    let Ok(file) = File::open(std::ffi::OsStr::from_bytes(&elem.path)) else { return Ok(None) };

    elem.mode = canon_mode(st_mode);
    // if symlinks don't work, assume symlink if all parents
    // are symlinks
    let is_file = has_symlinks || elem.parent.iter().any(|parent| parent.mode & 0o170_000 != 0o120_000);
    if !is_file {
        elem.mode = canon_mode(0o120_000);
    }

    // The size is that of the file when it was examined, padded with zeroes.
    let len = st.st_size as usize;
    let mut result = Vec::with_capacity(len);
    let read = file.take(len as u64).read_to_end(&mut result);
    if read.as_ref().ok() != Some(&len) {
        set_errno(read.err().map_or(libc::EIO, |err| err.raw_os_error().unwrap_or(0)));
        die_errno!(raw "read error '{}'", b(&elem.path));
    }

    // If not a fake symlink, apply filters, e.g. autocrlf
    if is_file
        && let Some(converted) =
            convert_to_git(Some(&opt.repo.index()), &elem.path, &result, GLOBAL_CONV_FLAGS_EOL.get())
    {
        result = converted;
    }
    Ok(Some(result))
}

fn split_result(result: &[u8], num_parent: usize) -> SLines {
    let mut lines: Vec<SLine> = Vec::new();
    let mut bol = 0;
    for line in result.split_inclusive(|c| *c == b'\n') {
        let len = line.strip_suffix(b"\n").unwrap_or(line).len();
        lines.push(SLine { bol: Some(bol), len, ..SLine::default() });
        bol += line.len();
    }
    let cnt = lines.len();
    lines.resize_with(cnt + 2, SLine::default);
    // Even p_lno[cnt+1] is valid -- that is for the end line number
    // for deletion hunk at the end.
    SLines { lines, p_lno: vec![0; (cnt + 2) * num_parent], cnt, num_parent }
}

fn show_patch_diff(elem: &mut CombineDiffPath, working_tree_file: bool, rev: &mut RevInfo) {
    let opt = &rev.diffopt;
    let r = opt.repo;
    let num_parent = elem.parent.len();
    let line_prefix = opt.prefix();
    let mut result_deleted = false;

    let userdiff = userdiff_find_by_path(Some(&r.index()), &elem.path)
        .or_else(|| userdiff_find_by_name(b"default"))
        .expect("the default driver is built in");
    let textconv = if opt.flags.allow_textconv { userdiff_get_textconv(r, &userdiff) } else { None };
    let textconv = textconv.as_deref();

    // Read the result of merge first
    let result = if working_tree_file {
        let Ok(result) = read_working_tree_file(elem, opt, rev.repo.has_symlinks(), textconv) else { return };
        result.unwrap_or_else(|| {
            result_deleted = true;
            elem.mode = 0;
            Vec::new()
        })
    } else {
        grab_blob(r, &elem.oid, elem.mode, textconv, &elem.path)
    };

    let mode_differs = elem.parent.iter().any(|parent| parent.mode != elem.mode);

    let is_binary = if textconv.is_some() {
        false
    } else if userdiff.binary != -1 {
        userdiff.binary != 0
    } else {
        buffer_is_binary(&result)
            || elem.parent.iter().any(|parent| buffer_is_binary(&grab_blob(r, &parent.oid, parent.mode, None, b"")))
    };
    if is_binary {
        show_combined_header(elem, rev, &line_prefix, mode_differs, false);
        printf!("Binary files differ\n");
        return;
    }

    let mut sline = split_result(&result, num_parent);

    for (i, parent) in elem.parent.iter().enumerate() {
        if let Some(j) = elem.parent[..i].iter().position(|other| other.oid == parent.oid) {
            reuse_combine_diff(&mut sline, i, j);
        } else if !result_deleted {
            combine_diff(r, parent, &result, &mut sline, i, textconv, &elem.path, opt.xdl_opts);
        }
    }

    let show_hunks = make_hunks(&mut sline, rev.dense_combined_merges, opt.context as usize);

    if show_hunks || mode_differs || working_tree_file {
        show_combined_header(elem, rev, &line_prefix, mode_differs, true);
        if !result_deleted {
            dump_sline(&mut sline, &result, &line_prefix, &rev.diffopt);
        }
    }
}

fn show_raw_diff(p: &CombineDiffPath, rev: &mut RevInfo) {
    if rev.loginfo.is_some() && !rev.no_commit_id {
        rev.show_log();
    }

    let opt = &rev.diffopt;
    let line_termination = opt.line_termination;
    let inter_name_termination = if line_termination == 0 { 0 } else { b'\t' };
    let mut out = Vec::new();

    if opt.output_format & DIFF_FORMAT_RAW != 0 {
        out.extend_from_slice(&opt.prefix());

        // As many colons as there are parents
        out.resize(out.len() + p.parent.len(), b':');

        // Show the modes
        for parent in &p.parent {
            addf!(out, "{:06o} ", parent.mode);
        }
        addf!(out, "{:06o}", p.mode);

        // Show sha1's
        for parent in &p.parent {
            addf!(out, " {}", diff_aligned_abbrev(&parent.oid, opt.abbrev));
        }
        addf!(out, " {} ", diff_aligned_abbrev(&p.oid, opt.abbrev));
    }

    if opt.output_format & (DIFF_FORMAT_RAW | DIFF_FORMAT_NAME_STATUS) != 0 {
        out.extend(p.parent.iter().map(|parent| parent.status));
        out.push(inter_name_termination);
    }

    let mut stdout = stdout();
    stdout.write(&out);
    if rev.combined_all_paths {
        for parent in &p.parent {
            write_name_quoted(parent.path.as_ref().unwrap_or(&p.path), &mut stdout, inter_name_termination);
        }
    }
    write_name_quoted(&p.path, &mut stdout, line_termination);
}

/// `show_combined_diff()`: The result (p->elem) is from the working tree and their
/// parents are typically from multiple stages during a merge
/// (i.e. diff-files) or the state in HEAD and in the index
/// (i.e. diff-index).
pub fn show_combined_diff(p: &mut CombineDiffPath, rev: &mut RevInfo) {
    let output_format = rev.diffopt.output_format;
    if output_format & (DIFF_FORMAT_RAW | DIFF_FORMAT_NAME | DIFF_FORMAT_NAME_STATUS) != 0 {
        show_raw_diff(p, rev);
    } else if output_format & DIFF_FORMAT_PATCH != 0 {
        show_patch_diff(p, true, rev);
    }
}

/// `combined_pair()`: A combine_diff_path expresses N parents on the LHS against 1
/// merge result.
///
/// C synthesizes a diff_filepair that has N entries on the "one"
/// side and 1 entry on the "two" side, but nobody uses more than the first, so
/// the others are not here.
fn combined_pair(p: &CombineDiffPath) -> Rc<DiffFilepair> {
    let spec = |mode: u32, oid: &ObjectId, has_more_entries: bool| {
        let spec = DiffFilespec::new(&p.path[..]);
        spec.mode.set(mode);
        spec.oid.set(*oid);
        spec.oid_valid.set(!oid.is_null());
        spec.has_more_entries.set(has_more_entries);
        spec
    };
    let one = &p.parent[0];
    DiffFilepair::new(spec(one.mode, &one.oid, p.parent.len() > 1), spec(p.mode, &p.oid, false))
}

fn handle_combined_callback(opt: &mut DiffOptions, paths: &[CombineDiffPath]) {
    let q: DiffQueue = paths.iter().map(combined_pair).collect();
    let callback = opt.format_callback.clone().expect("DIFF_FORMAT_CALLBACK needs a callback");
    callback(&q, opt);
}

/// Diff stat formats which we always compute solely against the first parent.
const STAT_FORMAT_MASK: u32 =
    DIFF_FORMAT_NUMSTAT | DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_SUMMARY | DIFF_FORMAT_DIRSTAT | DIFF_FORMAT_DIFFSTAT;

/// find set of paths that every parent touches
fn find_paths_generic(
    oid: &ObjectId,
    parents: &[ObjectId],
    opt: &mut DiffOptions,
    combined_all_paths: bool,
) -> Vec<CombineDiffPath> {
    let mut paths = Vec::new();
    let output_format = opt.output_format;
    // tell diff_tree to emit paths in sorted (=tree) order
    let orderfile = opt.orderfile.take();

    // D(A,P1...Pn) = D(A,P1) ^ ... ^ D(A,Pn)  (wrt paths)
    for (i, parent) in parents.iter().enumerate() {
        // show stat against the first parent even when doing
        // combined diff.
        let stat_opt = output_format & STAT_FORMAT_MASK;
        opt.output_format = if i == 0 && stat_opt != 0 { stat_opt } else { DIFF_FORMAT_NO_OUTPUT };
        diff_tree_oid(Some(parent), Some(oid), b"", opt);
        diffcore_std(opt);
        paths = intersect_paths(paths, &opt.queue, i, parents.len(), combined_all_paths);

        // if showing diff, show it in requested order
        if opt.output_format != DIFF_FORMAT_NO_OUTPUT
            && let Some(orderfile) = &orderfile
        {
            diffcore_order(&mut opt.queue, orderfile);
        }

        diff_flush(opt);
    }

    opt.output_format = output_format;
    opt.orderfile = orderfile;
    paths
}

/// find set of paths that everybody touches, assuming diff is run without
/// rename/copy detection, etc, comparing all trees simultaneously (= faster).
fn find_paths_multitree(oid: &ObjectId, parents: &[ObjectId], opt: &mut DiffOptions) -> Vec<CombineDiffPath> {
    let parents: Vec<Option<ObjectId>> = parents.iter().copied().map(Some).collect();
    diff_tree_paths(Some(oid), &parents, &mut Vec::new(), opt)
}

fn match_objfind(path: &CombineDiffPath, set: &OidSet) -> bool {
    set.contains(&path.oid) || path.parent.iter().any(|parent| set.contains(&parent.oid))
}

/// `diff_tree_combined()`: shows the paths of a commit or tree that differ from
/// all of `parents`.
pub fn diff_tree_combined(oid: &ObjectId, parents: &[ObjectId], rev: &mut RevInfo) {
    let opt = &rev.diffopt;
    if !opt.ignore_regex.is_empty() {
        die!("combined diff and '{}' cannot be used together", "--ignore-matching-lines");
    }
    if opt.close_file {
        die!("combined diff and '{}' cannot be used together", "--output");
    }

    // nothing to do, if no parents
    if parents.is_empty() {
        return;
    }

    let mut needsep = false;
    if rev.loginfo.is_some() && !rev.no_commit_id {
        rev.show_log();

        let opt = &rev.diffopt;
        if rev.verbose_header
            && opt.output_format != 0
            && opt.output_format != DIFF_FORMAT_NO_OUTPUT
            && !rev.commit_format.is_empty()
        {
            let separator = [&opt.prefix()[..], &[opt.line_termination]].concat();
            stdout().write(&separator);
        }
    }

    let opt = &rev.diffopt;
    let mut diffopts = opt.copy();
    diffopts.flags.allow_external = false;
    if !opt.flags.no_recursive_diff_tree_combined {
        diffopts.flags.recursive = true;
    }

    // find set of paths that everybody touches
    //
    // NOTE
    //
    // Diffcore transformations are bound to diff_filespec and logic
    // comparing two entries - i.e. they do not apply directly to combine
    // diff.
    //
    // If some of such transformations is requested - we launch generic
    // path scanning, which works significantly slower compared to
    // simultaneous all-trees-in-one-go scan in find_paths_multitree().
    //
    // TODO some of the filters could be ported to work on
    // combine_diff_paths - i.e. all functionality that skips paths, so in
    // theory, we could end up having only multitree path scanning.
    //
    // NOTE please keep this semantically in sync with diffcore_std()
    let need_generic_pathscan = opt.skip_stat_unmatch != 0
        || opt.flags.follow_renames
        || opt.break_opt != -1
        || opt.detect_rename != 0
        || opt.pickaxe_opts & (DIFF_PICKAXE_KINDS_MASK & !DIFF_PICKAXE_KIND_OBJFIND) != 0
        || opt.filter != 0;

    let mut paths;
    if need_generic_pathscan {
        // NOTE generic case also handles --stat, as it computes
        // diff(sha1,parent_i) for all i to do the job, specifically
        // for parent0.
        paths = find_paths_generic(oid, parents, &mut diffopts, rev.combined_all_paths);
    } else {
        paths = find_paths_multitree(oid, parents, &mut diffopts);

        if opt.pickaxe_opts & DIFF_PICKAXE_KIND_OBJFIND != 0
            && let Some(set) = &opt.objfind
        {
            paths.retain(|path| match_objfind(path, set));
        }

        // show stat against the first parent even
        // when doing combined diff.
        let stat_opt = opt.output_format & STAT_FORMAT_MASK;
        if stat_opt != 0 {
            diffopts.output_format = stat_opt;

            diff_tree_oid(Some(&parents[0]), Some(oid), b"", &mut diffopts);
            diffcore_std(&mut diffopts);
            if let Some(orderfile) = &opt.orderfile {
                diffcore_order(&mut diffopts.queue, orderfile);
            }
            diff_flush(&mut diffopts);
        }
    }

    // order paths according to diffcore_order
    if let Some(orderfile) = &opt.orderfile {
        order_objects(orderfile, |path: &CombineDiffPath| path.path.clone(), &mut paths);
    }

    if paths.is_empty() {
        return;
    }
    let output_format = opt.output_format;
    if output_format & (DIFF_FORMAT_RAW | DIFF_FORMAT_NAME | DIFF_FORMAT_NAME_STATUS) != 0 {
        for p in &paths {
            show_raw_diff(p, rev);
        }
        needsep = true;
    } else if output_format & STAT_FORMAT_MASK != 0 {
        needsep = true;
    } else if output_format & DIFF_FORMAT_CALLBACK != 0 {
        handle_combined_callback(&mut rev.diffopt, &paths);
    }

    if output_format & DIFF_FORMAT_PATCH != 0 {
        if needsep {
            let separator = [&rev.diffopt.prefix()[..], &[rev.diffopt.line_termination]].concat();
            stdout().write(&separator);
        }
        for p in &mut paths {
            show_patch_diff(p, false, rev);
        }
    }
}

/// `diff_tree_combined_merge()`: shows what a merge changed from all of its
/// parents.
pub fn diff_tree_combined_merge(commit: CommitRef, rev: &mut RevInfo) {
    let parents: Vec<ObjectId> = list_iter(rev.get_saved_parents(commit)).map(|parent| parent.object.oid).collect();
    diff_tree_combined(&commit.object.oid, &parents, rev);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost(lines: &[(&str, u64)]) -> Vec<LLine> {
        lines
            .iter()
            .map(|(line, parent_map)| LLine { line: line.as_bytes().to_vec(), parent_map: *parent_map })
            .collect()
    }

    #[test]
    fn lost_lines_are_coalesced() {
        let result = coalesce_lines(lost(&[("a", 1), ("b", 1), ("d", 1)]), lost(&[("b", 2), ("c", 2), ("d", 2)]), 1, 0);
        let result: Vec<(&[u8], u64)> = result.iter().map(|ll| (&ll.line[..], ll.parent_map)).collect();
        assert_eq!(result, [(&b"a"[..], 1), (b"b", 3), (b"c", 2), (b"d", 3)]);
    }

    #[test]
    fn spaces_are_ignored_as_asked() {
        assert!(!match_string_spaces(b"a ", b"a", 0));
        assert!(match_string_spaces(b"a  b ", b"a b", XDF_IGNORE_WHITESPACE_CHANGE));
        assert!(!match_string_spaces(b"ab", b"a b", XDF_IGNORE_WHITESPACE_CHANGE));
        assert!(match_string_spaces(b" ab", b"a b", XDF_IGNORE_WHITESPACE));
    }
}
