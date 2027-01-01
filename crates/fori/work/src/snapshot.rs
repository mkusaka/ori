//! Attribute lookup without consulting files in the worktree.
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_diff::{DIRECTORY, TreeIter};
use fori_index::{Cursor, Index};
use fori_repo::{Attributes, Repository, Resolved};
use std::collections::HashMap;

#[derive(Default)]
struct Layer<H: HashKind> {
    children: HashMap<Vec<u8>, Id<H>>,
    blob: Option<Id<H>>,
}

pub(super) struct Source<'a, H: HashKind> {
    index: Option<Cursor<'a, H>>,
    root: Option<Id<H>>,
    sparse: bool,
    query: bool,
    trees: HashMap<Id<H>, Layer<H>>,
}

impl<'a, H: HashKind> Source<'a, H> {
    pub(super) fn index(index: &'a Index<H>, query: bool) -> Self {
        Self {
            index: Some(index.cursor()),
            root: None,
            sparse: index.extension(b"sdir").is_some(),
            query,
            trees: HashMap::new(),
        }
    }

    pub(super) fn lookup(
        &mut self,
        base: &[u8],
        scratch: &mut Vec<u8>,
        read: &mut impl FnMut(&Id<H>, &mut Vec<u8>) -> Result<ObjectKind>,
    ) -> Result<Option<Id<H>>> {
        let (mut tree, relative) = if let Some(cursor) = &mut self.index {
            let file = crate::scan::path(base).join(".gitattributes");
            let name = file.as_os_str().as_encoded_bytes();
            let mut entry = cursor.get(name, 0)?;
            if self.query && entry.is_none() {
                entry = cursor.get(name, 2)?;
            }
            if let Some(entry) = entry {
                // Queries read the indexed blob, never the target of a symbolic link.
                let blob = entry.mode & 0o170000 == 0o100000 || self.query && entry.mode == 0o120000;
                return Ok(blob.then_some(entry.id));
            }
            if !self.sparse || base.is_empty() {
                return Ok(None);
            }
            // A collapsed directory is the immediate predecessor of any missing rule below it.
            let Some(pos) = cursor.directory(name)?.start.checked_sub(1) else { return Ok(None) };
            cursor.seek(pos)?;
            let Some(dir) = cursor.advance()?.filter(|e| e.mode == DIRECTORY && name.starts_with(e.path)) else {
                return Ok(None);
            };
            (dir.id, base.get(dir.path.len()..).unwrap_or_default())
        } else {
            (self.root.ok_or_else(|| Error::invalid("missing attribute tree"))?, base)
        };
        // A live ancestor can mask its own rules without masking descendants. Cache tree
        // entries, not resolved rules, so identical subtrees still use their own base paths.
        let mut components = relative.split(|&c| c == b'/').filter(|part| !part.is_empty());
        loop {
            let layer = match self.trees.entry(tree) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    scratch.clear();
                    if read(&tree, scratch)? != ObjectKind::Tree {
                        return Err(Error::corrupt("expected attributes source tree"));
                    }
                    let mut layer = Layer::default();
                    for item in TreeIter::<H>::new(scratch) {
                        let e = item?;
                        if e.item.mode == DIRECTORY {
                            layer.children.insert(e.name.to_vec(), e.item.id);
                        } else if e.name == b".gitattributes" && e.item.mode & 0o170000 == 0o100000 {
                            layer.blob = Some(e.item.id);
                        }
                    }
                    entry.insert(layer)
                }
            };
            let Some(part) = components.next() else { return Ok(layer.blob) };
            let Some(child) = layer.children.get(part) else { return Ok(None) };
            tree = *child;
        }
    }
}

