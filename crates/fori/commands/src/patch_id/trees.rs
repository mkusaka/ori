use super::Patch;
use crate::stage;
use fori_core::{Error, HashKind, Id, ObjectDigest, ObjectKind, Result};
use fori_diff::{
    Item, ReadTrees,
    text::{self, Unified, Workspace},
    tree_to_tree,
};
use fori_odb::ObjectStore;
use std::io::Write;

pub(super) type Include<'a> = &'a dyn Fn(&[u8]) -> Result<bool>;

#[derive(Default)]
pub(crate) struct Fingerprints<'a> {
    pub(super) include: Option<Include<'a>>,
    workspace: Workspace,
    old: Vec<u8>,
    new: Vec<u8>,
    path: Vec<u8>,
    lines: Vec<u8>,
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

impl Fingerprints<'_> {
    // The internal patch ID uses unquoted names, no rename detection and
    // no indent heuristic. Header-only IDs avoid loading unrelated blobs.
    pub(crate) fn compute<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
        headers: bool,
    ) -> Result<Id<H>> {
        self.compute_in(store, &stage::Store(store), base, tree, headers)
    }

    pub(super) fn compute_in<H: HashKind>(
        &mut self,
        store: &ObjectStore<H>,
        trees: &impl ReadTrees<H>,
        base: Option<Id<H>>,
        tree: Id<H>,
        headers: bool,
    ) -> Result<Id<H>> {
        let mut patch = Patch::<H>::default();
        tree_to_tree(trees, base, Some(tree), |change| {
            if let Some(include) = self.include
                && !include(change.path)?
            {
                return Ok(());
            }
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
                let opts = Unified {
                    diff: text::Options { indent_heuristic: false, ..Default::default() },
                    ..Default::default()
                };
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
        })?;
        Id::from_bytes(patch.sum.as_ref()).ok_or_else(|| Error::invalid("patch digest width"))
    }
}
