//! Reuse packed bytes across independent display queries. Always inspect
//! loose candidates first: a pack-refs may migrate one between queries.
use super::{Files, RefName, RefStore, Target, missing};
use crate::{Next, Query, RefPage, packed::PointIndex};
use fori_core::{Error, HashKind, Result};
use std::{
    cell::{RefCell, RefMut},
    fs,
    io::Read,
};

#[derive(Default)]
pub(super) struct Image {
    metadata: Option<fs::Metadata>,
    bytes: Vec<u8>,
    points: Option<PointIndex>,
}

impl Image {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, ..Self::default() }
    }

    // A single non-display query need not retain offsets for unrelated rows.
    pub(super) fn scoped<H: HashKind>(
        bytes: Vec<u8>,
        common: &std::path::Path,
        prefix: &[u8],
        after: Option<&[u8]>,
    ) -> Result<Self> {
        let points = PointIndex::select::<H>(&bytes, common, |key| {
            key.starts_with(prefix) && after.is_none_or(|last| key > last)
        })?;
        Ok(Self { bytes, points: Some(points), metadata: None })
    }

    pub(super) fn indexed<H: HashKind>(&mut self, common: &std::path::Path) -> Result<(&[u8], &PointIndex)> {
        let Self { bytes, points, .. } = self;
        let index = match points {
            Some(index) => index,
            None => points.insert(PointIndex::build::<H>(bytes, common)?),
        };
        Ok((bytes, index))
    }
}

struct Display<H: HashKind> {
    files: Files<H>,
    image: RefCell<Image>,
}

impl<H: HashKind> Files<H> {
    pub fn for_display(self) -> impl RefStore<H> {
        Display { files: self, image: RefCell::default() }
    }
}

#[cfg(unix)]
pub(crate) fn same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    stamp(a) == stamp(b)
}
#[cfg(not(unix))]
pub(crate) fn same(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

impl<H: HashKind> Display<H> {
    fn packed(&self) -> Result<RefMut<'_, Image>> {
        let path = self.files.common.join("packed-refs");
        let busy = || Error::invalid("recursive packed reference read");
        let mut image = self.image.try_borrow_mut().map_err(|_| busy())?;
        let load = match fs::metadata(&path) {
            Ok(now) => !image.metadata.as_ref().is_some_and(|old| same(old, &now)),
            Err(e) if missing(&e) => {
                image.metadata = None;
                image.points = None;
                image.bytes.clear();
                false
            }
            Err(e) => return Err(Error::io("stat packed references", path, e)),
        };
        if load {
            image.points = None;
            image.metadata = None;
            image.bytes.clear();
            // Stamp the open file, not a possibly replaced pathname.
            match fs::File::open(&path) {
                Ok(mut file) => {
                    let meta = file.metadata().map_err(|e| Error::io("stat packed references", &path, e))?;
                    file.read_to_end(&mut image.bytes).map_err(|e| Error::io("read packed references", &path, e))?;
                    image.metadata = Some(meta);
                }
                Err(e) if missing(&e) => {}
                Err(e) => return Err(Error::io("read packed references", path, e)),
            }
        }
        Ok(image)
    }
}

impl<H: HashKind> RefStore<H> for Display<H> {
    fn read_batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        self.files.observe(query, page, |_| self.packed())
    }
    fn display_pages(&self, prefix: &[u8], consume: &mut dyn FnMut(&mut RefPage<H>) -> Result<()>) -> Result<()> {
        self.files.listing(prefix, consume, |_| self.packed())
    }
    fn read_for_update(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        self.files.check_update_path(name)?;
        self.read(name)
    }
    fn read(&self, name: RefName<'_>) -> Result<Option<Target<H>>> {
        self.files.read_with(name, || {
            let mut image = self.packed()?;
            let (bytes, index) = image.indexed::<H>(&self.files.common)?;
            Ok(index.lookup(bytes, name)?.map(|r| Target::Direct(r.id, r.peel)))
        })
    }
    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        self.files.reflog(name)
    }
    fn reflog_for_edit(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        self.files.reflog_for_edit(name)
    }
    fn reflog_names(&self) -> Result<Vec<Vec<u8>>> {
        self.files.reflog_names()
    }
    fn reflog_exists(&self, name: RefName<'_>) -> Result<bool> {
        self.files.reflog_exists(name)
    }
    fn prepare<'a>(&self, _: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        Err(Error::unsupported("write through display references"))
    }
    fn prune_log_update(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()> {
        self.prune_log(name, cut, rewrite)
    }
    fn prune_log(&self, _: RefName<'_>, _: crate::LogCut<H>, _: bool) -> Result<()> {
        Err(Error::unsupported("write through display references"))
    }
}
