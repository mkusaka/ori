use fori_core::{Error, Result};
use fori_diff::text::Edit;
use std::ops::Range;

/// A run in the final file, currently suspected to come from `source` in
/// the version being visited. Passing to a parent changes only `source`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub final_line: usize,
    pub source: Range<usize>,
}

impl Span {
    fn piece(&self, start: usize, end: usize, parent: usize) -> Result<Self> {
        let offset = start.checked_sub(self.source.start).ok_or_else(invalid)?;
        let final_line = self.final_line.checked_add(offset).ok_or_else(invalid)?;
        let length = end.checked_sub(start).ok_or_else(invalid)?;
        Ok(Self { final_line, source: parent..parent.checked_add(length).ok_or_else(invalid)? })
    }
}

fn invalid() -> Error {
    Error::corrupt("invalid blame line range")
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
    for span in suspects {
        let mut start = span.source.start;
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
fn insertion_and_deletion() -> Result<()> {
    let mut spans = vec![Span { final_line: 8, source: 1..7 }];
    let edits = [Edit { old: 2..2, new: 2..4, ignorable: false }, Edit { old: 3..4, new: 5..5, ignorable: false }];
    let parent = pass(&mut spans, &edits)?;
    assert_eq!(spans, [Span { final_line: 9, source: 2..4 }]);
    assert_eq!(
        parent,
        [
            Span { final_line: 8, source: 1..2 },
            Span { final_line: 11, source: 2..3 },
            Span { final_line: 12, source: 4..6 }
        ]
    );
    Ok(())
}
