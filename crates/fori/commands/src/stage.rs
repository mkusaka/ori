use crate::revision;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{Change, Trees, tree_to_index};
use fori_index::Index;
use fori_odb::ObjectStore;
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

pub(super) struct Snapshot<H: HashKind> {
    pub index: Index<H>,
    pub metadata: Option<Metadata>,
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.size() == b.size()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

impl<H: HashKind> Snapshot<H> {
    pub(super) fn unchanged(&self, path: &Path) -> bool {
        Self::read(path).is_ok_and(|current| match (&self.metadata, &current.metadata) {
            (Some(a), Some(b)) => same(a, b) && self.index.as_bytes() == current.index.as_bytes(),
            (None, None) => true,
            _ => false,
        })
    }

    pub(super) fn read(path: &Path) -> Result<Self> {
        let err = |e| Error::io("read index", path, e);
        for _ in 0..3 {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Self { index: Index::empty(), metadata: None });
                }
                Err(e) => return Err(err(e)),
            };
            let before = file.metadata().map_err(err)?;
            if !before.is_file() {
                return Err(Error::invalid("index is not a regular file"));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(err)?;
            if !same(&before, &file.metadata().map_err(err)?) {
                continue;
            }
            let index = Index::parse(bytes)?;
            if index.extension(b"link").is_some() || index.extension(b"sdir").is_some() {
                return Err(Error::unsupported("split or sparse index"));
            }
            return Ok(Self { index, metadata: Some(before) });
        }
        Err(Error::invalid("index changed while reading"))
    }
}

pub(super) struct Store<'a, H: HashKind>(pub &'a ObjectStore<H>);

impl<H: HashKind> Trees<H> for Store<'_, H> {
    fn contains(&self, id: Id<H>) -> Result<bool> {
        self.0.contains(&id)
    }

    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.0.read(&id, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }

    fn write_tree(&self, data: &[u8]) -> Result<Id<H>> {
        self.0.write(ObjectKind::Tree, data)
    }
}

pub(super) fn changes<H: HashKind>(
    store: &ObjectStore<H>,
    parent: Option<Id<H>>,
    index: &Index<H>,
    detect_renames: bool,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let old = parent.map(|id| revision::tree(store, id, &mut Vec::new())).transpose()?;
    let mut added = false;
    let mut deleted = false;
    tree_to_index(&Store(store), old, index, |change| {
        added |= !change.unmerged && change.before.is_none();
        deleted |= !change.unmerged && change.after.is_none();
        if detect_renames && added && deleted {
            return Err(Error::unsupported("staged rename detection"));
        }
        emit(change)
    })
}

pub(super) fn letter<H: HashKind>(change: Change<'_, H>) -> u8 {
    if change.unmerged {
        return b'U';
    }
    match (change.before, change.after) {
        (None, None) => b'U',
        (None, _) => b'A',
        (_, None) => b'D',
        (Some(a), Some(b)) if (a.mode ^ b.mode) & 0o170000 != 0 => b'T',
        _ => b'M',
    }
}