pub struct SnapshotAttributes<'a, H: HashKind, F> {
    source: Source<'a, H>,
    read: F,
    attrs: Attributes,
    active: Vec<u8>,
    scratch: Vec<u8>,
}
impl<'a, H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<ObjectKind>> SnapshotAttributes<'a, H, F> {
    pub fn from_index(repo: &Repository, index: &'a Index<H>, read: F) -> Result<Self> {
        Self::open(repo, Source::index(index, false), read)
    }
    /// Attribute queries read stage two when a merge left no stage-zero file.
    pub fn for_query(repo: &Repository, index: &'a Index<H>, read: F) -> Result<Self> {
        Self::open(repo, Source::index(index, true), read)
    }
    pub fn from_tree(repo: &Repository, root: Id<H>, read: F) -> Result<Self> {
        let source = Source { index: None, root: Some(root), sparse: false, query: false, trees: HashMap::new() };
        Self::open(repo, source, read)
    }
    fn open(repo: &Repository, source: Source<'a, H>, read: F) -> Result<Self> {
        let mut result = Self { source, read, attrs: Attributes::open(repo)?, active: Vec::new(), scratch: Vec::new() };
        result.enter(b"")?;
        Ok(result)
    }
    fn enter(&mut self, base: &[u8]) -> Result<()> {
        if !self.attrs.resume(base) {
            let blob = self.source.lookup(base, &mut self.scratch, &mut self.read)?;
            self.scratch.clear();
            if let Some(id) = blob
                && (self.read)(&id, &mut self.scratch)? != ObjectKind::Blob
            {
                return Err(Error::corrupt("expected attributes blob"));
            }
            self.attrs.push(base, &self.scratch)
        }
        self.active.clear();
        self.active.extend_from_slice(base);
        Ok(())
    }
    /// Freeze the rules loaded for the last query. Only valid for subsequent
    /// lookups in that same directory, e.g. a pair of named blobs.
    pub fn into_active(self) -> Attributes {
        self.attrs
    }
    pub fn query(&mut self, path: &[u8], directory: bool) -> Result<Resolved<'_>> {
        if !path.is_empty() {
            RepoPath::new(path)?;
        }
        while !self.active.is_empty() && !path.strip_prefix(self.active.as_slice()).is_some_and(|r| r.starts_with(b"/"))
        {
            self.attrs.pop();
            self.active.truncate(memchr::memrchr(b'/', &self.active).unwrap_or(0));
        }
        let start = self.active.len();
        for pos in memchr::memchr_iter(b'/', path).filter(|p| *p > start) {
            let (base, _) = path.split_at(pos);
            self.enter(base)?
        }
        Ok(self.attrs.query(path, directory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;
    use fori_diff::{Item, TreeEntry, append_entry};

    #[test]
    fn only_read_requested_rule_trees_once() {
        let id = |n| Id::<Sha1>::from_bytes(&[n; 20]).unwrap();
        let mut source = Source { index: None, root: Some(id(1)), sparse: false, query: false, trees: HashMap::new() };
        let mut reads = Vec::new();
        let mut read = |tree: &Id<Sha1>, data: &mut Vec<u8>| {
            reads.push(*tree);
            if *tree == id(1) {
                for (name, child) in [(b"a", 2), (b"b", 2), (b"c", 3)] {
                    append_entry(data, TreeEntry { name, item: Item { mode: DIRECTORY, id: id(child) } })?;
                }
            } else if *tree == id(2) {
                append_entry(data, TreeEntry { name: b".gitattributes", item: Item { mode: 0o100644, id: id(4) } })?;
            } else {
                return Ok(ObjectKind::Blob);
            }
            Ok(ObjectKind::Tree)
        };
        let mut buf = Vec::new();
        for name in [b"a", b"b", b"a"] {
            assert_eq!(source.lookup(name, &mut buf, &mut read).unwrap(), Some(id(4)));
        }
        assert_eq!(source.lookup(b"a/missing", &mut buf, &mut read).unwrap(), None);
        assert!(source.lookup(b"c", &mut buf, &mut read).is_err());
        assert_eq!(reads, [id(1), id(2), id(3)]);
    }
}
