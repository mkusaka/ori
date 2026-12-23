//! Comparing two series of patches. Ported from range-diff.c.

use crate::apply::{Patch, parse_git_diff_header};
use crate::commit::{clear_commit_marks, lookup_commit_reference};
use crate::ctype::isspace;
use crate::diff::{
    ColorDiff, DIFF_FORMAT_NO_OUTPUT, DIFF_FORMAT_PATCH, DiffOptions, diff_flush, diff_free, diff_setup_done,
    diffcore_std,
};
use crate::diffcore::{DiffFilespec, FileData, diff_queue};
use crate::environment::DEFAULT_ABBREV;
use crate::hash::ObjectId;
use crate::linear_assignment::{COST_MAX, compute_assignment};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::pager::decimal_width;
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::regex::REG_EXTENDED;
use crate::repository::the_repository;
use crate::revision::{ALL_REV_FLAGS, RevInfo, UNINTERESTING, setup_revisions};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::strbuf::{self, add_humanised_bytes};
use crate::usage::b;
use crate::userdiff::{UserdiffDriver, UserdiffFuncname};
use crate::wrapper::close;
use crate::xdiff::{XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_outf;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

pub const RANGE_DIFF_CREATION_FACTOR_DEFAULT: i32 = 60;
/// 4GB
pub const RANGE_DIFF_MAX_MEMORY_DEFAULT: usize = 4 << 30;

/// A much higher value than the default, when we KNOW we are comparing
/// the same series (e.g., used when format-patch calls range-diff).
pub const CREATION_FACTOR_FOR_THE_SAME_SERIES: i32 = 999;

/// `struct range_diff_options`
pub struct RangeDiffOptions<'a> {
    pub creation_factor: i32,
    pub dual_color: bool,
    pub left_only: bool,
    pub right_only: bool,
    pub include_merges: bool,
    pub max_memory: usize,
    pub diffopt: Option<&'a DiffOptions>,
    pub log_arg: &'a [Vec<u8>],
}

/// `struct patch_util`, and the text of the patch
struct PatchUtil {
    patch: Vec<u8>,
    shown: bool,
    diffsize: i32,
    /// where the diff starts in the patch
    diff_offset: usize,
    /// the index of the matching item in the other branch
    matching: Option<usize>,
    oid: ObjectId,
}

impl PatchUtil {
    fn diff(&self) -> &[u8] {
        self.patch.get(self.diff_offset..).unwrap_or_default()
    }

    /// Finishes a patch, which is a C string.
    fn finish(mut self, mut buf: Vec<u8>) -> PatchUtil {
        buf.truncate(cstr(&buf).len());
        self.patch = buf;
        self
    }
}

fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Reads the patches of a range.
fn read_patches(range: &[u8], log_arg: &[Vec<u8>], include_merges: bool) -> Option<Vec<PatchUtil>> {
    let args = [
        "log",
        "--no-color",
        "-p",
        "--reverse",
        "--date-order",
        "--decorate=no",
        "--no-prefix",
        "--submodule=short",
        // Choose indicators that are not used anywhere
        // else in diffs, but still look reasonable
        // (e.g. will not be confusing when debugging)
        "--output-indicator-new=>",
        "--output-indicator-old=<",
        "--output-indicator-context=#",
        "--no-abbrev-commit",
        "--pretty=medium",
        "--show-notes-by-default",
    ];
    let mut cp = ChildProcess { out: -1, no_stdin: true, git_cmd: true, ..ChildProcess::default() };
    cp.args.extend(args.iter().map(|arg| arg.as_bytes().to_vec()));
    if !include_merges {
        cp.args.push(b"--no-merges".to_vec());
    }
    cp.args.push(range.to_vec());
    cp.args.extend_from_slice(log_arg);

    if start_command(&mut cp) != 0 {
        error_errno!("could not start `log`");
        return None;
    }
    let mut contents = Vec::new();
    if strbuf::read(&mut contents, cp.out, 0) < 0 {
        error_errno!("could not read `log` output");
        finish_command(&mut cp);
        return None;
    }
    close(cp.out);
    if finish_command(&mut cp) != 0 {
        return None;
    }

    parse_patches(&contents, include_merges)
}

