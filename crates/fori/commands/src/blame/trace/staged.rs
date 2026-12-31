//! A path added to the index need not exist in HEAD. Use the index only
//! to choose source paths; the bytes being blamed are the working image.
use super::{Base, Origin, Trace, Trees, select_rename};
use fori_core::{HashKind, ObjectKind, Result, hash_object};
use fori_diff::{Intent, staged, tree_to_tree};
use fori_history::Position;
use fori_index::Image;
use std::rc::Rc;

impl<H: HashKind> Trace<'_, H> {
    pub(in crate::blame) fn staged_sources(
        &mut self,
        position: Position,
        index: &Image<H>,
        data: &[u8],
        bases: &mut Vec<Base<H>>,
    ) -> Result<Vec<Origin<H>>> {
        let tree = self.history.get(position)?.tree;
        let mut deleted = Vec::new();
        let mut sources = Vec::new();
        let overrides = self.history.overrides();
        let trees = Trees(self.store, overrides);
        staged(&trees, Some(tree), index, Intent::Show, |change| {
            if let Some(file) = change.before
                && file.mode & 0o170000 == 0o100000
            {
                if change.after.is_none() && !change.unmerged {
                    deleted.push((change.path.to_vec(), file));
                }
                if self.opts.copy_level == 1 {
                    sources.push(Origin { position, path: Rc::from(change.path), blob: file.id, mode: file.mode });
                }
            }
            Ok(())
        })?;
        if !deleted.is_empty() {
            let id = hash_object::<H>(ObjectKind::Blob, data)?;
            if let Some((path, blob)) = select_rename(self.store, overrides, &deleted, &self.opts.path, id, data)? {
                let mut body = Vec::new();
                super::blob(&mut self.reader, None, overrides, blob, &mut body)?;
                self.opts.convert(&path, &mut body, 0o100644, blob)?;
                bases.push(Base { position, blob, mode: 0o100644, data: Some(body), renamed: Some(path) });
            }
        }
        // With -C -C a newly added file can borrow from unchanged paths too.
        if self.opts.copy_level >= 2 {
            tree_to_tree(&trees, Some(tree), None, |change| {
                if let Some(file) = change.before
                    && file.mode & 0o170000 == 0o100000
                {
                    sources.push(Origin { position, path: Rc::from(change.path), blob: file.id, mode: file.mode });
                }
                Ok(())
            })?;
        }
        Ok(sources)
    }
}
