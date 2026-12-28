//! HEAD emits leaves in index path order. A directory sorts at its `dir/`
//! boundary, after `dir.c` but before all its children.
use crate::{Change, DIRECTORY, Intent, Item, ReadTrees, TreeIter, bad, walk};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{CacheTree, Cursor, Entry, Index};

pub(super) fn compare<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
    intent: Intent,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    if index.extension(b"link").is_some() {
        return Err(Error::unsupported("comparison requires shared index"));
    }
    let cache = index.cache_tree()?;
    if let Some((_, id)) = cache.as_ref().and_then(|c| c.valid)
        && old == Some(id)
    {
        return Ok(());
    }
    let mut cursor = index.cursor();
    let mut state = Comparison {
        next: cursor.advance()?,
        cursor,
        emit,
        intent,
        path: Vec::new(),
        pool: Vec::new(),
        sparse: Vec::new(),
    };
    if let Some(id) = old {
        state.walk(store, id, cache.as_ref(), 0)?;
    }
    state.drain(store, None, 0)
}

struct Comparison<'a, H: HashKind, F> {
    cursor: Cursor<'a, H>,
    next: Option<Entry<'a, H>>,
    emit: F,
    intent: Intent,
    path: Vec<u8>,
    pool: Vec<Vec<u8>>,
    sparse: Vec<walk::Buffers>,
}
impl<H: HashKind, F: FnMut(Change<'_, H>) -> Result<()>> Comparison<'_, H, F> {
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
            self.drain(store, Some(entry.item), depth)?;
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
            if entry.mode != DIRECTORY || !entry.flags.skip_worktree {
                return Err(bad());
            }
            self.next = self.cursor.advance()?;
            return walk::walk(
                store,
                Some(id),
                Some(entry.id),
                &mut self.path,
                &mut self.emit,
                depth,
                &mut self.sparse,
            );
        }
        if let Some((count, cached)) = child.and_then(|c| c.valid)
            && cached == id
            && count > 0
        {
            let range = self.cursor.directory(&self.path)?;
            if range.len() == count && range.start.checked_add(1) == Some(self.cursor.position()) {
                self.cursor.seek(range.end)?;
                self.next = self.cursor.advance()?;
                return Ok(());
            }
        }
        self.walk(store, id, child, depth)
    }

    fn drain(&mut self, store: &impl ReadTrees<H>, old: Option<Item<H>>, depth: usize) -> Result<()> {
        let dir = old.is_some_and(|v| v.mode == DIRECTORY);
        while let Some(entry) = self.next {
            let same = old.is_some() && entry.path == self.path;
            if old.is_some() && (entry.path > self.path.as_slice() || (dir && same)) {
                break;
            }
            self.next = self.cursor.advance()?;
            if entry.mode == DIRECTORY {
                if !entry.flags.skip_worktree || !entry.path.ends_with(b"/") {
                    return Err(bad());
                }
                let mut prefix = entry.path.to_vec();
                walk::walk(store, None, Some(entry.id), &mut prefix, &mut self.emit, depth + 1, &mut self.sparse)?;
                continue;
            }
            if entry.stage == 0 && entry.flags.intent_to_add && self.intent == Intent::Hide {
                continue;
            }
            let before = if same { old } else { None };
            let unmerged = entry.stage != 0;
            if unmerged {
                while self.next.is_some_and(|e| e.path == entry.path) {
                    self.next = self.cursor.advance()?;
                }
            }
            let after = (!unmerged).then_some(Item { id: entry.id, mode: entry.mode });
            if unmerged || before != after {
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