/// The part of `read_patches()` that parses the output of `git log`.
fn parse_patches(mut contents: &[u8], include_merges: bool) -> Option<Vec<PatchUtil>> {
    let mut list = Vec::new();
    let mut current: Option<PatchUtil> = None;
    let mut buf = Vec::new();
    let mut in_header = true;
    let mut current_filename: Option<Vec<u8>> = None;
    while !contents.is_empty() {
        let mut len = contents.iter().position(|&c| c == b'\n').map_or(contents.len(), |eol| eol + 1);
        let whole_line = &contents[..len];
        let line = cstr(whole_line.strip_suffix(b"\n").unwrap_or(whole_line));

        if let Some(p) = line.strip_prefix(b"commit ") {
            if let Some(util) = current.take() {
                list.push(util.finish(std::mem::take(&mut buf)));
            }
            let p = if include_merges { &p[..find(p, b" (from ").unwrap_or(p.len())] } else { p };
            let Some(oid) = repo_get_oid(the_repository(), p) else {
                error!("could not parse commit '{}'", b(p));
                return None;
            };
            current =
                Some(PatchUtil { patch: Vec::new(), shown: false, diffsize: 0, diff_offset: 0, matching: None, oid });
            in_header = true;
            contents = &contents[len..];
            continue;
        }

        let Some(util) = &mut current else {
            error!("could not parse first line of `log` output: did not start with 'commit ': '{}'", b(line));
            return None;
        };

        if line.starts_with(b"diff --git") {
            in_header = false;
            buf.push(b'\n');
            if util.diff_offset == 0 {
                util.diff_offset = buf.len();
            }
            let mut patch = Patch::default();
            match parse_git_diff_header(b"", None, &mut 0, 0, contents, len, &mut patch) {
                Ok(header_len) => len = header_len,
                Err(_) => {
                    error!("could not parse git header '{}'", b(whole_line));
                    return None;
                }
            }
            let old_name = patch.old_name.unwrap_or_default();
            let new_name = patch.new_name.unwrap_or_default();
            buf.extend_from_slice(b" ## ");
            if patch.is_new > 0 {
                addf!(&mut buf, "{} (new)", b(&new_name));
            } else if patch.is_delete > 0 {
                addf!(&mut buf, "{} (deleted)", b(&old_name));
            } else if patch.is_rename {
                addf!(&mut buf, "{} => {}", b(&old_name), b(&new_name));
            } else {
                buf.extend_from_slice(&new_name);
            }
            current_filename = Some(if patch.is_delete > 0 { old_name } else { new_name });

            if patch.new_mode != 0 && patch.old_mode != 0 && patch.old_mode != patch.new_mode {
                addf!(&mut buf, " (mode change {:06o} => {:06o})", patch.old_mode, patch.new_mode);
            }
            buf.extend_from_slice(b" ##");
        } else if in_header {
            if line.starts_with(b"Author: ") {
                addf!(&mut buf, " ## Metadata ##\n{}\n\n ## Commit message ##\n", b(line));
            } else if line.starts_with(b"Notes")
                && let Some(title) = line.strip_suffix(b":")
            {
                // strip the trailing colon
                addf!(&mut buf, "\n\n ## {} ##\n", b(title));
            } else if line.starts_with(b"    ") {
                let text = &whole_line[..len - 1];
                let end = text.iter().rposition(|&c| !isspace(c)).map_or(0, |last| last + 1);
                buf.extend_from_slice(&text[..end]);
                buf.push(b'\n');
            }
            contents = &contents[len..];
            continue;
        } else if let Some(p) = line.strip_prefix(b"@@ ") {
            buf.extend_from_slice(b"@@");
            let rest = find(p, b"@@").map_or(&b""[..], |at| &p[at + 2..]);
            if let Some(name) = &current_filename
                && !rest.is_empty()
            {
                addf!(&mut buf, " {}:", b(name));
            }
            buf.extend_from_slice(rest);
        } else {
            let (indicator, rest) = match line {
                // A completely blank (not ' \n', which is context)
                // line is not valid in a diff.  We skip it
                // silently, because this neatly handles the blank
                // separator line between commits in git-log
                // output.
                [] => {
                    contents = &contents[len..];
                    continue;
                }
                [b'>', rest @ ..] => (b'+', rest),
                [b'<', rest @ ..] => (b'-', rest),
                [b'#', rest @ ..] => (b' ', rest),
                _ => (b' ', line),
            };
            buf.push(indicator);
            buf.extend_from_slice(rest);
        }

        buf.push(b'\n');
        util.diffsize += 1;
        contents = &contents[len..];
    }
    list.extend(current.map(|util| util.finish(buf)));
    Some(list)
}

