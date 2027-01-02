use super::{Context, Drivers, FileKind, Matches, Search, Snapshot};
use crate::submodule::children::Children;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{DIRECTORY, TreeIter};
use fori_index::Image;
use fori_odb::{Batch, Body};
use fori_work::{Cleaner, SnapshotAttributes};
use std::ops::Range;

pub(super) struct SparseScan {
    prefixes: Option<Vec<Vec<u8>>>,
    names: Names,
}

#[derive(Default)]
struct Names {
    links: Vec<(usize, Vec<u8>)>,
    scratch: Vec<u8>,
    bytes: Vec<u8>,
    spans: Vec<Range<usize>>,
    sparse_bytes: Option<usize>,
}

impl<H: HashKind> Search<'_, H> {
    pub(super) fn cached(&self, image: &Image<H>, paths: &[&[u8]], ids: &[Id<H>], out: &mut Matches) -> Result<()> {
        self.opts.parallel(ids, out, |start, chunk, result| {
            let mut reader = self.store.reader();
            let names = paths.iter().skip(start).copied();
            if self.repo.layout.worktree.is_none() {
                let mut attrs = SnapshotAttributes::from_index(self.repo, image, |id, data| {
                    reader.read(&self.replacements.resolve(*id)?, data)
                })?;
                return self.blobs(
                    names,
                    chunk,
                    b"",
                    |path, cache| self.kind(attrs.query(path, false)?, cache),
                    result,
                );
            }
            // The data comes from the index, but attributes still prefer
            // the working tree, falling back to the corresponding index blob.
            let mut attrs = Cleaner::with_blobs(self.repo, image, |id: &Id<H>, data| {
                if reader.read(&self.replacements.resolve(*id)?, data)? != ObjectKind::Blob {
                    return Err(Error::corrupt("expected attribute blob"));
                }
                Ok(())
            })?;
            self.blobs(names, chunk, b"", |path, cache| self.kind(attrs.checkout_attributes(path)?, cache), result)
        })
    }

    pub(super) fn sparse_scan(&self) -> SparseScan {
        SparseScan {
            prefixes: self.paths.literal_prefixes(),
            names: Names { sparse_bytes: Some(0), ..Names::default() },
        }
    }

    pub(super) fn cached_directory(
        &self,
        image: &Image<H>,
        entry: fori_index::Entry<'_, H>,
        scan: &mut SparseScan,
        out: &mut Matches,
    ) -> Result<()> {
        let names = &mut scan.names;
        let full = self.full(entry.path, &mut names.scratch);
        if self.opts.paths.is_empty() {
            if !full.starts_with(self.prefix) && !self.prefix.starts_with(full) {
                return Ok(());
            }
        } else if let Some(prefixes) = &scan.prefixes
            && !prefixes.iter().any(|p| {
                p.starts_with(full) || full.strip_prefix(p.as_slice()).is_some_and(|rest| rest.starts_with(b"/"))
            })
        {
            return Ok(());
        }
        let mut ids = Vec::new();
        names.spans.clear();
        names.bytes.clear();
        self.walk(entry.id, &mut entry.path.to_vec(), 0, names, &mut ids, &mut self.selector(image)?)?;
        if !names.links.is_empty() {
            return Err(Error::unsupported("recursive grep in a sparse directory"));
        }
        let paths = names
            .spans
            .iter()
            .map(|range| names.bytes.get(range.clone()).ok_or_else(|| Error::corrupt("invalid sparse grep path")))
            .collect::<Result<Vec<_>>>()?;
        self.cached(image, &paths, &ids, out)
    }

    pub(super) fn converted_tree(
        &self,
        tree: Id<H>,
        prefix: &[u8],
        converters: Option<&super::Converters>,
        out: &mut Matches,
    ) -> Result<()> {
        let empty = Image::<H>::empty();
        let mut names = Names::default();
        let mut ids = Vec::new();
        self.walk(tree, &mut Vec::new(), 0, &mut names, &mut ids, &mut self.selector(&empty)?)?;
        let paths = names
            .spans
            .iter()
            .map(|r| names.bytes.get(r.clone()).ok_or_else(|| Error::corrupt("invalid grep path")))
            .collect::<Result<Vec<_>>>()?;
        self.scan_files(&empty, &paths, out, converters, &ids, prefix)
    }

    pub(super) fn tree(
        &mut self,
        ctx: &Context<'_>,
        tree: Id<H>,
        prefix: &[u8],
        out: &mut Matches,
        pending: &mut Vec<super::nested::Pending<H>>,
    ) -> Result<Option<super::nested::Download<H>>> {
        let mut names = Names::default();
        let mut ids = Vec::new();
        // A pathspec on a named tree consults the current checkout, just like its diff drivers.
        let empty = Image::<H>::empty();
        self.walk(tree, &mut Vec::new(), 0, &mut names, &mut ids, &mut self.selector(&empty)?)?;
        let download = self.promises(ctx, &ids, &names.links)?;
        let mut start = 0;
        if !names.links.is_empty() {
            let snapshot = Snapshot::<H>::read_for_diff(&self.repo.layout.index_file)?;
            let children = Children::active(ctx, &snapshot)?;
            let historical = children.historical_paths(&self.store, self.replacements.resolve(tree)?)?;
            for (at, path) in &names.links {
                self.tree_run(tree, prefix, &names, &ids, start..*at, out)?;
                let id = ids.get(*at).ok_or_else(|| Error::corrupt("missing grep gitlink"))?;
                let active =
                    historical.get(path).ok_or_else(|| Error::unsupported("historical or inactive grep submodule"))?;
                let rev = super::nested::Revision { id: *id, prefix, active, pending };
                self.child(ctx, &children, path, Some(rev), out)?;
                start = at.saturating_add(1);
            }
        }
        self.tree_run(tree, prefix, &names, &ids, start..ids.len(), out)?;
        Ok(download)
    }

    fn tree_run(
        &self,
        tree: Id<H>,
        prefix: &[u8],
        names: &Names,
        ids: &[Id<H>],
        range: Range<usize>,
        out: &mut Matches,
    ) -> Result<()> {
        let ids = ids.get(range.clone()).ok_or_else(|| Error::corrupt("invalid grep tree run"))?;
        let spans = names.spans.get(range).ok_or_else(|| Error::corrupt("invalid grep tree paths"))?;
        self.opts.parallel(ids, out, |start, chunk, result| {
            let paths = spans.iter().skip(start).filter_map(|r| names.bytes.get(r.clone()));
            if self.repo.layout.worktree.is_none() {
                let mut reader = self.store.reader();
                let mut attrs = SnapshotAttributes::from_tree(self.repo, tree, |id, data| {
                    reader.read(&self.replacements.resolve(*id)?, data)
                })?;
                return self.blobs(
                    paths,
                    chunk,
                    prefix,
                    |path, cache| self.kind(attrs.query(path, false)?, cache),
                    result,
                );
            }
            // Explicit tree searches do not preload the index for attributes.
            let empty = Image::<H>::empty();
            let mut attrs = crate::cleaner(self.repo, &empty)?;
            self.blobs(paths, chunk, prefix, |path, cache| self.kind(attrs.checkout_attributes(path)?, cache), result)
        })
    }

    // Tree traversal tests the gitlink itself before descending. A wildcard
    // can keep it interesting, but its fixed prefix must fit in the link.
    fn tree_link(&self, path: &[u8], scratch: &mut Vec<u8>) -> Result<bool> {
        use std::os::unix::ffi::OsStrExt;
        let full = self.full(path, scratch);
        if self.opts.paths.is_empty() {
            return Ok(full.starts_with(self.prefix));
        }
        if self.paths.matches(full, None)? {
            return Ok(true);
        }
        for arg in &self.opts.paths {
            let raw = arg.as_bytes();
            if raw.starts_with(b":") || raw.contains(&b'\\') || raw.split(|&c| c == b'/').any(|c| c == b"..") {
                return Err(Error::unsupported("complex recursive grep tree pathspec"));
            }
            let raw = raw.strip_prefix(b"./").unwrap_or(raw);
            if let Some(i) = memchr::memchr3(b'*', b'?', b'[', raw)
                && let Some(relative) = full.strip_prefix(self.prefix)
                && relative.starts_with(raw.split_at(i).0)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn walk(
        &self,
        tree: Id<H>,
        path: &mut Vec<u8>,
        depth: usize,
        names: &mut Names,
        ids: &mut Vec<Id<H>>,
        selected: &mut impl FnMut(&[u8], &mut Vec<u8>) -> Result<bool>,
    ) -> Result<()> {
        if depth > 256 {
            return Err(Error::unsupported("deep grep tree"));
        }
        let mut data = Vec::new();
        if self.store.read(&self.replacements.resolve(tree)?, &mut data)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        let base = path.len();
        for entry in TreeIter::<H>::new(&data) {
            let entry = entry?;
            path.truncate(base);
            path.extend_from_slice(entry.name);
            // Bound logical traversal even if the same subtree is reused
            // exponentially and no leaf matches the pathspec.
            if let Some(bytes) = &mut names.sparse_bytes {
                *bytes = bytes.saturating_add(path.len()).saturating_add(64);
                if *bytes > 256 * 1024 * 1024 {
                    return Err(Error::unsupported("large sparse grep tree"));
                }
            }
            match entry.item.mode {
                DIRECTORY => {
                    path.push(b'/');
                    self.walk(entry.item.id, path, depth.saturating_add(1), names, ids, selected)?;
                }
                0o160000 if self.opts.recurse => {
                    let descend = if self.paths.needs_attributes() {
                        selected(path, &mut names.scratch)?
                    } else {
                        self.tree_link(path, &mut names.scratch)?
                    };
                    if !descend {
                        continue;
                    }
                    names.links.push((ids.len(), path.clone()));
                    names.spans.push(0..0);
                    ids.push(entry.item.id);
                }
                0o100644 | 0o100755 => {
                    if !selected(path, &mut names.scratch)? {
                        continue;
                    }
                    let start = names.bytes.len();
                    names.bytes.extend_from_slice(path);
                    names.spans.push(start..names.bytes.len());
                    ids.push(self.replacements.resolve(entry.item.id)?);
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
        let mut page = Batch::filling(8 << 20);
        let mut large = Vec::new();
        let mut name = Vec::new();
        let mut scratch = Vec::new();
        // Keep more requests inside the byte cap so they use pack order.
        for chunk in ids.chunks(128) {
            for result in reader.read_into(chunk, &mut page) {
                let path = paths.next().ok_or_else(|| Error::corrupt("missing grep path"))?;
                let data = match result.map_err(|e| {
                    if matches!(e.reason(), fori_core::Reason::Missing(_))
                        && crate::submodule::children::partial(self.repo)
                    {
                        Error::unsupported("grep requires promised blobs")
                    } else {
                        e
                    }
                })? {
                    Body::Bytes(ObjectKind::Blob, bytes) => bytes,
                    Body::Stream(id) if reader.read(&id, &mut large)? == ObjectKind::Blob => large.as_slice(),
                    _ => return Err(Error::corrupt("expected grep blob")),
                };
                let Some(candidate) = self.opts.candidate(data) else { continue };
                self.name(path, tree, &mut name, &mut scratch)?;
                self.opts.search(candidate, &name, kind(path, &mut drivers)?, out)?;
                if out.hit && self.opts.quiet {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
