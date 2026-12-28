use super::{Change, ReadTrees, direct::compare};
use fori_core::{HashKind, Id, Result};
use fori_index::Image;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intent {
    /// Porcelain (`diff --cached`) treats intent-to-add as absent.
    Hide,
    /// Plumbing (`diff-index --cached`) includes intent-to-add.
    Show,
}

/// Ordered HEAD/index merge. A missing HEAD is the unborn branch.
pub fn staged<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    image: &Image<H>,
    intent: Intent,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    compare(store, old, image, intent, emit)
}
