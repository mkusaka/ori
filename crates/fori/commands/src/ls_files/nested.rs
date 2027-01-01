use super::{Context, Entry, Error, HashKind, Output, Result, Snapshot, snapshot};
use crate::submodule::children::Children;

impl<H: HashKind, F: FnMut(&fori_core::Id<H>, &mut Vec<u8>) -> Result<()>> Output<'_, H, F> {
    pub(super) fn recurse(
        &mut self,
        ctx: &Context<'_>,
        image: &Snapshot<H>,
        path: &mut Vec<u8>,
        depth: u8,
    ) -> Result<()> {
        if depth >= 32 {
            return Err(Error::unsupported("deep ls-files submodule recursion"));
        }
        ctx.repo
            .config
            .boolean("index.sparse", false)
            .map_err(|_| Error::invalid("bad boolean config value for 'index.sparse'"))?;
        let base = path.len();
        let mut children = None;
        for slot in image.index.slots() {
            let entry = image.index.entry(slot)?;
            if entry.mode == 0o040000 {
                return Err(Error::unsupported("recursive ls-files sparse directory"));
            }
            path.truncate(base);
            path.extend_from_slice(entry.path);
            if entry.mode == 0o160000 {
                if entry.stage != 0 {
                    return Err(Error::unsupported("recursive ls-files unmerged gitlink"));
                }
                if children.is_none() {
                    children = Some(Children::active(ctx, image)?);
                }
                if let Some(children) = &children
                    && children.contains(entry.path)
                {
                    let mut sink = std::io::sink();
                    if let Some(child) = children.open(ctx, entry.path, &mut sink)? {
                        path.push(b'/');
                        self.recurse(&child, &snapshot(&child.repo)?, path, depth + 1)?;
                    }
                    continue;
                }
            }
            if self.selected(path, super::Candidate::Tracked(entry.mode == 0o160000))? {
                let tag = if entry.stage != 0 {
                    b'M'
                } else if entry.flags.skip_worktree {
                    b'S'
                } else {
                    b'H'
                };
                self.tracked(&Entry { path, ..entry }, tag, usize::MAX)?;
            }
        }
        Ok(())
    }
}
