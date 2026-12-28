//! Content comparisons. Paths and file contents are bytes, not Unicode.
mod compact;
mod emit;
pub use emit::{ShortStat, Stat, Unified};
mod lines;
mod myers;
pub mod rename;
pub use lines::Whitespace;
use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub minimal: bool,
    pub whitespace: Whitespace,
    pub ignore_blank_lines: bool,
    pub indent_heuristic: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self { minimal: false, whitespace: Whitespace::Exact, ignore_blank_lines: false, indent_heuristic: true }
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
    edits: Vec<Edit>,
}
impl Workspace {
    pub fn diff(&mut self, old: &[u8], new: &[u8], options: Options) -> &[Edit] {
        let (a, b) = (&mut self.old, &mut self.new);
        let classes = self.table.load(a, b, old, new, options.whitespace);
        self.search.prepare(classes);
        self.search.compare(a, b, 0..a.ids.len(), 0..b.ids.len(), options.minimal);
        compact::compact(a, b, old, options.indent_heuristic);
        compact::compact(b, a, new, options.indent_heuristic);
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

/// Default classification when no attribute overrides it (xdiff-interface.c).
pub fn is_binary(data: &[u8]) -> bool {
    data.get(..8000).unwrap_or(data).contains(&0)
}
