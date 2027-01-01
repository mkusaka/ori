//! Compare only the runs left after every ordinary parent has had its turn.
use super::{
    spans::{self, Span},
    trace::{Origin, Trace, Trees},
};
use fori_core::{Error, HashKind, Result};
use fori_diff::{text::Workspace, tree_to_tree};
use std::rc::Rc;

pub(super) struct Lines<'a> {
    data: &'a [u8],
    offsets: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        let mut offsets = vec![0];
        offsets.extend(memchr::memchr_iter(b'\n', data).map(|i| i.saturating_add(1)));
        if offsets.last() != Some(&data.len()) {
            offsets.push(data.len());
        }
        Self { data, offsets }
    }

    pub(super) fn slice(&self, span: &Span) -> Result<&[u8]> {
        let end = span.final_line.saturating_add(span.source.len());
        self.offsets
            .get(span.final_line)
            .zip(self.offsets.get(end))
            .and_then(|(&start, &end)| self.data.get(start..end))
            .ok_or_else(|| Error::corrupt("invalid blame fragment"))
    }
}

pub(super) fn score(bytes: &[u8]) -> usize {
    bytes.iter().filter(|b| b.is_ascii_alphanumeric()).count().saturating_add(1)
}

struct Winner<H: HashKind> {
    origin: Origin<H>,
    span: Span,
    score: usize,
}

impl<'s, H: HashKind> Trace<'s, H> {
    pub(super) fn sources(&mut self, target: &Origin<H>, parents: &[Origin<H>]) -> Result<Vec<Vec<Origin<H>>>> {
        let mut sets: Vec<_> = parents.iter().map(|p| vec![p.clone()]).collect();
        if self.opts.copy_level == 0 {
            return Ok(sets);
        }
        let current = self.history.get(target.position)?;
        let tree = current.tree;
        // Search copies in the same direction as ordinary line passing.
        // In reverse, following a parent could revisit a completed origin.
        let positions = if let Some(range) = &self.reverse {
            range.next(target.position).to_vec()
        } else if self.opts.first {
            current.parents.first().copied().into_iter().collect()
        } else {
            current.parents.to_vec()
        };
        for position in positions {
            let same = parents.iter().find(|p| p.position == position);
            let harder =
                self.opts.copy_level >= 3 || (self.opts.copy_level >= 2 && same.is_none_or(|p| p.path != target.path));
            let old = self.history.get(position)?.tree;
            let mut files = Vec::new();
            let trees = Trees(self.store, self.history.overrides());
            tree_to_tree(&trees, Some(old), (!harder).then_some(tree), |change| {
                if let Some(file) = change.before
                    && file.mode & 0o170000 == 0o100000
                    && same.is_none_or(|p| p.path.as_ref() != change.path)
                {
                    files.push(Origin { position, path: Rc::from(change.path), blob: file.id, mode: file.mode });
                }
                Ok(())
            })?;
            sets.push(files);
        }
        Ok(sets)
    }

    pub(super) fn copies(
        &mut self,
        lazy: Option<super::trace::Promisor<'_, '_, 's, H>>,
        suspects: &mut Vec<Span>,
        candidates: &[Origin<H>],
        image: &Lines<'_>,
        threshold: usize,
        workspace: &mut Workspace,
    ) -> Result<Vec<(Origin<H>, Span)>> {
        let mut pending = std::mem::take(suspects);
        let mut matches = Vec::new();
        // As Git keeps the file of an origin: each fragment is compared with it.
        // With many candidates only the first ones are kept.
        let mut bodies: Vec<Option<Vec<u8>>> = vec![None; candidates.len()];
        let mut room = 64usize << 20;
        let mut bytes = Vec::new();
        while let Some(span) = pending.pop() {
            let fragment = image.slice(&span)?;
            let mut best: Option<Winner<H>> = None;
            if score(fragment) > threshold {
                for (origin, body) in candidates.iter().zip(&mut bodies) {
                    let bytes = match body {
                        Some(bytes) => bytes,
                        None => {
                            super::trace::blob(
                                &mut self.reader,
                                lazy,
                                self.history.overrides(),
                                origin.blob,
                                &mut bytes,
                            )?;
                            self.opts.convert(&origin.path, &mut bytes, origin.mode, origin.blob)?;
                            if let Some(left) = room.checked_sub(bytes.len()) {
                                room = left;
                                body.insert(std::mem::take(&mut bytes))
                            } else {
                                &mut bytes
                            }
                        }
                    };
                    let edits = workspace.diff_without_context(bytes, fragment, self.opts.diff());
                    let local = Span { source: 0..span.source.len(), ..span };
                    spans::project(
                        [local],
                        edits,
                        |piece| {
                            let weight = score(image.slice(&piece)?);
                            if weight > threshold && best.as_ref().is_none_or(|w| w.score <= weight) {
                                best = Some(Winner { origin: origin.clone(), span: piece, score: weight });
                            }
                            Ok(())
                        },
                        |_| {},
                    )?;
                }
            }
            let Some(winner) = best else {
                suspects.push(span);
                continue;
            };
            let prefix = winner.span.final_line.saturating_sub(span.final_line);
            let start = span.source.start.saturating_add(prefix);
            let end = start.saturating_add(winner.span.source.len());
            if span.source.start < start {
                pending.push(Span { source: span.source.start..start, ..span });
            }
            if end < span.source.end {
                pending.push(Span {
                    final_line: winner.span.final_line.saturating_add(winner.span.source.len()),
                    source: end..span.source.end,
                    marks: span.marks,
                });
            }
            matches.push((winner.origin, winner.span));
        }
        suspects.sort_unstable_by_key(|s| s.source.start);
        Ok(matches)
    }
}