/// The patches with each diff. If several have the same, the one that is found
/// first depends on the reorganizations of the hash table in upstream, each of
/// which reverses their order.
struct DiffMap<'a> {
    /// The first one is found first.
    patches: HashMap<&'a [u8], VecDeque<usize>>,
    len: usize,
    table_size: usize,
}

impl<'a> DiffMap<'a> {
    const INITIAL_SIZE: usize = 64;

    fn grow_at(&self) -> usize {
        self.table_size * 80 / 100
    }

    fn rehash(&mut self, table_size: usize) {
        self.table_size = table_size;
        for patches in self.patches.values_mut() {
            patches.make_contiguous().reverse();
        }
    }

    fn add(&mut self, diff: &'a [u8], i: usize) {
        self.patches.entry(diff).or_default().push_front(i);
        self.len += 1;
        if self.len > self.grow_at() {
            self.rehash(self.table_size * 4);
        }
    }

    fn remove(&mut self, diff: &[u8]) -> Option<usize> {
        let i = self.patches.get_mut(diff)?.pop_front()?;
        self.len -= 1;
        if self.table_size > Self::INITIAL_SIZE && self.len < self.grow_at() / 5 {
            self.rehash(self.table_size / 4);
        }
        Some(i)
    }
}

fn find_exact_matches(a: &mut [PatchUtil], b: &mut [PatchUtil]) {
    // First, add the patches of a to a hash map
    let mut map = DiffMap { patches: HashMap::new(), len: 0, table_size: DiffMap::INITIAL_SIZE };
    for (i, util) in a.iter().enumerate() {
        map.add(util.diff(), i);
    }

    // Now try to find exact matches in b
    let mut matches = Vec::new();
    for (i, util) in b.iter_mut().enumerate() {
        if let Some(other) = map.remove(util.diff()) {
            util.matching = Some(other);
            matches.push((other, i));
        }
    }
    for (other, i) in matches {
        a[other].matching = Some(i);
    }
}

/// The number of lines of the diff
fn diffsize(a: &[u8], b: &[u8]) -> i32 {
    let mut count = 0;
    let cfg = XdEmitConf { ctxlen: 3, ..XdEmitConf::default() };
    let diffed = xdi_diff_outf(
        a,
        b,
        Some(&|count: &mut i32, _, _, _, _, _| *count += 1),
        Some(&|count: &mut i32, _| {
            *count += 1;
            false
        }),
        &mut count,
        &XpParam::default(),
        &cfg,
    );
    if diffed.is_err() {
        error!("failed to generate diff");
        return COST_MAX;
    }
    count
}

fn get_correspondences(a: &mut [PatchUtil], b: &mut [PatchUtil], creation_factor: i32, max_memory: usize) {
    let n = a.len() + b.len();
    let cost_size = n.checked_mul(n).and_then(|size| Some((size, size.checked_mul(size_of::<i32>())?)));
    let Some((cost_size, cost_bytes)) = cost_size else { die!("size_t overflow: {} * {}", n, n) };
    if cost_bytes >= max_memory {
        let (mut cost, mut max) = (Vec::new(), Vec::new());
        add_humanised_bytes(&mut cost, cost_bytes as i64, false);
        add_humanised_bytes(&mut max, max_memory as i64, false);
        die!(
            "range-diff: unable to compute the range-diff, since it exceeds the maximum memory for the cost matrix: \
             {} ({} bytes) needed, limited to {} ({} bytes)",
            crate::usage::b(&cost),
            cost_bytes,
            crate::usage::b(&max),
            max_memory
        );
    }
    let mut cost = vec![0; cost_size];
    let mut a2b = vec![0; n];
    let mut b2a = vec![0; n];

    let creation_cost = |util: &PatchUtil| match util.matching {
        None => util.diffsize.wrapping_mul(creation_factor) / 100,
        Some(_) => COST_MAX,
    };
    for (i, a_util) in a.iter().enumerate() {
        for (j, b_util) in b.iter().enumerate() {
            cost[i + n * j] = match (a_util.matching, b_util.matching) {
                (Some(matching), _) if matching == j => 0,
                (None, None) => diffsize(a_util.diff(), b_util.diff()),
                _ => COST_MAX,
            };
        }
        for j in b.len()..n {
            cost[i + n * j] = creation_cost(a_util);
        }
    }
    for (j, b_util) in b.iter().enumerate() {
        for i in a.len()..n {
            cost[i + n * j] = creation_cost(b_util);
        }
    }

    compute_assignment(&cost, &mut a2b, &mut b2a);

    for (i, a_util) in a.iter_mut().enumerate() {
        if let Some(j) = usize::try_from(a2b[i]).ok().filter(|&j| j < b.len()) {
            a_util.matching = Some(j);
            b[j].matching = Some(i);
        }
    }
}

