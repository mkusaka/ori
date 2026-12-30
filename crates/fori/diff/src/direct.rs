//! HEAD emits leaves in index path order. A directory sorts at its `dir/`
//! boundary, after `dir.c` but before all its children.
use crate::{Change, DIRECTORY, Intent, Item, ReadTrees, TreeIter, bad, walk};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{CacheTree, DiffEntry, Image};

pub(super) fn compare<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    index: &Image<H>,
    intent: Intent,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let cache = index.cache_tree()?;
    if let Some((_, id)) = cache.as_ref().and_then(|c| c.valid)
        && old == Some(id)
        && !store.visit_equal_leaves()
    {
        return Ok(());
    }
    let mut state = Comparison {
        index,
        pos: 0,
        next: None,
        sparse_path: Vec::new(),
        emit,
        intent,
        path: Vec::new(),
        pool: Vec::new(),
        sparse: Vec::new(),
    };
    state.seek(0)?;
    if let Some(id) = old {
        state.walk(store, id, cache.as_ref(), 0)?;
    }
    state.drain(store, None)
}

struct Comparison<'a, H: HashKind, F> {
    index: &'a Image<H>,
    pos: usize,
    next: Option<DiffEntry<'a, H>>,
    sparse_path: Vec<u8>,
    emit: F,
    intent: Intent,
    path: Vec<u8>,
    pool: Vec<Vec<u8>>,
    sparse: Vec<walk::Buffers>,
}
impl<H: HashKind, F: FnMut(Change<'_, H>) -> Result<()>> Comparison<'_, H, F> {
    // Hold one logical row across deleted leaves and directory descent.
    // Cache-tree jumps must replace it just like a single-row advance.
    fn seek(&mut self, pos: usize) -> Result<()> {
        self.next = self.index.slot(pos).map(|slot| self.index.diff_entry(slot)).transpose()?;
        self.pos = pos;
        Ok(())
    }

    fn walk(
        &mut self,
        store: &impl ReadTrees<H>,
        id: Id<H>,
        cache: Option<&CacheTree<'_, H>>,
        depth: usize,
    ) -> Result<()> {
        if depth >= 128 {
            return Err(Error::unsupported("tree nesting exceeds 128 levels"));
        }
        let mut bytes = self.pool.pop().unwrap_or_default();
        bytes.clear();
        store.read_tree(id, &mut bytes)?;
        let prefix = self.path.len();
        for entry in TreeIter::<H>::new(&bytes) {
            let entry = entry?;
            self.path.extend_from_slice(entry.name);
            if entry.item.mode == DIRECTORY {
                self.path.push(b'/');
            }
            self.drain(store, Some(entry.item))?;
            if entry.item.mode == DIRECTORY {
                let child = cache.and_then(|c| c.child(entry.name));
                self.directory(store, entry.item.id, child, depth + 1)?;
            }
            self.path.truncate(prefix);
        }
        self.pool.push(bytes);
        Ok(())
    }

    fn directory(
        &mut self,
        store: &impl ReadTrees<H>,
        id: Id<H>,
        child: Option<&CacheTree<'_, H>>,
        depth: usize,
    ) -> Result<()> {
        if let Some(entry) = self.next
            && entry.path == self.path
        {
            if entry.mode != DIRECTORY || !entry.skip_worktree {
                return Err(bad());
            }
            self.seek(self.pos + 1)?;
            return walk::walk(
                store,
                Some(id),
                Some(entry.id),
                &mut self.path,
                &mut self.emit,
                walk::DEFAULT_DEPTH,
                &mut self.sparse,
            );
        }
        if let Some((count, cached)) = child.and_then(|c| c.valid)
            && cached == id
            && count > 0
        {
            // drain stopped at the first possible child. Two boundary names
            // prove this count without a directory index or walking the range.
            if let Some(end) = self.pos.checked_add(count)
                && let Some(last) = self.index.slot(end - 1)
                && self.index.path(last)?.starts_with(&self.path)
                && match self.index.slot(end) {
                    Some(next) => !self.index.path(next)?.starts_with(&self.path),
                    None => true,
                }
            {
                return self.seek(end);
            }
        }
        self.walk(store, id, child, depth)
    }

    fn drain(&mut self, store: &impl ReadTrees<H>, old: Option<Item<H>>) -> Result<()> {
        let dir = old.is_some_and(|v| v.mode == DIRECTORY);
        while let Some(entry) = self.next {
            let order = entry.path.cmp(&self.path);
            let same = old.is_some() && order.is_eq();
            if old.is_some() && (order.is_gt() || (dir && same)) {
                break;
            }
            self.seek(self.pos + 1)?;
            if entry.mode == DIRECTORY {
                if !entry.skip_worktree || !entry.path.ends_with(b"/") {
                    return Err(bad());
                }
                self.sparse_path.clear();
                self.sparse_path.extend_from_slice(entry.path);
                walk::walk(
                    store,
                    None,
                    Some(entry.id),
                    &mut self.sparse_path,
                    &mut self.emit,
                    walk::DEFAULT_DEPTH,
                    &mut self.sparse,
                )?;
                continue;
            }
            if entry.stage == 0 && entry.intent_to_add && self.intent == Intent::Hide {
                continue;
            }
            let before = if same { old } else { None };
            let unmerged = entry.stage != 0;
            if unmerged {
                while self.next.is_some_and(|next| next.path == entry.path) {
                    self.seek(self.pos + 1)?;
                }
            }
            let after = (!unmerged).then_some(Item { id: entry.id, mode: entry.mode });
            if unmerged || before != after || store.visit_equal_leaves() {
                (self.emit)(Change { unmerged, path: entry.path, before, after })?;
            }
            if same {
                return Ok(());
            }
        }
        if old.is_some() && !dir {
            (self.emit)(Change { unmerged: false, path: &self.path, before: old, after: None })?;
        }
        Ok(())
    }
}
