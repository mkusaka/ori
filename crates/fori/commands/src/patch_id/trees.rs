use super::Patch;
use crate::stage;
use fori_core::{Error, HashKind, Id, ObjectDigest, ObjectKind, Result};
use fori_diff::{
    Change, Item, ReadTrees,
    text::{self, Unified, Workspace},
    tree_to_tree,
};
use fori_odb::ObjectStore;
use std::{cell::RefCell, io::Write};

const CACHE_SLOTS: usize = 128;
const CACHE_TREE_MAX: usize = 64 * 1024;

pub(super) type Include<'a> = &'a dyn Fn(&[u8]) -> Result<bool>;

#[derive(Default)]
pub(crate) struct Fingerprints<'a> {
    pub(super) include: Option<Include<'a>>,
    workspace: Workspace,
    old: Vec<u8>,
    new: Vec<u8>,
    path: Vec<u8>,
    lines: Vec<u8>,
    trees: RefCell<Vec<TreeSlot>>,
}

#[derive(Default)]
struct TreeSlot {
    id: Vec<u8>,
    data: Vec<u8>,
}

struct RecentTrees<'a, H: HashKind>(&'a ObjectStore<H>, &'a RefCell<Vec<TreeSlot>>);

impl<H: HashKind> ReadTrees<H> for RecentTrees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        let key = id.as_bytes();
        let mut slots = self.1.borrow_mut();
        let slot = key.first().and_then(|&b| slots.get_mut(usize::from(b) % CACHE_SLOTS));
        if let Some(slot) = &slot
            && slot.id == key
        {
            out.clear();
            out.extend_from_slice(&slot.data);
            return Ok(());
        }
        stage::Store(self.0).read_tree(id, out)?;
        if let Some(slot) = slot
            && out.len() <= CACHE_TREE_MAX
        {
            slot.id.clear();
            slot.id.extend_from_slice(key);
            slot.data.clear();
            slot.data.extend_from_slice(out);
        }
        Ok(())
    }
}
fn read<H: HashKind>(store: &ObjectStore<H>, item: Option<Item<H>>, buf: &mut Vec<u8>) -> Result<()> {
    buf.clear();
    if let Some(item) = item {
        if item.mode == 0o160000 {
            writeln!(buf, "Subproject commit {}", item.id).map_err(crate::output_error)?;
        } else if store.read(&item.id, buf)? != ObjectKind::Blob {
            return Err(Error::invalid("expected a blob in patch"));
        }
    }
    Ok(())
}
fn compact(bytes: &mut Vec<u8>) {
    bytes.retain(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
}

type OwnedChange<H> = (Vec<u8>, Option<Item<H>>, Option<Item<H>>);

pub(crate) struct Delta<H: HashKind> {
    changes: Vec<OwnedChange<H>>,
    pub(crate) header: Id<H>,
}

impl Fingerprints<'_> {
    /// Keep the changed paths only for the patch being probed. A matching
    /// header can then load blobs without another walk of its trees.
    pub(crate) fn prepare<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
    ) -> Result<Delta<H>> {
        let mut patch = Patch::<H>::default();
        let mut changes = Vec::new();
        self.changes(store, base, tree, |this, change| {
            this.hash_change(store, change, &mut patch, true)?;
            changes.push((change.path.to_vec(), change.before, change.after));
            Ok(())
        })?;
        Ok(Delta { changes, header: finish(patch)? })
    }

    pub(crate) fn digest<H: HashKind>(&mut self, store: &ObjectStore<H>, delta: Delta<H>) -> Result<Id<H>> {
        let mut patch = Patch::<H>::default();
        for (path, before, after) in delta.changes {
            self.hash_change(store, Change { path: &path, before, after, unmerged: false }, &mut patch, false)?;
        }
        finish(patch)
    }

    // The internal patch ID uses unquoted names, no rename detection and
    // no indent heuristic. Header-only IDs avoid loading unrelated blobs.
    pub(crate) fn compute<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
        headers: bool,
    ) -> Result<Id<H>> {
        let mut patch = Patch::<H>::default();
        self.changes(store, base, tree, |this, change| this.hash_change(store, change, &mut patch, headers))?;
        finish(patch)
    }

    fn changes<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
        mut changed: impl FnMut(&mut Self, Change<'_, H>) -> Result<()>,
    ) -> Result<()> {
        // Neighboring commits often share a comparison tree. Keep only a
        // bounded set of bodies already read through the normal ODB path.
        let mut trees = std::mem::take(&mut self.trees);
        trees.get_mut().resize_with(CACHE_SLOTS, Default::default);
        let result = tree_to_tree(&RecentTrees(store, &trees), base, Some(tree), |change| {
            if let Some(include) = self.include
                && !include(change.path)?
            {
                return Ok(());
            }
            changed(self, change)
        });
        self.trees = trees;
        result
    }

    fn hash_change<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        change: Change<'_, H>,
        patch: &mut Patch<H>,
        headers: bool,
    ) -> Result<()> {
        let old = change.before.map_or(0, |item| item.mode);
        let new = change.after.map_or(0, |item| item.mode);
        self.path.clear();
        self.path.extend_from_slice(change.path);
        compact(&mut self.path);
        let path = &self.path;
        let hash = &mut patch.hash;
        hash.update(b"diff--gita/");
        hash.update(path);
        hash.update(b"b/");
        hash.update(path);
        self.lines.clear();
        match (old, new) {
            (0, _) => write!(self.lines, "newfilemode{new:06o}"),
            (_, 0) => write!(self.lines, "deletedfilemode{old:06o}"),
            _ if old != new => write!(self.lines, "oldmode{old:06o}newmode{new:06o}"),
            _ => Ok(()),
        }
        .map_err(crate::output_error)?;
        hash.update(&self.lines);
        if headers {
            return patch.flush();
        }
        read(store, change.before, &mut self.old)?;
        read(store, change.after, &mut self.new)?;
        if text::is_binary(&self.old) || text::is_binary(&self.new) {
            for side in [change.before, change.after] {
                hash.update(side.map_or_else(Id::null, |s| s.id).hex().as_bytes());
            }
        } else {
            if old == 0 {
                hash.update(b"---/dev/null");
            } else {
                hash.update(b"---a/");
                hash.update(path);
            }
            if new == 0 {
                hash.update(b"+++/dev/null");
            } else {
                hash.update(b"+++b/");
                hash.update(path);
            }
            let opts =
                Unified { diff: text::Options { indent_heuristic: false, ..Default::default() }, ..Default::default() };
            self.lines.clear();
            self.workspace.unified(&self.old, &self.new, opts, &mut self.lines)?;
            for line in self.lines.split(|&b| b == b'\n') {
                if !matches!(line.first(), Some(b' ' | b'+' | b'-')) {
                    continue;
                }
                for token in line.split(|b| matches!(b, b' ' | b'\t' | b'\r')).filter(|s| !s.is_empty()) {
                    hash.update(token);
                }
            }
        }
        patch.flush()
    }
}

fn finish<H: HashKind>(patch: Patch<H>) -> Result<Id<H>> {
    Id::from_bytes(patch.sum.as_ref()).ok_or_else(|| Error::invalid("patch digest width"))
}