fn abbrev(opts: &DiffOptions, oid: &ObjectId) -> String {
    let abbrev = if opts.abbrev < 0 { DEFAULT_ABBREV.get() } else { opts.abbrev };
    repo_find_unique_abbrev(opts.repo, oid, abbrev)
}

/// Prints the lines with the numbers and names of the patches.
struct PairHeaders {
    patch_no_width: usize,
    dashes: String,
}

impl PairHeaders {
    /// `output_pair_header()`
    fn show(&mut self, opts: &DiffOptions, a_util: Option<(usize, &PatchUtil)>, b_util: Option<(usize, &PatchUtil)>) {
        let color_reset = opts.color(ColorDiff::Reset);
        let color_old = opts.color(ColorDiff::FileOld);
        let color_new = opts.color(ColorDiff::FileNew);
        let color_commit = opts.color(ColorDiff::Commit);
        let Some((_, first)) = a_util.or(b_util) else { BUG!("there is no patch to show") };

        if self.dashes.is_empty() {
            self.dashes = "-".repeat(abbrev(opts, &first.oid).len());
        }

        let (color, status) = match (a_util, b_util) {
            (_, None) => (color_old, '<'),
            (None, _) => (color_new, '>'),
            (Some((_, a)), Some((_, b))) => (color_commit, if a.patch != b.patch { '!' } else { '=' }),
        };
        let changed = status == '!';
        let number = |util: Option<(usize, &PatchUtil)>| {
            let (i, name) = match util {
                None => ("-".into(), self.dashes.clone()),
                Some((i, util)) => ((i + 1).to_string(), abbrev(opts, &util.oid)),
            };
            format!("{i:>0$}:  {name}", self.patch_no_width)
        };

        let mut buf = if changed { color_old } else { color }.to_vec();
        addf!(&mut buf, "{} ", number(a_util));
        if changed {
            addf!(&mut buf, "{}{}", b(color_reset), b(color));
        }
        addf!(&mut buf, "{status}");
        if changed {
            addf!(&mut buf, "{}{}", b(color_reset), b(color_new));
        }
        addf!(&mut buf, " {}", number(b_util));

        if let Some(commit) = lookup_commit_reference(opts.repo, &first.oid) {
            if changed {
                addf!(&mut buf, "{}{}", b(color_reset), b(color));
            }
            buf.push(b' ');
            pp_commit_easy(CmitFmt::Oneline, commit, &mut buf);
        }
        addf!(&mut buf, "{}\n", b(color_reset));

        opts.out().write(&buf);
    }
}

fn get_filespec(name: &[u8], data: &[u8], driver: &Rc<UserdiffDriver>) -> Rc<DiffFilespec> {
    let spec = DiffFilespec::new(name);
    spec.fill(&the_repository().null_oid(), false, 0o100644);
    spec.data.replace(Some(Rc::new(FileData::Lent(data.to_vec()))));
    spec.size.set(data.len() as u64);
    spec.is_stdin.set(true);
    spec.driver.replace(Some(driver.clone()));
    spec
}

