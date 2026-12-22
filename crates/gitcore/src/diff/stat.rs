//! `--stat`, `--numstat`, `--shortstat` and `--dirstat`.

use super::*;
use crate::diffcore::DiffFilepair;
use crate::diffcore_delta::count_changes;
use crate::object::{S_IFLNK, S_IFMT};
use crate::pager::{decimal_width, term_columns};
use crate::quote::{quote_c_style, write_name_quoted};
use crate::strbuf;
use crate::usage::b;
use crate::utf8::{utf8_strnwidth, utf8_strwidth, utf8_width};

/// `struct diffstat_file`
#[derive(Default, Debug)]
pub struct DiffstatFile {
    /// Set for renames
    pub from_name: Option<Vec<u8>>,
    pub name: Vec<u8>,
    pub(super) print_name: Option<Vec<u8>>,
    pub(super) comments: Option<&'static str>,
    pub is_unmerged: bool,
    pub is_binary: bool,
    pub is_interesting: bool,
    pub added: u64,
    pub deleted: u64,
}

impl DiffstatFile {
    /// `fill_print_name()`
    fn print_name(&mut self) -> &[u8] {
        self.print_name.get_or_insert_with(|| {
            let mut pname = Vec::new();
            match &self.from_name {
                Some(from) => pprint_rename(&mut pname, from, &self.name),
                None => _ = quote_c_style(&self.name, &mut pname, 0),
            }
            if let Some(comments) = self.comments {
                addf!(pname, " ({})", comments);
            }
            pname
        })
    }

    /// Whether nothing is to be shown.
    fn is_hidden(&self) -> bool {
        !self.is_interesting && self.added.wrapping_add(self.deleted) == 0
    }
}

pub(super) fn pprint_rename(name: &mut Vec<u8>, a: &[u8], b: &[u8]) {
    if quote_c_style(a, &mut Vec::new(), 0) || quote_c_style(b, &mut Vec::new(), 0) {
        quote_c_style(a, name, 0);
        name.extend_from_slice(b" => ");
        quote_c_style(b, name, 0);
        return;
    }

    // Find common prefix
    let common = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let pfx_length = a[..common].iter().rposition(|&c| c == b'/').map_or(0, |p| p + 1);

    // Find common suffix
    //
    // If there is a common prefix, it must end in a slash. In
    // that case we let this loop run 1 into the prefix to see the
    // same slash.
    //
    // If there is no common prefix, we cannot do this as it would
    // underrun the input strings.
    let start = pfx_length - usize::from(pfx_length > 0);
    let common = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let sfx_length = a[a.len() - common..].iter().position(|&c| c == b'/').map_or(0, |p| common - p);

    // pfx{mid-a => mid-b}sfx
    // {pfx-a => pfx-b}sfx
    // pfx{sfx-a => sfx-b}
    // name-a => name-b
    let a_midlen = a.len().saturating_sub(pfx_length + sfx_length);
    let b_midlen = b.len().saturating_sub(pfx_length + sfx_length);

    let braces = pfx_length + sfx_length > 0;
    if braces {
        name.extend_from_slice(&a[..pfx_length]);
        name.push(b'{');
    }
    name.extend_from_slice(&a[pfx_length..pfx_length + a_midlen]);
    name.extend_from_slice(b" => ");
    name.extend_from_slice(&b[pfx_length..pfx_length + b_midlen]);
    if braces {
        name.push(b'}');
        name.extend_from_slice(&a[a.len() - sfx_length..]);
    }
}

fn scale_linear(it: i32, width: i32, max_change: u64) -> i32 {
    if it == 0 {
        return 0;
    }
    // make sure that at least one '-' or '+' is printed if
    // there is any change to this path. The easiest way is to
    // scale linearly as if the allotted width is one column shorter
    // than it is, and then add 1 to the result.
    1 + (i64::from(it) * i64::from(width - 1) / max_change as i32 as i64) as i32
}

fn show_graph(out: &mut Vec<u8>, ch: u8, cnt: i32, set: &[u8], reset: &[u8]) {
    if cnt <= 0 {
        return;
    }
    out.extend_from_slice(set);
    strbuf::addchars(out, ch, cnt);
    out.extend_from_slice(reset);
}

