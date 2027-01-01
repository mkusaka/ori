//! Unified hunk bodies; the caller owns file headers, path quoting and color.
use super::{Edit, Options, Side, Workspace, is_binary};
use fori_core::Result;
use std::{io::Write, ops::Range};

#[derive(Clone, Copy, Debug)]
pub struct Unified<'a> {
    pub diff: Options<'a>,
    pub context: usize,
    pub inter_hunk: usize,
    pub suppress_blank_empty: bool,
    pub force_text: bool,
    /// Empty for a plain xdiff header without a function label (rerere).
    pub driver: &'a str,
    /// Sorted, disjoint ranges of new lines to keep (line history); empty for all.
    pub lines: &'a [Range<usize>],
}
impl Default for Unified<'_> {
    fn default() -> Self {
        Self {
            diff: Options::default(),
            context: 3,
            inter_hunk: 0,
            suppress_blank_empty: false,
            force_text: false,
            driver: "default",
            lines: &[],
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stat {
    Binary { old: usize, new: usize },
    Text { added: usize, deleted: usize },
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortStat {
    pub files: usize,
    pub added: usize,
    pub deleted: usize,
}
impl ShortStat {
    /// Call for each displayed file, including mode-only changes.
    pub fn record(&mut self, stat: Stat) {
        self.files = self.files.saturating_add(1);
        if let Stat::Text { added, deleted } = stat {
            self.added = self.added.saturating_add(added);
            self.deleted = self.deleted.saturating_add(deleted);
        }
    }
}

// As in Git xemit.c, ignored changes can bridge two other edits but do
// not extend the hunk unless they are inside its context.
fn next_hunk(edits: &[Edit], mut first: usize, context: usize, inter: usize) -> Option<Range<usize>> {
    let max = context.saturating_mul(2).saturating_add(inter);
    for (i, e) in edits.iter().enumerate().skip(first).take_while(|(_, e)| e.ignorable) {
        if edits.get(i + 1).is_none_or(|next| next.old.start - e.old.end >= context) {
            first = i + 1;
        }
    }
    if first >= edits.len() {
        return None;
    }
    let mut last = first;
    let mut ignored = 0;
    for i in first + 1..edits.len() {
        let e = &edits[i];
        let gap = e.old.start - edits[i - 1].old.end;
        if gap > max || (gap >= context && last != i - 1 && e.old.start - edits[last].old.end + ignored > max) {
            break;
        }
        if !e.ignorable || (gap < context && last == i - 1) {
            last = i;
            ignored = 0;
        } else {
            ignored += e.new.len();
        }
    }
    Some(first..last + 1)
}
// xdiff-interface.c drops a common suffix only for zero-context output.
// Recover one full record boundary even when the block starts after LF.
pub(super) fn trim_tail<'a>(a: &'a [u8], b: &'a [u8]) -> (&'a [u8], &'a [u8]) {
    let amount = a.rchunks_exact(1024).zip(b.rchunks_exact(1024)).take_while(|(x, y)| x == y).count() * 1024;
    let tail = &a[a.len() - amount..];
    let drop = memchr::memchr(b'\n', tail).map_or(0, |pos| amount - pos - 1);
    (&a[..a.len() - drop], &b[..b.len() - drop])
}
fn coordinates(out: &mut Vec<u8>, span: Range<usize>) {
    let _ = write!(out, "{}", span.start + usize::from(!span.is_empty()));
    if span.len() != 1 {
        let _ = write!(out, ",{}", span.len());
    }
}
fn records(out: &mut Vec<u8>, side: &Side, bytes: &[u8], range: Range<usize>, prefix: u8, suppress_empty: bool) {
    for i in range {
        let line = side.line(bytes, i);
        if !suppress_empty || line != b"\n" {
            out.push(prefix);
        }
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.extend_from_slice(b"\n\\ No newline at end of file\n");
        }
    }
}
/// The range hunk being collected, and removals not yet known to belong to it.
#[derive(Default)]
struct RangeHunk<'a> {
    body: Vec<&'a [u8]>,
    removed: Vec<&'a [u8]>,
    removed_from: usize,
    old: (usize, usize),
    new: (usize, usize),
    function: &'a [u8],
    changed: bool,
}
impl<'a> RangeHunk<'a> {
    fn take_removed(&mut self) {
        let count = self.removed.iter().filter(|line| line.starts_with(b"-")).count();
        self.old.1 += count;
        self.changed |= count != 0;
        self.body.append(&mut self.removed);
    }
    fn flush(&mut self, suppress_empty: bool, stat: &mut (usize, usize), out: &mut Vec<u8>) {
        if self.body.is_empty() {
            return;
        }
        self.take_removed();
        if self.changed {
            let _ = write!(out, "@@ -{},{} +{},{} @@", self.old.0, self.old.1, self.new.0, self.new.1);
            out.extend_from_slice(self.function);
            for &line in &self.body {
                stat.0 += usize::from(line.starts_with(b"+"));
                stat.1 += usize::from(line.starts_with(b"-"));
                out.extend_from_slice(if suppress_empty && line == b" \n" { b"\n" } else { line });
            }
        }
        self.body.clear();
    }
}
// Port of line_range_hunk_fn and line_range_line_fn in Git's diff.c.
fn clip(patch: &[u8], ranges: &[Range<usize>], suppress_empty: bool, out: &mut Vec<u8>) -> Stat {
    let mut hunk = RangeHunk::default();
    let mut stat = (0, 0);
    let mut ranges = ranges.iter().peekable();
    let (mut old, mut new, mut function) = (0usize, 0usize, &b"\n"[..]);
    for line in patch.split_inclusive(|&b| b == b'\n') {
        match line.first() {
            Some(b'@') => {
                let start = |sign: u8| {
                    let at = line.iter().position(|&b| b == sign).map_or(line.len(), |i| i + 1);
                    let digits = line.get(at..).unwrap_or_default().iter().take_while(|b| b.is_ascii_digit());
                    digits.fold(0, |n: usize, &b| n.saturating_mul(10).saturating_add(usize::from(b - b'0')))
                };
                (old, new) = (start(b'-'), start(b'+'));
                let end = line.windows(3).skip(1).position(|w| w == b" @@").map_or(line.len(), |i| i + 4);
                function = line.get(end..).unwrap_or_default();
            }
            Some(b'-') => {
                if hunk.removed.is_empty() {
                    hunk.removed_from = old;
                }
                old += 1;
                hunk.removed.push(line);
            }
            Some(b'\\') => {
                if !hunk.removed.is_empty() {
                    hunk.removed.push(line);
                } else if !hunk.body.is_empty() {
                    hunk.body.push(line);
                }
            }
            Some(_) => {
                let (at, before) = (new.saturating_sub(1), old);
                new += 1;
                let added = line.starts_with(b"+");
                old += usize::from(!added);
                while ranges.next_if(|range| at >= range.end).is_some() {
                    hunk.flush(suppress_empty, &mut stat, out);
                    hunk.removed.clear();
                }
                if ranges.peek().is_none_or(|range| at < range.start) {
                    hunk.removed.clear();
                    continue;
                }
                if hunk.body.is_empty() {
                    hunk.new = (at + 1, 0);
                    hunk.old = (if hunk.removed.is_empty() { before } else { hunk.removed_from }, 0);
                    hunk.changed = false;
                }
                hunk.function = function;
                hunk.take_removed();
                hunk.body.push(line);
                hunk.new.1 += 1;
                if added {
                    hunk.changed = true;
                } else {
                    hunk.old.1 += 1;
                }
            }
            None => (),
        }
    }
    hunk.flush(suppress_empty, &mut stat, out);
    Stat::Text { added: stat.0, deleted: stat.1 }
}
type IgnoreLine<'a> = &'a dyn Fn(&[u8]) -> bool;