fn output(a: &mut [PatchUtil], b: &[PatchUtil], range_diff_opts: &RangeDiffOptions<'_>) {
    let mut opts = match range_diff_opts.diffopt {
        Some(opts) => opts.copy(),
        None => DiffOptions::new(the_repository()),
    };
    opts.no_free = true;
    if opts.output_format == 0 {
        opts.output_format = DIFF_FORMAT_PATCH;
    }
    opts.flags.suppress_diff_headers = true;
    opts.flags.dual_color_diffed_diffs = range_diff_opts.dual_color;
    opts.flags.suppress_hunk_header_line_count = true;
    opts.output_prefix = Some(Rc::new(|_| b"    ".to_vec()));
    diff_setup_done(&mut opts);

    let mut section_headers = UserdiffDriver::default();
    section_headers.funcname =
        UserdiffFuncname { pattern: Some(b"^ ## (.*) ##$\n^.?@@ (.*)$".into()), cflags: REG_EXTENDED };
    let section_headers = Rc::new(section_headers);
    let mut headers =
        PairHeaders { patch_no_width: decimal_width(1 + a.len().max(b.len()) as u64), dashes: String::new() };

    // We assume the user is really more interested in the second argument
    // ("newer" version). To that end, we print the output in the order of
    // the RHS (the `b` parameter). To put the LHS (the `a` parameter)
    // commits that are no longer in the RHS into a good place, we place
    // them once we have shown all of their predecessors in the LHS.
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        // Skip all the already-shown commits from the LHS.
        while a.get(i).is_some_and(|util| util.shown) {
            i += 1;
        }

        // Show unmatched LHS commit whose predecessors were shown.
        if let Some(a_util) = a.get(i).filter(|util| util.matching.is_none()) {
            if !range_diff_opts.right_only {
                headers.show(&opts, Some((i, a_util)), None);
            }
            i += 1;
            continue;
        }

        // Show unmatched RHS commits.
        while let Some(b_util) = b.get(j).filter(|util| util.matching.is_none()) {
            if !range_diff_opts.left_only {
                headers.show(&opts, None, Some((j, b_util)));
            }
            j += 1;
        }

        // Show matching LHS/RHS pair.
        if let Some(b_util) = b.get(j)
            && let Some(matching) = b_util.matching
        {
            let a_util = &mut a[matching];
            headers.show(&opts, Some((matching, a_util)), Some((j, b_util)));
            if opts.output_format & DIFF_FORMAT_NO_OUTPUT == 0 {
                // `patch_diff()`
                let one = get_filespec(b"a", &a_util.patch, &section_headers);
                let two = get_filespec(b"b", &b_util.patch, &section_headers);
                diff_queue(&mut opts.queue, one, two);
                diffcore_std(&mut opts);
                diff_flush(&mut opts);
            }
            a_util.shown = true;
            j += 1;
        }
    }
    opts.no_free = false;
    diff_free(&mut opts);
}

/// `show_range_diff()`: compares series of commits in `range1` and `range2`.
pub fn show_range_diff(range1: &[u8], range2: &[u8], opts: &RangeDiffOptions<'_>) -> i32 {
    if opts.left_only && opts.right_only {
        return error!("options '{}' and '{}' cannot be used together", "--left-only", "--right-only");
    }
    let Some(mut branch1) = read_patches(range1, opts.log_arg, opts.include_merges) else {
        return error!("could not parse log for '{}'", b(range1));
    };
    let Some(mut branch2) = read_patches(range2, opts.log_arg, opts.include_merges) else {
        return error!("could not parse log for '{}'", b(range2));
    };

    find_exact_matches(&mut branch1, &mut branch2);
    get_correspondences(&mut branch1, &mut branch2, opts.creation_factor, opts.max_memory);
    output(&mut branch1, &branch2, opts);
    0
}

impl RevInfo {
    /// Shows the title and the range-diff of `git format-patch --range-diff`, if
    /// it was asked for.
    pub fn show_range_diff(&self) {
        let (Some(rdiff1), Some(rdiff2)) = (&self.rdiff1, &self.rdiff2) else { return };
        // Pass minimum required diff-options to range-diff; others
        // can be added later if deemed desirable.
        let mut opts = DiffOptions::new(the_repository());
        opts.file = self.diffopt.file.clone();
        opts.use_color = self.diffopt.use_color;
        diff_setup_done(&mut opts);
        let range_diff_opts = RangeDiffOptions {
            creation_factor: self.creation_factor,
            dual_color: true,
            left_only: false,
            right_only: false,
            include_merges: false,
            max_memory: RANGE_DIFF_MAX_MEMORY_DEFAULT,
            diffopt: Some(&opts),
            log_arg: &self.rdiff_log_arg,
        };
        self.diffopt.out().write(&[self.rdiff_title.as_deref().unwrap_or_default(), b"\n"].concat());
        show_range_diff(rdiff1, rdiff2, &range_diff_opts);
    }
}

/// `is_range_diff_range()`: whether the given argument is usable as a range
/// argument of `git range-diff`, e.g. A..B.
pub fn is_range_diff_range(arg: &[u8]) -> bool {
    let mut revs = RevInfo::new(the_repository(), None);
    let args = vec![Vec::new(), arg.to_vec(), b"--".to_vec()];
    if setup_revisions(args, &mut revs, None).len() != 1 {
        return false;
    }
    let negative = revs.pending.iter().filter(|entry| entry.item.has(UNINTERESTING)).count();
    let positive = revs.pending.len() - negative;
    for commit in revs.pending.iter().filter_map(|entry| entry.item.as_commit()) {
        clear_commit_marks(commit, ALL_REV_FLAGS);
    }
    negative > 0 && positive > 0
}
