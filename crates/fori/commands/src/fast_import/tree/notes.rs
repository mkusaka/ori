//! Count note paths independently of ordinary files in the same tree.
//! A fanout transition is rare (one for each power of 256); only then
//! do we need to remember and move the old paths.
use super::{DIR, Node, Objects, Tree};
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::Item;

#[derive(Clone, Copy)]
pub(in crate::fast_import) struct Notes {
    count: usize,
    original: usize,
}

fn depth(count: usize) -> usize {
    count.checked_ilog2().unwrap_or(0) as usize / 8
}
fn path(hex: &[u8], levels: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() + levels);
    for (i, chunk) in hex.chunks(2).enumerate() {
        out.extend_from_slice(chunk);
        if i < levels {
            out.push(b'/');
        }
    }
    out
}

impl Notes {
    pub(in crate::fast_import) fn load<H: HashKind>(tree: &mut Tree<H>, objects: &mut Objects<'_, H>) -> Result<Self> {
        let mut count = 0usize;
        tree.notes(objects, &mut Vec::new(), 0, &mut |_, _| {
            count = count.saturating_add(1);
        })?;
        Ok(Self { count, original: depth(count) })
    }
    pub(in crate::fast_import) fn set<H: HashKind>(
        &mut self,
        tree: &mut Tree<H>,
        objects: &mut Objects<'_, H>,
        target: Id<H>,
        blob: Id<H>,
    ) -> Result<()> {
        let hex = target.hex();
        let old = path(hex.as_bytes(), self.original);
        if tree.lookup(objects, &old)?.is_some() {
            tree.set(objects, &old, None)?;
            self.count = self.count.saturating_sub(1);
        }
        if !blob.is_null() {
            self.count = self.count.checked_add(1).ok_or_else(|| Error::invalid("too many notes"))?;
            tree.set(objects, &path(hex.as_bytes(), depth(self.count)), Some(Item { mode: 0o100644, id: blob }))?;
        }
        Ok(())
    }
    pub(in crate::fast_import) fn finish<H: HashKind>(
        &mut self,
        tree: &mut Tree<H>,
        objects: &mut Objects<'_, H>,
    ) -> Result<()> {
        let new = depth(self.count);
        if new == self.original {
            return Ok(());
        }
        let mut moves = Vec::new();
        tree.notes(objects, &mut Vec::new(), 0, &mut |old, item| {
            let hex: Vec<u8> = old.iter().copied().filter(|&b| b != b'/').collect();
            let dest = path(&hex, new);
            if old != dest {
                moves.push((old.to_vec(), dest, item));
            }
        })?;
        for (old, dest, item) in moves {
            tree.set(objects, &old, None)?;
            tree.set(objects, &dest, Some(item))?;
        }
        self.original = new;
        Ok(())
    }
}

impl<H: HashKind> Tree<H> {
    fn notes(
        &mut self,
        objects: &mut Objects<'_, H>,
        prefix: &mut Vec<u8>,
        digits: usize,
        visit: &mut impl FnMut(&[u8], Item<H>),
    ) -> Result<()> {
        let base = prefix.len();
        for (name, node) in &mut self.directory(objects)?.0 {
            let len = digits.saturating_add(name.len());
            if name.is_empty() || len > 2 * H::LEN || name.len() % 2 != 0 || !name.iter().all(u8::is_ascii_hexdigit) {
                continue;
            }
            if base != 0 {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(name);
            match node {
                Node::Stored(item) if len == 2 * H::LEN && item.mode != DIR => visit(prefix, *item),
                Node::Stored(item) if len < 2 * H::LEN && item.mode == DIR => {
                    Self::Stored(item.id).notes(objects, prefix, len, visit)?
                }
                Node::Changed(child) if len < 2 * H::LEN => child.notes(objects, prefix, len, visit)?,
                _ => (),
            }
            prefix.truncate(base);
        }
        Ok(())
    }
}