fn stat_summary(files: i32, insertions: i32, deletions: i32) -> Vec<u8> {
    let s = |n: i32| if n == 1 { "" } else { "s" };
    let mut sb = format!(" {files} file{} changed", s(files));

    // For binary diff, the caller may want to print "x files
    // changed" with insertions == 0 && deletions == 0.
    //
    // Not omitting "0 insertions(+), 0 deletions(-)" in this case
    // is probably less confusing (i.e skip over "2 files changed
    // but nothing about added/removed lines? Is this a bug in Git?").
    if insertions != 0 || deletions == 0 {
        sb += &format!(", {insertions} insertion{}(+)", s(insertions));
    }
    if deletions != 0 || insertions == 0 {
        sb += &format!(", {deletions} deletion{}(-)", s(deletions));
    }
    sb.push('\n');
    sb.into_bytes()
}

fn print_stat_summary_inserts_deletes(options: &mut DiffOptions, files: i32, insertions: i32, deletions: i32) {
    if files == 0 {
        assert!(insertions == 0 && deletions == 0);
        options.emit(DiffSymbol::StatsSummaryNoFiles, b"", 0);
        return;
    }
    options.emit(DiffSymbol::StatsSummaryInsertsDeletes, &stat_summary(files, insertions, deletions), 0);
}

/// Writes the summary line to a stream.
pub fn print_stat_summary(fp: &mut Stream, files: i32, insertions: i32, deletions: i32) {
    if files == 0 {
        assert!(insertions == 0 && deletions == 0);
        fp.write(b" 0 files changed\n");
    } else {
        fp.write(&stat_summary(files, insertions, deletions));
    }
}

/// Like `utf8_width()`, but guaranteed safe for use in loops that subtract
/// per-character widths: advances by one byte on invalid UTF-8, returning width 1
/// (matching the fallback in `utf8_strwidth()`), and returns 0 for control
/// characters (matching `utf8_strnwidth()` which skips them).
fn utf8_ish_width(start: &mut &[u8]) -> i32 {
    match utf8_width(start) {
        None => {
            *start = &start[1..];
            1
        }
        Some(w) => w.max(0),
    }
}

