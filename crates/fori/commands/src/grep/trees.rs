use super::{Drivers, FileKind, Matches, Search};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{DIRECTORY, TreeIter};
use fori_index::Image;
use fori_odb::{Batch, Body};
use fori_work::SnapshotAttributes;
use std::ops::Range;

#[derive(Default)]
struct Names {
    bytes: Vec<u8>,
    spans: Vec<Range<usize>>,
}

impl<H: HashKind> Search<'_, H> {
    pub(super) fn cached(&self, image: &Image<H>, paths: &[&[u8]], ids: &[Id<H>], out: &mut Matches) -> Result<()> {
        self.opts.parallel(ids, out, |start, chunk, result| {
            let mut reader = self.store.reader();
            let mut attrs = SnapshotAttributes::from_index(self.repo, image, |id, data| reader.read(id, data))?;
            let names = paths.iter().skip(start).copied();
            self.blobs(names, chunk, b"", |path, cache| self.kind(attrs.query(path, false)?, cache), result)
        })
    }

    pub(super) fn tree(&self, tree: Id<H>, prefix: &[u8], out: &mut Matches) -> Result<()> {
        let mut names = Names::default();
        let mut ids = Vec::new();
        self.walk(tree, &mut Vec::new(), 0, &mut names, &mut ids)?;
        self.opts.parallel(&ids, out, |start, chunk, result| {
            let mut reader = self.store.reader();
            let mut attrs = SnapshotAttributes::from_tree(self.repo, tree, |id, data| reader.read(id, data))?;
            let paths = names.spans.iter().skip(start).filter_map(|r| names.bytes.get(r.clone()));
            self.blobs(paths, chunk, prefix, |path, cache| self.kind(attrs.query(path, false)?, cache), result)
        })
    }

    fn walk(
        &self,
        tree: Id<H>,
        path: &mut Vec<u8>,
        depth: usize,
        names: &mut Names,
        ids: &mut Vec<Id<H>>,
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep grep tree"));
        }
        let mut data = Vec::new();
        if self.store.read(&tree, &mut data)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        let base = path.len();
        for entry in TreeIter::<H>::new(&data) {
            let entry = entry?;
            path.truncate(base);
            path.extend_from_slice(entry.name);
            match entry.item.mode {
                DIRECTORY => {
                    path.push(b'/');
                    self.walk(entry.item.id, path, depth.saturating_add(1), names, ids)?;
                }
                0o160000 => return Err(Error::unsupported("grep submodules")),
                0o100644 | 0o100755 if self.selected(path)? => {
                    let start = names.bytes.len();
                    names.bytes.extend_from_slice(path);
                    names.spans.push(start..names.bytes.len());
                    ids.push(entry.item.id);
                }
                _ => (),
            }
        }
        Ok(())
    }

    fn blobs<'a>(
        &self,
        mut paths: impl Iterator<Item = &'a [u8]>,
        ids: &[Id<H>],
        tree: &[u8],
        mut kind: impl for<'d> FnMut(&[u8], &'d mut Drivers) -> Result<FileKind<'d>>,
        out: &mut Matches,
    ) -> Result<()> {
        let mut reader = self.store.reader();
        let mut drivers = Drivers::default();
        let mut page = Batch::new(8 << 20);
        let mut large = Vec::new();
        let mut name = Vec::new();
        for chunk in ids.chunks(512) {
            for result in reader.read_into(chunk, &mut page) {
                let path = paths.next().ok_or_else(|| Error::corrupt("missing grep path"))?;
                let data = match result? {
                    Body::Bytes(ObjectKind::Blob, bytes) => bytes,
                    Body::Stream(id) if reader.read(&id, &mut large)? == ObjectKind::Blob => large.as_slice(),
                    _ => return Err(Error::corrupt("expected grep blob")),
                };
                let Some(candidate) = self.opts.candidate(data) else { continue };
                self.name(path, tree, &mut name)?;
                self.opts.search(candidate, &name, kind(path, &mut drivers)?, out)?;
                if out.hit && self.opts.quiet {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
