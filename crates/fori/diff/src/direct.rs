//! Compare two ordered streams, without hashing or encoding a synthetic
//! staged root. The only paths kept across cursor advances are a tree
//! prefix and the last unmerged name (one U record for up to three stages).
use crate::{Change, DIRECTORY, Item, TreeIter, Trees, bad};
use fori_core::{Error, HashKind, Id, Result};
use fori_index::{CacheTree, Cursor, Index};

pub(super) fn compare<H: HashKind, const INTENT: bool>(
    store: &impl Trees<H>,
    old: Option<Id<H>>,
    index: &Index<H>,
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
    let mut state =
        Comparison { cursor: index.cursor(), emit, path: Vec::new(), last_conflict: Vec::new(), pool: Vec::new() };
    if let Some(id) = old {
        state.walk::<INTENT>(store, id, cache.as_ref(), 0)?;
    }
    state.drain::<INTENT>(None)
}

struct Comparison<'a, H: HashKind, F> {
    cursor: Cursor<'a, H>,
    emit: F,
    path: Vec<u8>,
    last_conflict: Vec<u8>,
    pool: Vec<Vec<u8>>,
}
impl<H: HashKind, F: FnMut(Change<'_, H>) -> Result<()>> Comparison<'_, H, F> {
    fn walk<const INTENT: bool>(
        &mut self,
        store: &impl Trees<H>,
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
                let child = cache.and_then(|c| c.child(entry.name));
                if let Some((count, cached)) = child.and_then(|c| c.valid)
                    && cached == entry.item.id
                    && count > 0
                {
                    self.drain::<INTENT>(Some(entry.item))?;
                    self.cursor.seek(self.cursor.position().checked_add(count).ok_or_else(bad)?)?;
                } else {
                    self.walk::<INTENT>(store, entry.item.id, child, depth + 1)?;
                }
            } else {
                self.drain::<INTENT>(Some(entry.item))?;
            }
            self.path.truncate(prefix);
        }
        self.pool.push(bytes);
        Ok(())
    }

    // Emit staged additions before the next HEAD path. A directory boundary
    // ends in slash, which sorts before every child but after e.g. `dir.c`.
    fn drain<const INTENT: bool>(&mut self, old: Option<Item<H>>) -> Result<()> {
        loop {
            let position = self.cursor.position();
            let Some(entry) = self.cursor.advance()? else {
                break;
            };
            if old.is_some() && entry.path > self.path.as_slice() {
                self.cursor.seek(position)?;
                break;
            }
            if entry.stage == 0 && entry.flags.intent_to_add && !INTENT {
                continue;
            }
            let same = old.is_some() && entry.path == self.path;
            let before = if same { old } else { None };
            let unmerged = entry.stage != 0;
            if unmerged {
                if self.last_conflict == entry.path {
                    continue;
                }
                self.last_conflict.clear();
                self.last_conflict.extend_from_slice(entry.path);
            }
            let after = (!unmerged).then_some(Item { id: entry.id, mode: entry.mode });
            if unmerged || before != after {
                (self.emit)(Change { unmerged, path: entry.path, before, after })?;
            }
            if same {
                return Ok(());
            }
        }
        if old.is_some_and(|v| v.mode != DIRECTORY) {
            (self.emit)(Change { unmerged: false, path: &self.path, before: old, after: None })?;
        }
        Ok(())
    }
}
