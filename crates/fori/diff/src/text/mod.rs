//! Content comparisons. Paths and file contents are bytes, not Unicode.
mod compact;
mod driver;
pub use driver::{Drivers, Finder};
mod emit;
pub use emit::{ShortStat, Stat, Unified};
mod lines;
pub mod merge;
mod myers;
pub mod rename;
pub mod rerere;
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
    /// A line of one side of the last `diff`, whose text the caller passes again.
    pub fn line<'a>(&self, old: bool, bytes: &'a [u8], index: usize) -> &'a [u8] {
        if old { &self.old } else { &self.new }.line(bytes, index)
    }

    /// The result of the last `diff`.
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    /// As Git compares for blame, line history and combined diffs, which need no context.
    pub fn diff_without_context(&mut self, old: &[u8], new: &[u8], options: Options<'_>) -> &[Edit] {
        let (old, new) = emit::trim_tail(old, new);
        self.diff(old, new, options)
    }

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

// Guard against turning an inline record into an owner (e.g. Vec or Box)
// and against accidentally rebuilding the working arrays on every file.
#[cfg(test)]
fn buffer<T>(items: &Vec<T>) -> (usize, usize) {
    assert!(!std::mem::needs_drop::<T>(), "{} must be inline metadata", std::any::type_name::<T>());
    (items.as_ptr().addr(), items.capacity())
}

#[test]
fn reuses_inline_line_storage() -> std::fmt::Result {
    use std::fmt::Write;
    let (mut left, mut right) = (String::new(), String::new());
    for i in 0..4096 {
        writeln!(left, "line {i}")?;
        writeln!(right, "line {}", if i % 16 == 1 { i + 1 } else { i })?;
    }
    let mut workspace = Workspace::default();
    let side = |s: &Side| [buffer(&s.ids), buffer(&s.changed), buffer(&s.offsets)];
    let snapshot = |w: &Workspace| {
        (side(&w.old), side(&w.new), buffer(&w.edits), w.table.storage(), w.search.storage(), w.sequences.storage())
    };
    for algorithm in [Algorithm::Myers, Algorithm::Patience(&[]), Algorithm::Histogram] {
        let options = Options { algorithm, ..Options::default() };
        let n = workspace.diff(left.as_bytes(), right.as_bytes(), options).len();
        assert!(n > 0);
        let warm = snapshot(&workspace);
        assert_eq!(workspace.diff(left.as_bytes(), right.as_bytes(), options).len(), n);
        assert_eq!(warm, snapshot(&workspace));
        eprintln!(
            "{algorithm:?}: 8192 input lines, {n} edits; 18 flat vector buffers retained (same addresses and capacities), hash table capacity retained, no owning record types"
        );
    }
    Ok(())
}

// Git xdiff-interface.h caps the size of a text input just under 1 GiB.
const MAX_TEXT_SIZE: usize = 1023 * 1024 * 1024;

/// Default classification when no attribute overrides it (xdiff-interface.c).
pub fn is_binary(data: &[u8]) -> bool {
    data.get(..8000).unwrap_or(data).contains(&0)
}