pub(super) fn show_stats(data: &mut Diffstat, options: &mut DiffOptions) {
    if data.is_empty() {
        return;
    }
    let line_prefix = options.prefix();
    let mut count = if options.stat_count != 0 { options.stat_count } else { data.len() as i32 };

    let reset = options.color(ColorDiff::Reset);
    let add_c = options.color(ColorDiff::FileNew);
    let del_c = options.color(ColorDiff::FileOld);

    // Find the longest filename and max number of changes
    let mut max_change = 0u64;
    let mut max_len = 0;
    let mut number_width = 0;
    let mut bin_width = 0;
    let mut i = 0;
    while (i as i32) < count && i < data.len() {
        let file = &mut data[i];
        i += 1;
        let change = file.added.wrapping_add(file.deleted);
        if file.is_hidden() {
            count += 1; // not shown == room for one more
            continue;
        }
        max_len = max_len.max(utf8_strwidth(file.print_name()));

        if file.is_unmerged {
            // "Unmerged" is 8 characters
            bin_width = bin_width.max(8);
            continue;
        }
        if file.is_binary {
            // "Bin XXX -> YYY bytes"
            let w = 14 + decimal_width(file.added) + decimal_width(file.deleted);
            bin_width = bin_width.max(w as i32);
            // Display change counts aligned with "Bin"
            number_width = 3;
            continue;
        }
        max_change = max_change.max(change);
    }
    let count = i; // where we can stop scanning in data->files[]

    // We have width = stat_width or term_columns() columns total minus the
    // length of line_prefix skipping ANSI escape codes to get the display
    // width (e.g., skip ANSI-colored strings in "log --graph --stat").
    // We want a maximum of min(max_len, stat_name_width) for the name part.
    // We want a maximum of min(max_change, stat_graph_width) for the +- part.
    // We also need 1 for " " and 4 + decimal_width(max_change)
    // for " | NNNN " and one the empty column at the end, altogether
    // 6 + decimal_width(max_change).
    //
    // If there's not enough space, we will use the smaller of
    // stat_name_width (if set) and 5/8*width for the filename,
    // and the rest for constant elements + graph part, but no more
    // than stat_graph_width for the graph part.
    // (5/8 gives 50 for filename and 30 for the constant parts + graph
    // for the standard terminal size).
    //
    // In other words: stat_width limits the maximum width, and
    // stat_name_width fixes the maximum width of the filename,
    // and is also used to divide available columns if there
    // aren't enough.
    //
    // Binary files are displayed with "Bin XXX -> YYY bytes"
    // instead of the change count and graph. This part is treated
    // similarly to the graph part, except that it is not
    // "scaled". If total width is too small to accommodate the
    // guaranteed minimum width of the filename part and the
    // separators and this message, this message will "overflow"
    // making the line longer than the maximum width.
    let mut width = match options.stat_width {
        -1 => term_columns() - utf8_strnwidth(&line_prefix, true),
        0 => 80,
        width => width,
    };
    number_width = number_width.max(decimal_width(max_change) as i32);

    if options.stat_name_width == -1 {
        options.stat_name_width = DIFF_STAT_NAME_WIDTH.get();
    }
    if options.stat_graph_width == -1 {
        options.stat_graph_width = DIFF_STAT_GRAPH_WIDTH.get();
    }
    let stat_graph_width = options.stat_graph_width;

    // Guarantee 3/8*16 == 6 for the graph part
    // and 5/8*16 == 10 for the filename part
    width = width.max(16 + 6 + number_width);

    // First assign sizes that are wanted, ignoring available width.
    // strlen("Bin XXX -> YYY bytes") == bin_width, and the part
    // starting from "XXX" should fit in graph_width.
    let mut graph_width = if max_change + 4 > bin_width as u64 { max_change as i32 } else { bin_width - 4 };
    if stat_graph_width != 0 && stat_graph_width < graph_width {
        graph_width = stat_graph_width;
    }

    let mut name_width = if options.stat_name_width > 0 { options.stat_name_width.min(max_len) } else { max_len };

    // Adjust adjustable widths not to exceed maximum width
    if i64::from(name_width) + i64::from(number_width) + 6 + i64::from(graph_width) > i64::from(width) {
        let max_graph = (i64::from(width) * 3 / 8) as i32 - number_width - 6;
        if graph_width > max_graph {
            graph_width = max_graph.max(6);
        }
        if stat_graph_width != 0 && graph_width > stat_graph_width {
            graph_width = stat_graph_width;
        }
        if name_width > width - number_width - 6 - graph_width {
            name_width = width - number_width - 6 - graph_width;
        } else {
            graph_width = width - number_width - 6 - name_width;
        }
    }

    // From here name_width is the width of the name area,
    // and graph_width is the width of the graph area.
    // max_change is used to scale graph properly.
    let number = number_width as usize;
    for file in &mut data[..count] {
        if file.is_hidden() {
            continue;
        }
        let (added, deleted) = (file.added, file.deleted);
        let (is_binary, is_unmerged) = (file.is_binary, file.is_unmerged);

        // "scale" the filename
        let mut prefix = "";
        let mut name = file.print_name();
        let mut len = name_width;
        let mut name_len = utf8_strwidth(name);
        if name_width < name_len {
            prefix = "...";
            len = (len - 3).max(0);
            while name_len > len && !name.is_empty() {
                name_len -= utf8_ish_width(&mut name);
            }
            if let Some(slash) = name.iter().position(|&c| c == b'/') {
                name = &name[slash..];
            }
        }
        let padding = (len - utf8_strwidth(name)).max(0) as usize;

        let mut out = Vec::new();
        addf!(out, " {}{}{:padding$} | ", prefix, b(name), "");
        if is_binary {
            addf!(out, "{:>number$}", "Bin");
            if added != 0 || deleted != 0 {
                addf!(out, " {}{}{}", b(del_c), deleted, b(reset));
                addf!(out, " -> {}{}{} bytes", b(add_c), added, b(reset));
            }
        } else if is_unmerged {
            addf!(out, "{:>number$}", "Unmerged");
        } else {
            // scale the add/delete
            let (mut add, mut del) = (added as i32, deleted as i32);
            if graph_width as i64 as u64 <= max_change {
                let mut total = scale_linear(add.wrapping_add(del), graph_width, max_change);
                if total < 2 && add != 0 && del != 0 {
                    // width >= 2 due to the sanity check
                    total = 2;
                }
                if add < del {
                    add = scale_linear(add, graph_width, max_change);
                    del = total - add;
                } else {
                    del = scale_linear(del, graph_width, max_change);
                    add = total - del;
                }
            }
            let changes = added.wrapping_add(deleted);
            addf!(out, "{changes:>number$}{}", if changes != 0 { " " } else { "" });
            show_graph(&mut out, b'+', add, add_c, reset);
            show_graph(&mut out, b'-', del, del_c, reset);
        }
        out.push(b'\n');
        options.emit(DiffSymbol::StatsLine, &out, 0);
    }

    if summarize(data).3 > count {
        options.emit(DiffSymbol::StatsSummaryAbbrev, b"", 0);
    }
    let (total_files, adds, dels, _) = summarize(data);
    print_stat_summary_inserts_deletes(options, total_files, adds, dels);
}

