use super::{Context, Error, HashKind, Id, Matches, Result, Search, Snapshot, Source, revision};
use crate::submodule::children::Children;
use fori_index::Image;

impl<H: HashKind> Search<'_, H> {
    pub(super) fn work(&self, ctx: &Context<'_>, out: &mut Matches) -> Result<()> {
        if self.opts.source == Source::Directory {
            return self.index(&Image::empty(), std::iter::empty(), out);
        }
        let snapshot = Snapshot::<H>::read_for_diff(&self.repo.layout.index_file)?;
        let image = &snapshot.index;
        let entries = image.slots().map(|slot| image.entry(slot));
        if !self.opts.recurse {
            return self.index(image, entries, out);
        }
        let cached = self.opts.source == Source::Cached;
        let replacements = cached.then(|| crate::ranges::replacements::<H>(ctx)).transpose()?;
        let mut entries = entries.map(|entry| {
            let mut entry = entry?;
            if let Some(map) = &replacements
                && entry.mode & 0o170000 == 0o100000
            {
                entry.id = map.resolve(entry.id)?;
            }
            Ok(entry)
        });
        let mut children = None;
        loop {
            // Keep index order, including when a pathspec matches only a descendant.
            let mut link = None;
            let run = entries.by_ref().map_while(|entry| match entry {
                Ok(e) if e.mode == 0o160000 && e.stage == 0 => {
                    link = Some(e.path);
                    None
                }
                other => Some(other),
            });
            self.index(image, run, out)?;
            let Some(path) = link else { return Ok(()) };
            if children.is_none() {
                children = Some(Children::active(ctx, &snapshot)?);
            }
            if let Some(children) = &children {
                self.child(ctx, children, path, None, out)?;
            }
        }
    }

    pub(super) fn child(
        &self,
        ctx: &Context<'_>,
        children: &Children,
        path: &[u8],
        tree: Option<(Id<H>, &[u8])>,
        out: &mut Matches,
    ) -> Result<()> {
        if self.depth >= 32 {
            return Err(Error::unsupported("deep submodule grep"));
        }
        if tree.is_some() && !children.contains(path) {
            return Err(Error::unsupported("historical or inactive grep submodule"));
        }
        let mut sink = std::io::sink();
        let Some(child) = children.open(ctx, path, &mut sink)? else { return Ok(()) };
        let mut base = self.base.to_vec();
        base.extend_from_slice(path);
        base.push(b'/');
        let nested =
            Search::<H> { repo: &child.repo, store: child.objects()?, base: &base, depth: self.depth + 1, ..*self };
        match tree {
            Some((id, prefix)) => {
                let tree = revision::tree(&nested.store, id, &mut Vec::new())?;
                nested.tree(&child, tree, prefix, out)
            }
            None => nested.work(&child, out),
        }
    }
}
