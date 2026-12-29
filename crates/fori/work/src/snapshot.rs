//! Attribute lookup without consulting files in the worktree.
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_diff::{DIRECTORY, TreeIter};
use fori_index::{Cursor, Index};
use fori_repo::{Attributes, Repository, Resolved};
use std::collections::HashMap;

struct Source<'a, H: HashKind> {
    index: Option<Cursor<'a, H>>,
    dirs: HashMap<Vec<u8>, Id<H>>,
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
        Self::open(repo, Source { index: Some(index.cursor()), dirs: HashMap::new() }, read)
    }
    pub fn from_tree(repo: &Repository, root: Id<H>, read: F) -> Result<Self> {
        Self::open(repo, Source { index: None, dirs: HashMap::from([(Vec::new(), root)]) }, read)
    }
    fn open(repo: &Repository, source: Source<'a, H>, read: F) -> Result<Self> {
        let mut result = Self { source, read, attrs: Attributes::open(repo)?, active: Vec::new(), scratch: Vec::new() };
        result.enter(b"")?;
        Ok(result)
    }
    fn enter(&mut self, base: &[u8]) -> Result<()> {
        if !self.attrs.resume(base) {
            let Source { index, dirs } = &mut self.source;
            let mut blob = None;
            if let Some(cursor) = index {
                let file = crate::scan::path(base).join(".gitattributes");
                let name = file.as_os_str().as_encoded_bytes();
                blob = cursor.get(name, 0)?.filter(|e| e.mode & 0o170000 == 0o100000).map(|e| e.id);
                if !base.is_empty()
                    && let Some(dir) = name.strip_suffix(b".gitattributes")
                    && let Some(entry) = cursor.get(dir, 0)?.filter(|e| e.mode == DIRECTORY)
                {
                    dirs.insert(base.to_vec(), entry.id);
                }
            }
            if let Some(id) = dirs.get(base).copied() {
                self.scratch.clear();
                if (self.read)(&id, &mut self.scratch)? != ObjectKind::Tree {
                    return Err(Error::corrupt("expected attributes source tree"));
                }
                for entry in TreeIter::<H>::new(&self.scratch) {
                    let e = entry?;
                    if e.item.mode == DIRECTORY {
                        let mut child = base.to_vec();
                        if !child.is_empty() {
                            child.push(b'/')
                        }
                        child.extend_from_slice(e.name);
                        dirs.insert(child, e.item.id);
                    } else if e.name == b".gitattributes" && e.item.mode & 0o170000 == 0o100000 {
                        blob = Some(e.item.id)
                    }
                }
            }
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
        RepoPath::new(path)?;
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