/// The number of files, insertions and deletions, and the number of entries up to
/// and including the last one that counts.
fn summarize(data: &Diffstat) -> (i32, i32, i32, usize) {
    let (mut files, mut adds, mut dels, mut end) = (0i32, 0i32, 0i32, 0);
    for (i, file) in data.iter().enumerate() {
        if file.is_unmerged || file.is_hidden() {
            continue;
        }
        files += 1;
        end = i + 1;
        // don't count bytes
        if !file.is_binary {
            adds = adds.wrapping_add(file.added as i32);
            dels = dels.wrapping_add(file.deleted as i32);
        }
    }
    (files, adds, dels, end)
}

pub(super) fn show_shortstats(data: &Diffstat, options: &mut DiffOptions) {
    if data.is_empty() {
        return;
    }
    let (total_files, adds, dels, _) = summarize(data);
    print_stat_summary_inserts_deletes(options, total_files, adds, dels);
}

pub(super) fn show_numstat(data: &mut Diffstat, options: &DiffOptions) {
    let term = options.line_termination;
    for file in data {
        let prefix = options.prefix();
        let mut out = options.out();
        out.write(&prefix);
        if file.is_binary {
            out.write(b"-\t-\t");
        } else {
            out.printf(format_args!("{}\t{}\t", file.added, file.deleted));
        }
        if term != 0 {
            if file.from_name.is_some() {
                out.write(file.print_name());
                out.putc(term);
            } else {
                write_name_quoted(&file.name, &mut out, term);
            }
        } else {
            if let Some(from_name) = &file.from_name {
                out.putc(0);
                write_name_quoted(from_name, &mut out, 0);
            }
            write_name_quoted(&file.name, &mut out, 0);
        }
    }
}

struct DirstatFile {
    name: Vec<u8>,
    changed: u64,
}

struct DirstatDir {
    files: Vec<DirstatFile>,
    /// How many files have been processed.
    pos: usize,
    permille: i32,
    cumulative: bool,
}

fn gather_dirstat(opt: &DiffOptions, dir: &mut DirstatDir, changed: u64, base: &[u8]) -> u64 {
    let mut sum_changes = 0u64;
    let mut sources = 0u32;
    let baselen = base.len();

    while let Some(f) = dir.files.get(dir.pos) {
        let Some(rest) = f.name.strip_prefix(base) else { break };
        let changes = if let Some(slash) = rest.iter().position(|&c| c == b'/') {
            let newbase = f.name[..baselen + slash + 1].to_vec();
            sources += 1;
            gather_dirstat(opt, dir, changed, &newbase)
        } else {
            sources += 2;
            dir.pos += 1;
            f.changed
        };
        sum_changes = sum_changes.wrapping_add(changes);
    }

    // We don't report dirstat's for
    //  - the top level
    //  - or cases where everything came from a single directory
    //    under this directory (sources == 1).
    if baselen != 0 && sources != 1 && sum_changes != 0 {
        let permille = (sum_changes.wrapping_mul(1000) / changed) as i32;
        if permille >= dir.permille {
            let prefix = opt.prefix();
            let mut out = opt.out();
            out.write(&prefix);
            out.printf(format_args!("{:4}.{:01}% {}\n", permille / 10, permille % 10, b(base)));
            if !dir.cumulative {
                return 0;
            }
        }
    }
    sum_changes
}

fn conclude_dirstat(options: &DiffOptions, mut files: Vec<DirstatFile>) {
    let changed = files.iter().fold(0u64, |sum, f| sum.wrapping_add(f.changed));
    if changed == 0 {
        // This can happen even with many files, if everything was renames
        return;
    }
    // Show all directories with more than x% of the changes
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut dir =
        DirstatDir { files, pos: 0, permille: options.dirstat_permille, cumulative: options.flags.dirstat_cumulative };
    gather_dirstat(options, &mut dir, changed, b"");
}

/// The damage done by a pair, or `None` if it is not to be counted.
fn dirstat_damage(options: &DiffOptions, p: &DiffFilepair) -> Option<u64> {
    let r = options.repo;
    if same_valid_oid(&p.one, &p.two) {
        // The SHA1 has not changed, so pre-/post-content is
        // identical. We can therefore skip looking at the
        // file contents altogether.
        return Some(0);
    }
    if options.flags.dirstat_by_file {
        // In --dirstat-by-file mode, we don't really need to
        // look at the actual file contents at all.
        // The fact that the SHA1 changed is enough for us to
        // add this file to the list of results
        // (with each file contributing equal damage).
        return Some(1);
    }

    let size_only = PopulateOptions { check_size_only: true, ..Default::default() };
    let (mut copied, mut added) = (0, 0);
    match (p.one.valid(), p.two.valid()) {
        (true, true) => {
            diff_populate_filespec(r, &p.one, &PopulateOptions::default());
            diff_populate_filespec(r, &p.two, &PopulateOptions::default());
            (copied, added) = diffcore_count_changes(r, &p.one, &p.two);
            p.one.free_data();
            p.two.free_data();
        }
        (true, false) => {
            diff_populate_filespec(r, &p.one, &size_only);
            p.one.free_data();
        }
        (false, true) => {
            diff_populate_filespec(r, &p.two, &size_only);
            added = p.two.size.get();
            p.two.free_data();
        }
        (false, false) => return None,
    }

    // Original minus copied is the removed material,
    // added is the new material. They are both damages
    // made to the preimage.
    // If the resulting damage is zero, we know that
    // diffcore_count_changes() considers the two entries to
    // be identical, but since the oid changed, we
    // know that there must have been _some_ kind of change,
    // so we force all entries to have damage > 0.
    Some(p.one.size.get().wrapping_sub(copied).wrapping_add(added).max(1))
}

