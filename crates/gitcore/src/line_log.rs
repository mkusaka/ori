//! Following the history of line ranges, for `git log -L`. Ported from
//! line-log.c.

use crate::alloc::CommitRef;
use crate::bloom::{BloomKey, get_bloom_filter};
use crate::commit::{list_append, list_free, list_from, list_iter};
use crate::commit_graph::get_bloom_filter_settings;
use crate::diff::{
    DIFF_FORMAT_NO_OUTPUT, DiffOptions, PopulateOptions, diff_free, diff_populate_filespec, diff_setup_done,
    diffcore_std,
};
use crate::diffcore::{DiffFilepair, DiffFilespec, DiffQueue, Range, RangeSet};
use crate::line_range::{LineRangeFile, parse_range_arg, skip_range_arg};
use crate::pathspec::{PATHSPEC_PREFER_FULL, Pathspec, parse_pathspec};
use crate::repository::Repository;
use crate::revision::{RevInfo, RewriteResult, TREESAME, UNINTERESTING};
use crate::setup::prefix_path;
use crate::string_list::StringList;
use crate::tag::deref_tag;
use crate::tree_diff::diff_tree_oid;
use crate::tree_walk::get_tree_entry;
use crate::usage::b;
use crate::xdiff::{XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_hunks;
use std::cell::Cell;
use std::rc::Rc;

/// `struct diff_ranges`: a diff, encoded as the set of pre- and post-image ranges
/// where the files differ. A pair of ranges corresponds to a hunk.
#[derive(Clone, Default)]
pub struct DiffRanges {
    pub parent: RangeSet,
    pub target: RangeSet,
}

/// `struct line_log_data`: an interesting file and its ranges. The list of them is
/// sorted by path.
pub struct LineLogData {
    pub path: Vec<u8>,
    pub ranges: Rc<RangeSet>,
    pub pair: Option<Rc<DiffFilepair>>,
    pub diff: DiffRanges,
}

impl RangeSet {
    /// `range_set_append_unsafe()`: tack on a _new_ range _at the end_
    pub fn append_unsafe(&mut self, a: i64, b: i64) {
        assert!(a <= b);
        self.ranges.push(Range { start: a, end: b });
    }

    /// `range_set_append()`: the new range must begin at or after the end of the
    /// last added range.
    pub fn append(&mut self, a: i64, b: i64) {
        assert!(self.ranges.last().is_none_or(|last| last.end <= a));
        self.append_unsafe(a, b);
    }

    /// Check that the ranges are non-empty, sorted and non-overlapping
    fn check_invariants(&self) {
        assert!(self.ranges.iter().all(|r| r.start < r.end));
        assert!(self.ranges.windows(2).all(|w| w[0].end < w[1].start));
    }

    /// `sort_and_merge_range_set()`: in-place pass of sorting and merging the
    /// ranges in the range set, to establish the invariants when we get the
    /// ranges from the user
    pub fn sort_and_merge(&mut self) {
        self.ranges.sort_by_key(|r| r.start);
        self.ranges.retain(|r| r.start != r.end);
        self.ranges.dedup_by(|r, last| {
            let touches = r.start <= last.end;
            if touches {
                last.end = last.end.max(r.end);
            }
            touches
        });
        self.check_invariants();
    }

    /// Union of range sets (i.e., sets of line numbers).  Used to merge
    /// them when searches meet at a common ancestor.
    ///
    /// This is also where the ranges are consolidated into canonical form:
    /// overlapping and adjacent ranges are merged, and empty ranges are
    /// removed.
    fn union(a: &RangeSet, b: &RangeSet) -> RangeSet {
        let mut out: Vec<Range> = Vec::new();
        let (mut ra, mut rb) = (a.ranges.iter().peekable(), b.ranges.iter().peekable());
        loop {
            let from_a = match (ra.peek(), rb.peek()) {
                (Some(x), Some(y)) => (x.start, x.end) < (y.start, y.end),
                (x, _) => x.is_some(),
            };
            let Some(new_range) = (if from_a { ra.next() } else { rb.next() }) else { break };
            if new_range.start == new_range.end {
                continue; // empty range
            }
            match out.last_mut() {
                Some(last) if last.end >= new_range.start => last.end = last.end.max(new_range.end),
                _ => out.push(*new_range),
            }
        }
        RangeSet { ranges: out }
    }

    /// Difference of range sets (out = a \ b).  Pass the "interesting"
    /// ranges as 'a' and the target side of the diff as 'b': it removes
    /// the ranges for which the commit is responsible.
    fn difference(a: &RangeSet, b: &RangeSet) -> RangeSet {
        let mut out = RangeSet::default();
        let mut j = 0;
        for &Range { mut start, end } in &a.ranges {
            while start < end {
                // a:         |-------
                // b: ------|
                while b.ranges.get(j).is_some_and(|r| start >= r.end) {
                    j += 1;
                }
                let Some(r) = b.ranges.get(j).filter(|r| end > r.start) else {
                    // b exhausted, or
                    // a:  ----|
                    // b:         |----
                    out.append(start, end);
                    break;
                };
                // a: |-----|
                // b:    |--?????
                if start < r.start {
                    out.append(start, r.start);
                }
                start = r.end;
            }
        }
        out
    }

    /// Adjust the line counts to account for the lines
    /// added/removed in the diff.
    fn shift_diff(&self, diff: &DiffRanges) -> RangeSet {
        let mut out = RangeSet::default();
        let mut hunks = diff.target.ranges.iter().zip(&diff.parent.ranges).peekable();
        let mut offset = 0;
        for src in &self.ranges {
            while let Some((target, parent)) = hunks.next_if(|(target, _)| src.start >= target.start) {
                offset += (parent.end - parent.start) - (target.end - target.start);
            }
            out.append(src.start + offset, src.end + offset);
        }
        out
    }

    /// Given a diff and the set of interesting ranges, map the ranges
    /// across the diff.  That is: observe that the target commit takes
    /// blame for all the + (target-side) ranges.  So for every pair of
    /// ranges in the diff that was touched, we remove the latter and add
    /// its parent side.
    ///
    /// Returns the touched ranges, too.
    fn map_across_diff(&self, diff: &DiffRanges) -> (RangeSet, DiffRanges) {
        let touched = diff.filter_touched(self);
        let remaining = RangeSet::difference(self, &touched.target).shift_diff(diff);
        (RangeSet::union(&remaining, &touched.parent), touched)
    }
}

fn ranges_overlap(a: &Range, b: &Range) -> bool {
    !(a.end <= b.start || b.end <= a.start)
}

impl DiffRanges {
    /// Given a diff and the set of interesting ranges, determine all hunks
    /// of the diff which touch (overlap) at least one of the interesting
    /// ranges in the target.
    fn filter_touched(&self, rs: &RangeSet) -> DiffRanges {
        let mut out = DiffRanges::default();
        let mut j = 0;
        for (target, parent) in self.target.ranges.iter().zip(&self.parent.ranges) {
            while rs.ranges.get(j).is_some_and(|r| target.start >= r.end) {
                j += 1;
            }
            let Some(r) = rs.ranges.get(j) else { break };
            if ranges_overlap(target, r) {
                out.parent.append(parent.start, parent.end);
                out.target.append(target.start, target.end);
            }
        }
        out
    }
}

fn collect_diff(parent: &[u8], target: &[u8]) -> Option<DiffRanges> {
    let mut diff = DiffRanges::default();
    let mut hunk = |start_a: i64, count_a: i64, start_b: i64, count_b: i64| {
        if count_a >= 0 {
            diff.parent.append(start_a, start_a + count_a);
        }
        if count_b >= 0 {
            diff.target.append(start_b, start_b + count_b);
        }
        0
    };
    xdi_diff_hunks(parent, target, &XpParam::default(), &XdEmitConf::default(), &mut hunk).ok()?;
    Some(diff)
}

/// Returns the position of the path, or where to insert it.
fn search_line_log_data(list: &[LineLogData], path: &[u8]) -> Result<usize, usize> {
    list.binary_search_by(|p| p.path[..].cmp(path))
}

fn line_log_data_insert(list: &mut Vec<LineLogData>, path: Vec<u8>, begin: i64, end: i64) {
    let i = search_line_log_data(list, &path).unwrap_or_else(|i| {
        list.insert(i, LineLogData::new(path, RangeSet::default()));
        i
    });
    Rc::make_mut(&mut list[i].ranges).append_unsafe(begin, end);
}

impl LineLogData {
    fn new(path: Vec<u8>, ranges: impl Into<Rc<RangeSet>>) -> LineLogData {
        LineLogData { path, ranges: ranges.into(), pair: None, diff: DiffRanges::default() }
    }
}

fn check_single_commit(revs: &RevInfo) -> CommitRef {
    let name = |i: usize| b(revs.pending[i].name.as_deref().unwrap_or_default());
    let mut found: Option<(usize, CommitRef)> = None;

    for (i, entry) in revs.pending.iter().enumerate() {
        if entry.item.has(UNINTERESTING) {
            continue;
        }
        let Some(commit) = deref_tag(revs.repo, Some(entry.item), None).and_then(|obj| obj.as_commit()) else {
            die!("Non commit {}?", name(i));
        };
        if let Some((found, _)) = found {
            die!("More than one commit to dig from: {} and {}?", name(i), name(found));
        }
        found = Some((i, commit));
    }

    let Some((_, commit)) = found else { die!("No commit specified?") };
    commit
}

/// `fill_line_ends()`: the offsets of the lines, and the end of the last one.
fn line_starts(data: &[u8]) -> Vec<usize> {
    let mut starts: Vec<usize> =
        std::iter::once(0).chain(data.iter().enumerate().filter(|(_, c)| **c == b'\n').map(|(i, _)| i + 1)).collect();
    if !data.is_empty() && !data.ends_with(b"\n") {
        starts.push(data.len());
    }
    starts
}

fn parse_lines(
    r: &'static Repository,
    commit: CommitRef,
    prefix: Option<&[u8]>,
    args: &StringList,
) -> Vec<LineLogData> {
    let index = r.index();
    let mut ranges: Vec<LineLogData> = Vec::new();

    for item in &args.items {
        let arg = &item.string[..];
        let Some(name_part) = skip_range_arg(arg).and_then(|rest| rest.strip_prefix(b":")).filter(|n| !n.is_empty())
        else {
            die!("-L argument not 'start,end:file' or ':funcname:file': {}", b(arg));
        };
        let range_part = &arg[..arg.len() - name_part.len() - 1];

        let full_name = prefix_path(r, prefix, name_part);

        let spec = DiffFilespec::new(&full_name[..]);
        let Some((oid, mode)) = get_tree_entry(r, &commit.object.oid, &full_name) else {
            die!("There is no path {} in the commit", b(&full_name));
        };
        spec.fill(&oid, true, mode);
        if !diff_populate_filespec(r, &spec, &PopulateOptions::default()) {
            die!("Cannot read blob {}", oid);
        }
        let data = spec.data();
        let starts = line_starts(&data);
        let lines = starts.len() as i64 - 1;

        let anchor = search_line_log_data(&ranges, &full_name)
            .ok()
            .and_then(|i| ranges[i].ranges.ranges.last())
            .map_or(1, |last| last.end + 1);

        let file = LineRangeFile { data: &data, nth_line: &|line| starts[line as usize], lines };
        let Some((mut begin, mut end)) = parse_range_arg(range_part, &file, anchor, &full_name, Some(&index)) else {
            die!("malformed -L argument '{}'", b(range_part));
        };
        if lines == 0 && (begin != 0 || end != 0) || lines < begin {
            die!("file {} has only {lines} lines", b(name_part));
        }
        if begin < 1 {
            begin = 1;
        }
        if end < 1 || lines < end {
            end = lines;
        }
        begin -= 1;
        line_log_data_insert(&mut ranges, full_name, begin, end);
    }

    for p in &mut ranges {
        Rc::make_mut(&mut p.ranges).sort_and_merge();
    }
    ranges
}

fn line_log_data_copy(list: &[LineLogData]) -> Vec<LineLogData> {
    list.iter().map(|r| LineLogData::new(r.path.clone(), r.ranges.clone())).collect()
}

/// merge two range sets across files
fn line_log_data_merge(a: &[LineLogData], b: &[LineLogData]) -> Vec<LineLogData> {
    let mut out = line_log_data_copy(a);
    for r in b {
        match search_line_log_data(&out, &r.path) {
            Ok(i) => out[i].ranges = Rc::new(RangeSet::union(&out[i].ranges, &r.ranges)),
            Err(i) => out.insert(i, LineLogData::new(r.path.clone(), r.ranges.clone())),
        }
    }
    out
}

fn add_line_range(revs: &mut RevInfo, commit: CommitRef, range: &[LineLogData]) {
    if range.is_empty() {
        return;
    }
    let new_line = match revs.line_log_data.get(&commit) {
        Some(old_line) => line_log_data_merge(old_line, range),
        None => line_log_data_copy(range),
    };
    revs.line_log_data.insert(commit, new_line);
}

fn same_paths_in_pathspec_and_range(pathspec: &Pathspec, range: &[LineLogData]) -> bool {
    pathspec.items.iter().map(|item| &item.match_).eq(range.iter().map(|r| &r.path))
}

fn parse_pathspec_from_ranges(range: &[LineLogData]) -> Pathspec {
    let paths: Vec<&[u8]> = range.iter().map(|r| &r.path[..]).collect();
    parse_pathspec(0, PATHSPEC_PREFER_FULL, Some(b""), &paths)
}

/// `line_log_init()`: starts to follow the ranges of the `-L` options from the only
/// commit that is pending.
pub fn line_log_init(rev: &mut RevInfo, prefix: Option<&[u8]>, args: &StringList) {
    let commit = check_single_commit(rev);
    let range = parse_lines(rev.diffopt.repo, commit, prefix, args);
    add_line_range(rev, commit, &range);
    rev.diffopt.pathspec = parse_pathspec_from_ranges(&range);
}

fn filter_diffs_for_paths(queue: &mut DiffQueue, range: &[LineLogData], keep_deletions: bool) {
    queue.retain(|p| if p.two.valid() { search_line_log_data(range, &p.two.path()).is_ok() } else { keep_deletions });
}

fn diff_might_be_rename(queue: &DiffQueue) -> bool {
    queue.iter().any(|p| !p.one.valid())
}

fn queue_diffs(
    range: &[LineLogData],
    opt: &mut DiffOptions,
    commit: CommitRef,
    parent: Option<CommitRef>,
) -> DiffQueue {
    let tree_oid = commit.tree_oid(opt.repo);
    let parent_tree_oid = parent.and_then(|parent| parent.tree_oid(opt.repo));

    if opt.detect_rename != 0 && !same_paths_in_pathspec_and_range(&opt.pathspec, range) {
        opt.pathspec = parse_pathspec_from_ranges(range);
    }
    opt.queue.clear();
    diff_tree_oid(parent_tree_oid.as_ref(), tree_oid.as_ref(), b"", opt);
    let queue = std::mem::take(&mut opt.queue);
    if opt.detect_rename == 0 || !diff_might_be_rename(&queue) {
        return queue;
    }

    // Build a private diff_options for rename detection so
    // that any user-specified options on the original opts
    // (e.g. pickaxe) cannot discard diff pairs needed for
    // rename tracking.  Similar to blame's find_rename().
    let mut rename_opts = DiffOptions::new(opt.repo);
    rename_opts.flags.recursive = true;
    rename_opts.detect_rename = opt.detect_rename;
    rename_opts.rename_score = opt.rename_score;
    rename_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
    diff_setup_done(&mut rename_opts);

    // must look at the full tree diff to detect renames
    diff_tree_oid(parent_tree_oid.as_ref(), tree_oid.as_ref(), b"", &mut rename_opts);

    filter_diffs_for_paths(&mut rename_opts.queue, range, true);
    diffcore_std(&mut rename_opts);
    filter_diffs_for_paths(&mut rename_opts.queue, range, false);
    let queue = std::mem::take(&mut rename_opts.queue);
    diff_free(&mut rename_opts);
    queue
}

/// Unlike most other functions, this destructively operates on
/// 'range'. Returns the touched ranges if there are any.
fn process_diff_filepair(
    repo: &'static Repository,
    pair: &DiffFilepair,
    range: &mut [LineLogData],
) -> Option<DiffRanges> {
    // Renames change the paths, so that the list may not be sorted.
    let two_path = pair.two.path();
    let rg = range.iter_mut().find(|rg| rg.path[..] == two_path[..])?;
    if rg.ranges.ranges.is_empty() {
        return None;
    }

    assert!(pair.two.oid_valid.get());
    diff_populate_filespec(repo, &pair.two, &PopulateOptions::default());
    let target = pair.two.data();
    let parent = pair.one.oid_valid.get().then(|| {
        diff_populate_filespec(repo, &pair.one, &PopulateOptions::default());
        pair.one.data()
    });

    let one_path = pair.one.path();
    let Some(diff) = collect_diff(parent.as_deref().map_or(b"", |data| data), &target) else {
        die!("unable to generate diff for {}", b(&one_path));
    };

    // NEEDSWORK should apply some heuristics to prevent mismatches
    rg.path = one_path.to_vec();

    let (mapped, touched) = rg.ranges.map_across_diff(&diff);
    rg.ranges = Rc::new(mapped);

    (!touched.parent.ranges.is_empty()).then_some(touched)
}

fn diff_filepair_dup(pair: &DiffFilepair) -> Rc<DiffFilepair> {
    DiffFilepair::new(pair.one.clone(), pair.two.clone())
}

/// Returns the ranges in the parent, and whether the commit changed any.
fn process_all_files(
    repo: &'static Repository,
    queue: &DiffQueue,
    range: &mut [LineLogData],
) -> (Vec<LineLogData>, bool) {
    let mut range_out = line_log_data_copy(range);
    let mut changed = false;

    for pair in queue {
        let Some(pairdiff) = process_diff_filepair(repo, pair, &mut range_out) else { continue };
        // Store away the diff for later output.  We
        // tuck it in the ranges we got as _input_,
        // since that's the commit that caused the
        // diff.
        //
        // NEEDSWORK not enough when we get around to
        // doing something interesting with merges;
        // currently each invocation on a merge parent
        // trashes the previous one's diff.
        //
        // NEEDSWORK tramples over data structures not owned here
        changed = true;
        let path = pair.two.path();
        let rg = range.iter_mut().find(|rg| rg.path[..] == path[..]).expect("the output has the paths of the input");
        rg.pair = Some(diff_filepair_dup(pair));
        rg.diff = pairdiff;
    }

    // Keep the list usable for binary searches after renames.
    range_out.sort_by(|a, b| a.path.cmp(&b.path));
    (range_out, changed)
}

/// `line_log_queue_pairs()`: queues the changes of the ranges in a commit.
pub fn line_log_queue_pairs(rev: &mut RevInfo, commit: CommitRef) {
    let Some(range) = rev.line_log_data.get(&commit) else { return };
    for r in range {
        if let Some(pair) = &r.pair {
            let p = diff_filepair_dup(pair);
            *p.line_ranges.borrow_mut() = Some(r.ranges.clone());
            rev.diffopt.queue.push(p);
        }
    }
}

fn bloom_filter_check(rev: &RevInfo, commit: CommitRef, range: &[LineLogData]) -> bool {
    if commit.parents().is_none() || !rev.has_bloom_filter_settings() {
        return true;
    }
    let (Some(settings), Some(filter)) = (get_bloom_filter_settings(rev.repo), get_bloom_filter(rev.repo, commit))
    else {
        return true;
    };

    // An unusable filter does not exclude anything.
    range.iter().any(|r| filter.contains(&BloomKey::new(&r.path, &settings)) != Some(false))
}

fn process_ranges_ordinary_commit(rev: &mut RevInfo, commit: CommitRef, range: &mut [LineLogData]) -> bool {
    let parent = list_iter(commit.parents()).next();
    let queue = queue_diffs(range, &mut rev.diffopt, commit, parent);
    let (parent_range, changed) = process_all_files(rev.diffopt.repo, &queue, range);

    if let Some(parent) = parent {
        add_line_range(rev, parent, &parent_range);
    }
    changed
}

fn process_ranges_merge_commit(rev: &mut RevInfo, commit: CommitRef, range: &mut [LineLogData]) -> bool {
    let nparents = if rev.first_parent_only { 1 } else { usize::MAX };
    let mut cand = Vec::new();

    for parent in list_iter(commit.parents()).take(nparents) {
        let queue = queue_diffs(range, &mut rev.diffopt, commit, Some(parent));

        let (parent_range, changed) = process_all_files(rev.diffopt.repo, &queue, range);
        if !changed {
            // This parent can take all the blame, so we
            // don't follow any other path in history
            add_line_range(rev, parent, &parent_range);
            list_free(commit.parents());
            commit.set_parents(list_from([parent]));
            return false;
        }
        cand.push((parent, parent_range));
    }

    // No single parent took the blame.  We add the candidates
    // from the above loop to the parents.
    for (parent, parent_range) in &cand {
        add_line_range(rev, *parent, parent_range);
    }
    true

    // NEEDSWORK evil merge detection stuff
}

/// `line_log_process_ranges_arbitrary_commit()`: passes the ranges of a commit on
/// to its parents. Returns whether the commit changed them.
pub fn line_log_process_ranges_arbitrary_commit(rev: &mut RevInfo, commit: CommitRef) -> bool {
    let mut changed = false;

    // The ranges are put back below, except where C clears them.
    if let Some(mut range) = rev.line_log_data.remove(&commit) {
        range.iter().for_each(|r| r.ranges.check_invariants());
        let parents: Vec<CommitRef> = list_iter(commit.parents()).take(2).collect();
        if !parents.is_empty() && !bloom_filter_check(rev, commit, &range) {
            add_line_range(rev, parents[0], &range);
        } else if parents.len() > 1 {
            changed = process_ranges_merge_commit(rev, commit, &mut range);
        } else {
            changed = process_ranges_ordinary_commit(rev, commit, &mut range);
            rev.line_log_data.insert(commit, range);
        }
    }

    if !changed {
        commit.object.set_flags(TREESAME);
    }
    changed
}

fn line_log_rewrite_one(_rev: &mut RevInfo, pp: &Cell<CommitRef>) -> RewriteResult {
    loop {
        let p = pp.get();
        let mut parents = list_iter(p.parents());
        let parent = parents.next();
        if parents.next().is_some() || p.object.has(UNINTERESTING) || !p.object.has(TREESAME) {
            return RewriteResult::Ok;
        }
        let Some(parent) = parent else { return RewriteResult::NoParents };
        pp.set(parent);
    }
}

/// `line_log_filter()`: keeps the commits of a limited list that changed the
/// ranges.
pub fn line_log_filter(rev: &mut RevInfo) {
    let list = rev.commits.take();
    let commits: Vec<CommitRef> = list_iter(list).collect();
    list_free(list);

    let kept: Vec<CommitRef> =
        commits.into_iter().filter(|commit| line_log_process_ranges_arbitrary_commit(rev, *commit)).collect();
    for commit in &kept {
        rev.rewrite_parents_with(*commit, line_log_rewrite_one);
    }

    let mut tail = &rev.commits;
    for commit in kept {
        tail = list_append(commit, tail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ranges: &[(i64, i64)]) -> RangeSet {
        RangeSet { ranges: ranges.iter().map(|&(start, end)| Range { start, end }).collect() }
    }

    #[test]
    fn sets_of_ranges() {
        let mut rs = set(&[(8, 9), (1, 3), (3, 4), (5, 5), (2, 6)]);
        rs.sort_and_merge();
        assert_eq!(rs, set(&[(1, 6), (8, 9)]));
        assert_eq!(RangeSet::union(&rs, &set(&[(0, 0), (6, 8), (12, 13)])), set(&[(1, 9), (12, 13)]));
        assert_eq!(RangeSet::difference(&rs, &set(&[(0, 2), (4, 5)])), set(&[(2, 4), (5, 6), (8, 9)]));
        assert_eq!(RangeSet::difference(&rs, &set(&[(0, 20)])), set(&[]));
    }

    #[test]
    fn ranges_move_across_a_diff() {
        let diff = collect_diff(b"a\nb\nc\nd\n", b"a\nX\nY\nb\nc\nD\n").unwrap();
        assert_eq!((diff.parent.clone(), diff.target.clone()), (set(&[(1, 1), (3, 4)]), set(&[(1, 3), (5, 6)])));
        let (mapped, touched) = set(&[(3, 6)]).map_across_diff(&diff);
        assert_eq!((mapped, touched.target), (set(&[(1, 4)]), set(&[(5, 6)])));
    }
}
