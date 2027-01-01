use fori_core::{Error, Result};
use fori_diff::text::Edit;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Marks {
    pub ignored: bool,
    pub unblamable: bool,
}

/// A run in the final file, currently suspected to come from `source` in
/// the version being visited. Passing to a parent changes only `source`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Span {
    pub marks: Marks,
    pub final_line: usize,
    pub source: Range<usize>,
}

impl Span {
    fn piece(&self, start: usize, end: usize, parent: usize) -> Result<Self> {
        let offset = start.checked_sub(self.source.start).ok_or_else(invalid)?;
        let final_line = self.final_line.checked_add(offset).ok_or_else(invalid)?;
        let length = end.checked_sub(start).ok_or_else(invalid)?;
        Ok(Self { marks: self.marks, final_line, source: parent..parent.checked_add(length).ok_or_else(invalid)? })
    }
}

fn invalid() -> Error {
    Error::corrupt("invalid blame line range")
}

/// A complete, unchanged prefix needs no line interning or Myers pass.
/// If its last line recurs in the suffix the insertion may slide; leave
/// that case to the normal hunk compaction rules.
pub(super) fn append(old: &[u8], new: &[u8]) -> Option<Edit> {
    let prefix = old.strip_suffix(b"\n")?;
    let added = new.strip_prefix(old)?;
    if added.is_empty() {
        return None;
    }
    let last = memchr::memrchr(b'\n', prefix).map_or(0, |at| at.saturating_add(1));
    if memchr::memmem::find(added, old.get(last..)?).is_some() {
        return None;
    }
    let start = memchr::memchr_iter(b'\n', old).count();
    let lines = memchr::memchr_iter(b'\n', added).count().checked_add(usize::from(!added.ends_with(b"\n")))?;
    Some(Edit { old: start..start, new: start..start.checked_add(lines)?, ignorable: false })
}

#[test]
fn append_requires_a_stable_boundary() {
    assert!(append(b"a", b"ab\n").is_none());
    assert!(append(b"a\n", b"a\nb\na\n").is_none());
    let mut workspace = fori_diff::text::Workspace::default();
    for suffix in [b"c\nd".as_slice(), b"a\n", b"\n\n", b"b", b"a\na\n"] {
        let old = b"a\nb\n";
        let new = [old.as_slice(), suffix].concat();
        let edit = append(old, &new);
        assert!(edit.is_some());
        assert_eq!(edit.as_slice(), workspace.diff(old, &new, Default::default()));
    }
}

/// Split only at hunk boundaries. After this pass the remaining spans can
/// still be offered to the other parents of a merge, in parent order.
pub(super) fn pass(suspects: &mut Vec<Span>, edits: &[Edit]) -> Result<Vec<Span>> {
    let mut parent = Vec::new();
    let mut retained = Vec::new();
    project(
        suspects.drain(..),
        edits,
        |piece| {
            parent.push(piece);
            Ok(())
        },
        |piece| retained.push(piece),
    )?;
    *suspects = retained;
    Ok(parent)
}

// Move and copy scoring needs only a running winner, not a pair of vectors
// per candidate blob. Use the same projection for both paths.
pub(super) fn project(
    suspects: impl IntoIterator<Item = Span>,
    edits: &[Edit],
    mut parent: impl FnMut(Span) -> Result<()>,
    mut retained: impl FnMut(Span),
) -> Result<()> {
    let mut hunks = edits.iter().peekable();
    let (mut old, mut new) = (0usize, 0usize);
    let mut reached = 0;
    for span in suspects {
        let mut start = span.source.start;
        // Copied lines can make two runs of one source overlap.
        if start < reached {
            hunks = edits.iter().peekable();
            (old, new) = (0, 0);
        }
        reached = reached.max(span.source.end);
        while start < span.source.end {
            while let Some(edit) = hunks.next_if(|edit| edit.new.end <= start) {
                (old, new) = (edit.old.end, edit.new.end);
            }
            if let Some(edit) = hunks.peek()
                && edit.new.start <= start
            {
                let end = span.source.end.min(edit.new.end);
                retained(span.piece(start, end, start)?);
                start = end;
            } else {
                let end = hunks.peek().map_or(span.source.end, |edit| span.source.end.min(edit.new.start));
                let offset = start.checked_sub(new).ok_or_else(invalid)?;
                parent(span.piece(start, end, old.checked_add(offset).ok_or_else(invalid)?)?)?;
                start = end;
            }
        }
    }
    Ok(())
}

#[test]
fn overlapping_runs_pass_like_separate_ones() -> Result<()> {
    // Lines copied twice from one source meet again in one list.
    let span = |final_line, source| Span { final_line, source, ..Span::default() };
    let edits = [Edit { old: 0..0, new: 0..2, ignorable: false }];
    let mut spans = vec![span(0, 1..5), span(4, 3..6)];
    let parent = pass(&mut spans, &edits)?;
    assert_eq!(spans, [span(0, 1..2)]);
    assert_eq!(parent, [span(1, 0..3), span(4, 1..4)]);
    // A short run inside a long one does not hide how far the long one read.
    let edits = [Edit { old: 3..3, new: 3..4, ignorable: false }];
    let mut spans = vec![span(0, 0..8), span(8, 1..2), span(9, 2..3)];
    let parent = pass(&mut spans, &edits)?;
    assert_eq!(spans, [span(3, 3..4)]);
    assert_eq!(parent, [span(0, 0..3), span(4, 3..7), span(8, 1..2), span(9, 2..3)]);
    Ok(())
}

#[test]
fn insertion_and_deletion() -> Result<()> {
    let mut spans = vec![Span { final_line: 8, source: 1..7, ..Span::default() }];
    let edits = [Edit { old: 2..2, new: 2..4, ignorable: false }, Edit { old: 3..4, new: 5..5, ignorable: false }];
    let parent = pass(&mut spans, &edits)?;
    assert_eq!(spans, [Span { final_line: 9, source: 2..4, ..Span::default() }]);
    assert_eq!(
        parent,
        [
            Span { final_line: 8, source: 1..2, ..Span::default() },
            Span { final_line: 11, source: 2..3, ..Span::default() },
            Span { final_line: 12, source: 4..6, ..Span::default() }
        ]
    );
    Ok(())
}
