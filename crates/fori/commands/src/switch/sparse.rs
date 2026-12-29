//! Sparse publication consumes the expanded snapshot before the first
//! filesystem edit. Retain only the paths used during materialization,
//! without copying all the unchanged rows or their object ids.
use super::{Error, HashKind, RepoPath, Result};
use fori_work::checkout::Plan;

pub(super) fn retain<'a, H: HashKind>(plan: &Plan<'_, H>, bytes: &'a mut Vec<u8>) -> Result<Plan<'a, H>> {
    for path in
        plan.removals.iter().chain(&plan.prune_only).chain(&plan.directories).chain(plan.files.iter().map(|(p, _)| p))
    {
        bytes.extend_from_slice(path.as_bytes());
    }
    let mut rest = bytes.as_slice();
    let mut copy = |path: &RepoPath<'_>| -> Result<RepoPath<'a>> {
        let (name, suffix) =
            rest.split_at_checked(path.as_bytes().len()).ok_or_else(|| Error::invalid("short checkout path arena"))?;
        rest = suffix;
        RepoPath::new(name)
    };
    Ok(Plan {
        removals: plan.removals.iter().map(&mut copy).collect::<Result<_>>()?,
        prune_only: plan.prune_only.iter().map(&mut copy).collect::<Result<_>>()?,
        directories: plan.directories.iter().map(&mut copy).collect::<Result<_>>()?,
        files: plan.files.iter().map(|(path, item)| Ok((copy(path)?, *item))).collect::<Result<_>>()?,
        // Index edits have already been transferred to Updates.
        edits: Vec::new(),
    })
}
