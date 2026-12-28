//! Evidence for one uninterrupted sequence of picks. The side which did
//! not supply the next base must equal the previous result, so its moves
//! are still known even if a content edit lowered similarity below 50%.
use super::{DirectoryRenames, Merged, Objects, Options, Renames};
use fori_core::{HashKind, Id, Result};
use std::collections::BTreeMap;

type Known = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

#[derive(Default)]
pub struct RenameCache<H: HashKind> {
    previous: Option<([Id<H>; 2], Id<H>, Renames)>,
    sides: [Known; 2],
    reused: usize,
}
impl<H: HashKind> RenameCache<H> {
    /// Number of source decisions reused in the most recent merge.
    pub fn reused(&self) -> usize {
        self.reused
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub(super) struct Reuse {
    pub(super) sides: [Known; 2],
    pub(super) invalid: bool,
    pub(super) reused: usize,
}

/// Like `trees`, but carries rename decisions to the next pick. Conflicts,
/// errors, unrelated roots or a changed rename policy break the chain.
pub fn trees_with_cache<H: HashKind>(
    store: &impl Objects<H>,
    roots: [Id<H>; 3],
    options: &Options<'_>,
    cache: &mut RenameCache<H>,
) -> Result<Merged<H>> {
    let mut previous = std::mem::take(cache);
    let Some(config) =
        options.renames.filter(|c| c.directories != DirectoryRenames::Disabled && options.subtree.is_none())
    else {
        return super::trees(store, roots, options);
    };
    super::validate(options)?;
    let mut reuse = Reuse::default();
    if let Some(([left, right], result, old)) = previous.previous
        && old == config
    {
        if roots[0] == right && roots[1] == result {
            reuse.sides[0] = std::mem::take(&mut previous.sides[0]);
        } else if roots[0] == left && roots[2] == result {
            reuse.sides[1] = std::mem::take(&mut previous.sides[1]);
        }
    }
    let merged = super::integrate(store, roots, options, Some(&mut reuse))?;
    if merged.plan.clean() && !reuse.invalid {
        cache.previous = Some(([roots[1], roots[2]], merged.root, config));
        cache.sides = reuse.sides;
    }
    cache.reused = reuse.reused;
    Ok(merged)
}
