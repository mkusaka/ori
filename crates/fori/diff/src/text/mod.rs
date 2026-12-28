//! Content comparisons. Paths and file contents are bytes, not Unicode.
mod compact;
mod driver;
mod emit;
pub use emit::{ShortStat, Stat, Unified};
mod lines;
pub mod merge;
mod myers;
pub mod rename;
mod sequence;
pub use lines::Whitespace;
use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub enum Algorithm<'a> {
    Myers,
    /// Empty for ordinary patience; otherwise the prefixes from --anchored.
    Patience(&'a [&'a [u8]]),
    Histogram,
}
#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    pub algorithm: Algorithm<'a>,
    pub minimal: bool,
    pub whitespace: Whitespace,
    pub ignore_blank_lines: bool,
    pub indent_heuristic: bool,
}
impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            algorithm: Algorithm::Myers,
            minimal: false,
            whitespace: Whitespace::Exact,
            ignore_blank_lines: false,
            indent_heuristic: true,
        }
    }
}

/// Zero-based half-open line ranges. Ignorable edits are retained because
/// adjacent changes may still pull them into a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub ignorable: bool,
}

#[derive(Default)]
struct Side {
    offsets: Vec<usize>,
    ids: Vec<usize>,
    changed: Vec<bool>,
}
impl Side {
    fn line<'a>(&self, bytes: &'a [u8], index: usize) -> &'a [u8] {
        self.offsets
            .get(index..)
            .and_then(|s| s.first_chunk::<2>())
            .and_then(|&[start, end]| bytes.get(start..end))
            .unwrap_or_default()
    }
}

/// One workspace per worker. No line owns its contents; all line metadata,
/// hash chains, frontiers and the edit script live in reusable flat buffers.
#[derive(Default)]
pub struct Workspace {
    old: Side,
    new: Side,
    table: lines::Table,
    search: myers::Search,
    sequences: sequence::Sequences,
    edits: Vec<Edit>,
    drivers: driver::Drivers,
}
impl Workspace {
    pub fn diff(&mut self, old: &[u8], new: &[u8], options: Options<'_>) -> &[Edit] {
        let (a, b) = (&mut self.old, &mut self.new);
        let classes = self.table.load(a, b, old, new, options.whitespace);
        self.search.prepare(classes);
        if matches!(options.algorithm, Algorithm::Myers) {
            self.search.compare(a, b, 0..a.ids.len(), 0..b.ids.len(), options.minimal);
        } else {
            self.sequences.compare(a, b, new, classes, options, &mut self.search);
        }
        compact::compact(a, b, old, options, &mut self.search);
        compact::compact(b, a, new, options, &mut self.search);
        self.edits.clear();
        let (mut i, mut j) = (0, 0);
        loop {
            let x = compact::group(a, i);
            let y = compact::group(b, j);
            i = x.end;
            j = y.end;
            if !x.is_empty() || !y.is_empty() {
                let ignorable = options.ignore_blank_lines
                    && x.clone().all(|k| options.whitespace.blank(a.line(old, k)))
                    && y.clone().all(|k| options.whitespace.blank(b.line(new, k)));
                self.edits.push(Edit { old: x, new: y, ignorable });
            }
            if i == a.ids.len() {
                break;
            }
            i += 1;
            j += 1;
        }
        &self.edits
    }
}

// Git xdiff-interface.h caps the size of a text input just under 1 GiB.
const MAX_TEXT_SIZE: usize = 1023 * 1024 * 1024;

/// Default classification when no attribute overrides it (xdiff-interface.c).
pub fn is_binary(data: &[u8]) -> bool {
    data.get(..8000).unwrap_or(data).contains(&0)
}