/// `diffcore_count_changes()`, which caches the hashes of a file in its filespec.
/// Returns the sizes of what was copied and added.
pub(crate) fn diffcore_count_changes(r: &'static Repository, src: &DiffFilespec, dst: &DiffFilespec) -> (u64, u64) {
    let hashes = |spec: &DiffFilespec| {
        if let Some(cnt) = &*spec.cnt_data.borrow() {
            return cnt.clone();
        }
        let is_text = !diff_filespec_is_binary(r, spec);
        let cnt = Rc::new(crate::diffcore_delta::hash_chars(&spec.data(), is_text));
        *spec.cnt_data.borrow_mut() = Some(cnt.clone());
        cnt
    };
    let src = hashes(src);
    count_changes(&src, &hashes(dst))
}

pub(super) fn show_dirstat(options: &DiffOptions) {
    let mut files = Vec::new();
    for p in &options.queue {
        if let Some(damage) = dirstat_damage(options, p) {
            files.push(DirstatFile { name: p.two.path().to_vec(), changed: damage });
        }
    }
    conclude_dirstat(options, files);
}

pub(super) fn show_dirstat_by_line(data: &Diffstat, options: &DiffOptions) {
    let files = data.iter().map(|file| {
        let mut damage = file.added.wrapping_add(file.deleted);
        if file.is_binary {
            // binary files counts bytes, not lines. Must find some
            // way to normalize binary bytes vs. textual lines.
            // The following heuristic assumes that there are 64
            // bytes per "line".
            // This is stupid and ugly, but very cheap...
            damage = damage.div_ceil(64);
        }
        DirstatFile { name: file.name.clone(), changed: damage }
    });
    conclude_dirstat(options, files.collect());
}

pub(super) fn get_compact_summary(p: &DiffFilepair, is_renamed: bool) -> Option<&'static str> {
    let (one, two) = (p.one.mode.get(), p.two.mode.get());
    let is_link = |mode: u32| mode & S_IFMT == S_IFLNK;
    if !is_renamed {
        if p.status.get() == DIFF_STATUS_ADDED {
            return Some(match two {
                _ if is_link(two) => "new +l",
                _ if two & 0o777 == 0o755 => "new +x",
                _ => "new",
            });
        } else if p.status.get() == DIFF_STATUS_DELETED {
            return Some("gone");
        }
    }
    match (is_link(one), is_link(two), one & 0o777, two & 0o777) {
        (true, false, ..) => Some("mode -l"),
        (false, true, ..) => Some("mode +l"),
        (_, _, 0o644, 0o755) => Some("mode +x"),
        (_, _, 0o755, 0o644) => Some("mode -x"),
        _ => None,
    }
}

pub fn init_diffstat_widths(options: &mut DiffOptions) {
    options.stat_width = -1; // use full terminal width
    options.stat_name_width = -1; // respect diff.statNameWidth config
    options.stat_graph_width = -1; // respect diff.statGraphWidth config
}

/// The value of `--stat=<width>[,<name-width>[,<count>]]`.
pub(super) fn parse_stat_widths(value: &[u8]) -> Option<[Option<i32>; 3]> {
    let mut widths = [None; 3];
    let mut rest = value;
    for (i, width) in widths.iter_mut().enumerate() {
        if i > 0 {
            match rest {
                [b',', tail @ ..] => rest = tail,
                _ => break,
            }
        }
        let (n, len) = strtoul(rest);
        *width = Some(n as i32);
        rest = &rest[len..];
    }
    rest.is_empty().then_some(widths)
}

/// `strtoul()` for values that are cut to an `int`.
pub(super) fn strtoul(s: &[u8]) -> (u64, usize) {
    crate::cstdlib::strtoumax(s)
}