impl Workspace {
    /// Append the patch starting at the first @@. Binary changes return
    /// sizes without a body; the caller supplies the binary path message.
    pub fn unified(&mut self, old: &[u8], new: &[u8], options: Unified<'_>, out: &mut Vec<u8>) -> Result<Stat> {
        self.filtered(old, new, options, Some(out), false, None)
    }
    /// Count changed lines without rendering a patch or compiling a driver.
    pub fn stat(&mut self, old: &[u8], new: &[u8], options: Unified<'_>) -> Result<Stat> {
        self.filtered(old, new, options, None, false, None)
    }
    /// As for unified/stat, optionally treating edits whose every line
    /// matches a predicate as ignorable and expanding to whole functions.
    pub fn filtered(
        &mut self,
        old: &[u8],
        new: &[u8],
        options: Unified<'_>,
        mut output: Option<&mut Vec<u8>>,
        functions: bool,
        ignore: Option<IgnoreLine<'_>>,
    ) -> Result<Stat> {
        if old == new {
            return Ok(Stat::Text { added: 0, deleted: 0 });
        }
        if !options.lines.is_empty()
            && let Some(out) = output.as_deref_mut()
        {
            // As Git's diff.c: a context covering the longest range, then clip.
            let context = options.lines.iter().map(Range::len).max().unwrap_or(0).max(options.context);
            let whole = Unified { lines: &[], context, suppress_blank_empty: false, ..options };
            let mut all = Vec::new();
            let stat = self.filtered(old, new, whole, Some(&mut all), functions, ignore)?;
            return Ok(match stat {
                Stat::Binary { .. } => stat,
                Stat::Text { .. } => clip(&all, options.lines, options.suppress_blank_empty, out),
            });
        }
        if !options.force_text && (is_binary(old) || is_binary(new)) {
            return Ok(Stat::Binary { old: old.len(), new: new.len() });
        }
        if old.len().max(new.len()) > super::MAX_TEXT_SIZE {
            return Err(fori_core::Error::unsupported("text exceeds xdiff size limit"));
        }
        let (old, new) = if options.context == 0 && !functions { trim_tail(old, new) } else { (old, new) };
        self.diff(old, new, options.diff);
        if let Some(ignore) = ignore {
            for edit in &mut self.edits {
                edit.ignorable |= edit.old.clone().all(|n| ignore(self.old.line(old, n)))
                    && edit.new.clone().all(|n| ignore(self.new.line(new, n)));
            }
        }
        let (mut deleted, mut added) = (0, 0);
        let (mut pos, mut scanned, mut name) = (0, 0, &[][..]);
        while let Some(mut range) = next_hunk(&self.edits, pos, options.context, options.inter_hunk) {
            let Some(out) = output.as_deref_mut() else {
                pos = range.end;
                for edit in &self.edits[range] {
                    deleted += edit.old.len();
                    added += edit.new.len();
                }
                continue;
            };
            let mut before = options.context;
            let mut after = options.context;
            if functions {
                let mut finder = self.drivers.get(options.driver)?;
                let old_len = self.old.ids.len();
                let line = |i| self.old.line(old, i);
                // Include comments immediately preceding the declaration. An
                // appended complete function needs no extra leading context.
                loop {
                    let edit = &self.edits[range.start];
                    let at = edit.old.start;
                    if at == old_len
                        && (edit.new.start..self.new.ids.len()).any(|n| finder.find(self.new.line(new, n)).is_some())
                    {
                        break;
                    }
                    let mut start = (0..at.saturating_add(1).min(old_len))
                        .rev()
                        .find(|&n| finder.find(line(n)).is_some())
                        .unwrap_or(0);
                    while start > 0
                        && !line(start - 1).trim_ascii().is_empty()
                        && finder.find(line(start - 1)).is_none()
                    {
                        start -= 1;
                    }
                    before = options.context.max(at - start);
                    let y = edit.new.start.saturating_sub(before);
                    let Some(offset) =
                        self.edits[pos..range.start].iter().position(|e| e.old.end > start || e.new.end > y)
                    else {
                        break;
                    };
                    range.start = pos + offset;
                }
                loop {
                    let at = self.edits[range.end - 1].old.end;
                    let mut end = (at..old_len).find(|&n| finder.find(line(n)).is_some()).unwrap_or(old_len);
                    if end < old_len {
                        while end > at && line(end - 1).trim_ascii().is_empty() {
                            end -= 1;
                        }
                    }
                    after = options.context.max(end - at);
                    let Some(next) = self.edits.get(range.end) else { break };
                    let limit = at.saturating_add(after);
                    let next_line = next.old.start.min(old_len.saturating_sub(1));
                    if next_line.saturating_sub(options.context) > limit
                        && (limit + 1..=next_line).any(|n| finder.find(line(n)).is_some())
                    {
                        break;
                    }
                    range.end += 1;
                }
            }
            pos = range.end;
            let first = &self.edits[range.start];
            let last = &self.edits[range.end - 1];
            let x = first.old.start.saturating_sub(before);
            let y = first.new.start.saturating_sub(before);
            let tail = after.min(self.old.ids.len() - last.old.end).min(self.new.ids.len() - last.new.end);
            if x > scanned && !options.driver.is_empty() {
                let mut finder = self.drivers.get(options.driver)?;
                if let Some(label) = (scanned..x).rev().find_map(|i| finder.find(self.old.line(old, i))) {
                    name = label;
                }
            }
            scanned = x;
            out.extend_from_slice(b"@@ -");
            coordinates(out, x..last.old.end + tail);
            out.extend_from_slice(b" +");
            coordinates(out, y..last.new.end + tail);
            out.extend_from_slice(b" @@");
            if !name.is_empty() {
                out.push(b' ');
                out.extend_from_slice(name);
            }
            out.push(b'\n');
            let mut cursor = y;
            for edit in &self.edits[range] {
                records(out, &self.new, new, cursor..edit.new.start, b' ', options.suppress_blank_empty);
                records(out, &self.old, old, edit.old.clone(), b'-', false);
                records(out, &self.new, new, edit.new.clone(), b'+', false);
                cursor = edit.new.end;
                deleted += edit.old.len();
                added += edit.new.len();
            }
            records(out, &self.new, new, cursor..cursor + tail, b' ', options.suppress_blank_empty);
        }
        Ok(Stat::Text { added, deleted })
    }
}
