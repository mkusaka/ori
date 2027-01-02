mod freshen;
mod private;
mod recovery;
#[cfg(test)]
mod tests;
mod tiny;
use super::{ObjectStore, loose_path};
use fori_core::{
    Error, FileMode, FsyncMethod, HashKind, Id, ObjectHasher, ObjectKind, Reason, Result, TempFile, fsync_with,
    hash_object,
};
use private::{Access, Directory, Staged};
use rustix::fs::{AtFlags, CWD, Mode, OFlags, Timespec, Timestamps, UTIME_NOW, linkat, open, openat, utimensat};
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use zlib_rs::{Deflate, DeflateFlush, Status};

pub(super) fn compress(z: &mut Deflate, mut bytes: &[u8], out: &mut impl Write) -> Result<()> {
    let flush = if bytes.is_empty() { DeflateFlush::Finish } else { DeflateFlush::NoFlush };
    let mut buf = [0; 32768];
    loop {
        let before = (z.total_in(), z.total_out());
        let status = z.compress(bytes, &mut buf, flush).map_err(|_| Error::invalid("compression failed"))?;
        let used = (z.total_in() - before.0) as usize;
        let n = (z.total_out() - before.1) as usize;
        out.write_all(&buf[..n]).map_err(|e| Error::io("compress", "object", e))?;
        bytes = &bytes[used..];
        if status == Status::StreamEnd || (bytes.is_empty() && flush == DeflateFlush::NoFlush) {
            return Ok(());
        }
        if used == 0 && n == 0 {
            return Err(Error::invalid("compression stalled"));
        }
    }
}

pub(super) fn share_directory(path: &Path, setting: i32) -> Result<()> {
    if setting == 0 {
        return Ok(());
    }
    let file = fanout_dir(path).map_err(|e| Error::io("open", path, e))?;
    share_file(&file, path, setting)
}

pub(super) fn share_file(file: &fs::File, path: &Path, setting: i32) -> Result<()> {
    if setting == 0 {
        return Ok(());
    }
    let meta = file.metadata().map_err(|e| Error::io("stat", path, e))?;
    let old = meta.permissions().mode() & 0o7777;
    let mut bits = setting.unsigned_abs() & 0o777;
    if old & 0o200 == 0 {
        bits &= !0o222;
    }
    if setting > 0 {
        bits |= old;
    } else {
        bits |= old & 0o7000;
    }
    if meta.is_dir() {
        bits |= (bits & 0o444) >> 2;
        if bits & 0o060 != 0 {
            bits |= 0o2000;
        }
    }
    if old != bits {
        file.set_permissions(Permissions::from_mode(bits)).map_err(|e| Error::io("chmod", path, e))?;
    }
    Ok(())
}

fn fanout_dir(dir: &Path) -> io::Result<fs::File> {
    Ok(open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into())
}

fn loose_file(parent: &fs::File, leaf: &std::ffi::OsStr) -> io::Result<fs::File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    Ok(openat(parent, leaf, flags, Mode::empty())?.into())
}

fn touch_loose(path: &Path) -> bool {
    let (Some(dir), Some(leaf)) = (path.parent(), path.file_name()) else { return false };
    let Ok(file) = fanout_dir(dir).and_then(|parent| loose_file(&parent, leaf)) else { return false };
    touch_open_loose(path, &file)
}

fn touch_open_loose(path: &Path, file: &fs::File) -> bool {
    let Ok(before) = file.metadata() else { return false };
    if !before.is_file() || before.len() == 0 {
        return false;
    }
    freshen::reused(renew(file).is_ok(), || {
        path.symlink_metadata().is_ok_and(|named| named.dev() == before.dev() && named.ino() == before.ino())
    })
}

fn renew(file: &fs::File) -> io::Result<()> {
    let now = Timespec { tv_sec: 0, tv_nsec: UTIME_NOW };
    Ok(rustix::fs::futimens(file, &Timestamps { last_access: now, last_modification: now })?)
}

fn touch(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() != 0) {
        return false;
    }
    let now = Timespec { tv_sec: 0, tv_nsec: UTIME_NOW };
    let times = Timestamps { last_access: now, last_modification: now };
    utimensat(CWD, path, &times, AtFlags::empty()).is_ok()
}

#[derive(Clone, Copy)]
enum Publish {
    Link { freshen: bool },
    Move { freshen: bool },
}

impl Publish {
    fn freshen(self) -> bool {
        match self {
            Self::Link { freshen } | Self::Move { freshen } => freshen,
        }
    }

    // Returns false on collision; callers still verify the existing object.
    fn install<H: HashKind>(
        self,
        id: &Id<H>,
        source: &Staged,
        parent: &fs::File,
        leaf: &std::ffi::OsStr,
    ) -> io::Result<bool> {
        use rustix::{
            fs::{RenameFlags, renameat_with},
            io::Errno,
        };
        use std::sync::{
            Mutex,
            atomic::{AtomicU8, Ordering},
        };
        const UNKNOWN: u8 = 0;
        const SUPPORTED: u8 = 1;
        const UNSUPPORTED: u8 = 2;
        static CAPABILITY: AtomicU8 = AtomicU8::new(UNKNOWN);
        static FIRST_MOVE: Mutex<()> = Mutex::new(());
        let name = source.name()?;
        if matches!(self, Self::Move { .. }) {
            // On an unsupported filesystem the first batch must not probe
            // once per worker. Once known, writers never take this mutex.
            let _probe = (CAPABILITY.load(Ordering::Relaxed) == UNKNOWN)
                .then(|| FIRST_MOVE.lock().map_err(|_| io::Error::other("object publisher failed")))
                .transpose()?;
            let capability = CAPABILITY.load(Ordering::Relaxed);
            if capability != UNSUPPORTED {
                source.check(id, Access::Publish)?;
                let moved = match renameat_with(&source.dir.file, name, parent, leaf, RenameFlags::NOREPLACE) {
                    Ok(()) => Some(true),
                    Err(Errno::EXIST) => Some(false),
                    Err(e) if [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS, Errno::INVAL].contains(&e) => {
                        CAPABILITY.store(UNSUPPORTED, Ordering::Relaxed);
                        None
                    }
                    Err(e) => return Err(e.into()),
                };
                if let Some(moved) = moved {
                    if capability == UNKNOWN {
                        CAPABILITY.store(SUPPORTED, Ordering::Relaxed);
                    }
                    if moved {
                        source.mark_moved();
                        fori_core::trace::count("odb", "loose-rename");
                    }
                    return Ok(moved);
                }
            }
        }
        source.check(id, Access::Publish)?;
        match linkat(&source.dir.file, name, parent, leaf, AtFlags::empty()) {
            Ok(()) => Ok(true),
            Err(Errno::EXIST) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

#[derive(Default)]
enum PackUse<H: HashKind> {
    #[default]
    Unseen,
    Skip,
    Fresh(Vec<Id<H>>),
}

#[derive(Clone, Copy)]
enum BatchId<H: HashKind> {
    Compare(Option<Id<H>>),
    Checked(Id<H>),
    Known(Id<H>),
}

/// Tree bytes named while building the candidate, before starting any writes.
#[derive(Default)]
pub struct TreeDrafts<H: HashKind>(std::collections::BTreeMap<Id<H>, Vec<u8>>);

impl<H: HashKind> TreeDrafts<H> {
    pub fn push(&mut self, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(ObjectKind::Tree, data)?;
        self.0.entry(id).or_insert_with(|| data.to_vec());
        Ok(id)
    }
}

fn object_workers(work: usize) -> usize {
    // Concurrent metadata writers lose on the measured Linux filesystem.
    if cfg!(target_os = "linux") { 1 } else { fori_core::threads(work.min(4)) }
}

/// Writes in a private namespace until all clean filters have succeeded.
pub struct Transaction<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    dir: Option<std::sync::Arc<Directory>>,
    pending: std::collections::BTreeMap<Id<H>, Staged>,
    trees: TreeDrafts<H>,
    blobs: std::collections::BTreeMap<Id<H>, Vec<u8>>,
    blob_bytes: usize,
    tree_presence: Option<super::TreePresence<'a, H>>,
    catalog: Option<std::sync::Arc<super::pack::Snapshot<H>>>,
    touched: Vec<PackUse<H>>,
    reused_loose: std::collections::BTreeSet<Id<H>>,
    fanout: Option<[bool; 256]>,
    compressor: Option<Deflate>,
}
impl<H: HashKind> Drop for Transaction<'_, H> {
    fn drop(&mut self) {
        for (id, source) in &self.pending {
            private::warn(&source.path, source.remove(id), io::stderr());
        }
        if let Some(dir) = &self.dir {
            private::warn(&dir.path, dir.remove(), io::stderr());
        }
    }
}

impl Directory {
    fn remove(&self) -> io::Result<()> {
        self.check()?;
        fs::remove_dir(&self.path)
    }
}

impl<'a, H: HashKind> Transaction<'a, H> {
    // A single-object caller may start destructive work as soon as write returns.
    // Keep the public link even if retiring its private name fails.
    fn retire(mut self) -> Result<()> {
        while let Some(entry) = self.pending.first_entry() {
            let source = entry.get();
            source.remove(entry.key()).map_err(|e| Error::io("remove temporary object", &source.path, e))?;
            entry.remove();
        }
        if let Some(dir) = self.dir.take() {
            dir.remove().map_err(|e| Error::io("remove temporary object directory", &dir.path, e))?;
        }
        Ok(())
    }

    fn private_dir(&mut self) -> Result<&Path> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if self.dir.is_none() {
            for _ in 0..128 {
                let dir = self.store.root.join(format!(
                    "tmp_objdir-fori-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {
                        self.dir = Some(Directory::pin(dir)?);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(Error::io("create temporary object directory", &self.store.root, e)),
                }
            }
        }
        self.dir.as_ref().map(|d| d.path.as_path()).ok_or_else(|| {
            Error::io("create temporary object directory", &self.store.root, io::ErrorKind::AlreadyExists.into())
        })
    }
    fn existing(&mut self, id: &Id<H>, batch: usize) -> Result<bool> {
        // Several paths can reuse the same loose object. Refresh it once
        // here and once at commit, which also checks that it is still named.
        if self.reused_loose.contains(id) {
            return Ok(true);
        }
        if self.catalog.is_none() {
            let snapshot = self.store.indexes(false)?;
            let snapshot = if snapshot.changed() { self.store.indexes(true)? } else { snapshot };
            self.touched.resize_with(snapshot.indexes.len(), PackUse::default);
            self.catalog = Some(snapshot);
        }
        if let Some(snapshot) = &self.catalog {
            for (index, touched) in snapshot.iter().zip(&mut self.touched) {
                if index.find(id)?.is_none() || super::temporary_pack(&index.path) {
                    continue;
                }
                if matches!(touched, PackUse::Unseen) {
                    *touched = if !index.path.with_extension("mtimes").exists() && touch(&index.path) {
                        PackUse::Fresh(Vec::new())
                    } else {
                        PackUse::Skip
                    };
                }
                if let PackUse::Fresh(ids) = touched {
                    ids.push(*id);
                    return Ok(true);
                }
            }
        }
        // A full page probes all its objects before staging even the first.
        // Count that page when deciding whether per-name probes pay off.
        if self.fanout.is_none() && (batch >= 32 || self.pending.len() + self.reused_loose.len() >= 32) {
            self.fanout = Some(self.store.fanout()?);
        }
        let first = id.as_bytes().first().ok_or_else(|| Error::invalid("empty object ID"))?;
        let found = self.fanout.as_ref().is_none_or(|dirs| dirs[usize::from(*first)])
            && self.store.dirs().any(|root| touch_loose(&loose_path(root, id)));
        if found {
            self.reused_loose.insert(*id);
        }
        Ok(found)
    }
    pub fn write(&mut self, kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
        self.write_unless(kind, data, None)
    }

    /// A staged object will be linked from our checked draft, or its existing
    /// destination will be decoded and checked on a link collision.
    pub fn staged(&self, id: &Id<H>) -> bool {
        self.pending.contains_key(id)
    }
    /// Compare with an index entry without freshening or staging an unchanged blob.
    pub fn write_blob_if_changed(&mut self, data: &[u8], old: Option<Id<H>>) -> Result<Id<H>> {
        self.write_unless(ObjectKind::Blob, data, old)
    }
    fn write_unless(&mut self, kind: ObjectKind, data: &[u8], unchanged: Option<Id<H>>) -> Result<Id<H>> {
        let id = hash_object(kind, data)?;
        if Some(id) != unchanged {
            self.stage_known(id, kind, data, 1)?;
        }
        Ok(id)
    }
    fn stage_known(&mut self, id: Id<H>, kind: ObjectKind, data: &[u8], batch: usize) -> Result<()> {
        if !self.pending.contains_key(&id) && !self.existing(&id, batch)? {
            let temp = self.compressed(kind, data)?;
            self.store.finish_pending(&temp)?;
            self.stage(id, temp)?;
        }
        Ok(())
    }
    /// Input order is significant. An unchanged index blob needs only the comparison hash.
    pub fn write_blobs(&mut self, blobs: &[(&[u8], Option<Id<H>>)]) -> Result<Vec<Id<H>>> {
        let bytes = blobs.iter().fold(0usize, |n, (data, _)| n.saturating_add(data.len()));
        let inputs = blobs.iter().map(|&(data, old)| (data, BatchId::Compare(old))).collect::<Vec<_>>();
        let work = (inputs.len() / 32).max(bytes / (512 << 10));
        self.write_parallel(ObjectKind::Blob, &inputs, object_workers(work.min(inputs.len())))
    }

    /// Keep at most one page of already-owned blob bytes for rename recovery.
    /// Larger or streaming batches can still recover from their private links.
    pub fn retain_blob(&mut self, id: Id<H>, data: Vec<u8>) {
        let bytes = self.blob_bytes.saturating_add(data.capacity());
        if bytes <= 4 << 20
            && self.pending.contains_key(&id)
            && let std::collections::btree_map::Entry::Vacant(slot) = self.blobs.entry(id)
        {
            self.blob_bytes = bytes;
            slot.insert(data);
        }
    }

    /// The builder needs each tree ID before it builds the parent. Compute all
    /// names first, then stage the compressed bodies with the blob writer.
    pub fn write_trees(&mut self, trees: TreeDrafts<H>, presence: super::TreePresence<'a, H>) -> Result<()> {
        if !presence.same_store(self.store) || self.tree_presence.is_some() {
            return Err(Error::invalid("tree presence belongs to one batch"));
        }
        let inputs = trees.0.iter().map(|(id, data)| (data.as_slice(), BatchId::Known(*id))).collect::<Vec<_>>();
        let workers = object_workers(inputs.len().div_ceil(16));
        self.write_parallel(ObjectKind::Tree, &inputs, workers)?;
        self.trees = trees;
        self.tree_presence = Some(presence);
        Ok(())
    }

    /// Stage precomputed merge or replay objects, checking their supplied IDs.
    pub fn write_checked<'b>(
        &mut self,
        kind: ObjectKind,
        items: impl IntoIterator<Item = (Id<H>, &'b [u8])>,
    ) -> Result<()> {
        let inputs = items.into_iter().map(|(id, data)| (data, BatchId::Checked(id))).collect::<Vec<_>>();
        let workers = object_workers(inputs.len().div_ceil(16));
        self.write_parallel(kind, &inputs, workers).map(|_| ())
    }

    fn write_parallel(
        &mut self,
        kind: ObjectKind,
        inputs: &[(&[u8], BatchId<H>)],
        workers: usize,
    ) -> Result<Vec<Id<H>>> {
        let resolve = |data: &[u8], name| -> Result<_> {
            match name {
                BatchId::Compare(old) => Ok((hash_object(kind, data)?, old)),
                BatchId::Checked(id) if hash_object(kind, data)? != id => Err(Error::corrupt("object ID mismatch")),
                BatchId::Checked(id) | BatchId::Known(id) => Ok((id, None)),
            }
        };
        if workers == 1 {
            return inputs
                .iter()
                .map(|&(data, name)| {
                    let (id, old) = resolve(data, name)?;
                    if Some(id) != old {
                        self.stage_known(id, kind, data, inputs.len())?;
                    }
                    Ok(id)
                })
                .collect();
        }
        fori_core::trace::count("odb", "parallel-stage");
        let store = self.store;
        let state = std::sync::Mutex::new((self, std::collections::BTreeSet::new()));
        let lock = || state.lock().map_err(|_| Error::invalid("object worker failed"));
        let mut ids = vec![Id::null(); inputs.len()];
        let size = inputs.len().div_ceil(workers);
        std::thread::scope(|scope| -> Result<()> {
            let mut tasks = Vec::new();
            for (input, output) in inputs.chunks(size).zip(ids.chunks_mut(size)) {
                let lock = &lock;
                let task = std::thread::Builder::new()
                    .spawn_scoped(scope, move || -> Result<()> {
                        let mut compressor = None;
                        let mut directory = None;
                        for (&(data, name), slot) in input.iter().zip(output) {
                            let (id, old) = resolve(data, name)?;
                            *slot = id;
                            if Some(id) == old {
                                continue;
                            }
                            {
                                let mut state = lock()?;
                                if !state.1.insert(id)
                                    || state.0.pending.contains_key(&id)
                                    || state.0.existing(&id, inputs.len())?
                                {
                                    continue;
                                }
                                if directory.is_none() {
                                    state.0.private_dir()?;
                                    directory = state.0.dir.clone();
                                }
                            }
                            let dir = directory.as_ref().ok_or_else(|| Error::invalid("missing object directory"))?;
                            let temp = store.compress_temp(&dir.path, &mut compressor, kind, data)?;
                            store.finish_pending(&temp)?;
                            let source = Staged::close(dir, temp)?;
                            lock()?.0.pending.insert(id, source);
                        }
                        Ok(())
                    })
                    .map_err(|e| Error::io("start object worker", &store.root, e))?;
                tasks.push(task);
            }
            for task in tasks {
                task.join().map_err(|_| Error::invalid("object worker failed"))??;
            }
            Ok(())
        })?;
        Ok(ids)
    }
    fn compressed(&mut self, kind: ObjectKind, data: &[u8]) -> Result<TempFile> {
        self.private_dir()?;
        let dir = self.dir.as_deref().ok_or_else(|| Error::invalid("missing object directory"))?;
        self.store.compress_temp(&dir.path, &mut self.compressor, kind, data)
    }
}
impl<H: HashKind> ObjectStore<H> {
    fn finish_pending(&self, temp: &TempFile) -> Result<()> {
        let method = match self.options.fsync_method {
            FsyncMethod::Batch => FsyncMethod::default(),
            method => method,
        };
        self.finish(temp, method)
    }
    fn compress_temp(
        &self,
        dir: &Path,
        compressor: &mut Option<Deflate>,
        kind: ObjectKind,
        data: &[u8],
    ) -> Result<TempFile> {
        let level = self.options.compression.unwrap_or(1);
        let mut temp = TempFile::new(dir, FileMode::ReadOnly)?;
        if level != 1 || !tiny::encode(kind, data, &mut temp)? {
            let z = compressor.get_or_insert_with(|| Deflate::new(level, true, 15));
            let result = (|| {
                let mut out = crate::DraftWriter::new(&mut temp);
                compress(z, kind.header(data.len() as u64, &mut [0; 32]), &mut out)?;
                if !data.is_empty() {
                    compress(z, data, &mut out)?;
                }
                compress(z, &[], &mut out)?;
                out.flush().map_err(|e| Error::io("write object", out.get_ref().path(), e))
            })();
            z.reset();
            result?;
        }
        Ok(temp)
    }
}
impl<H: HashKind> Transaction<'_, H> {
    fn stage(&mut self, id: Id<H>, temp: TempFile) -> Result<&Staged> {
        let dir = self.dir.as_ref().ok_or_else(|| Error::invalid("missing object directory"))?;
        Ok(match self.pending.entry(id) {
            std::collections::btree_map::Entry::Vacant(slot) => slot.insert(Staged::close(dir, temp)?),
            std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
        })
    }
    pub fn commit(self) -> Result<()> {
        self.commit_with(|_| None)
    }

    /// Read-only access to trees already named by this transaction.
    pub fn tree_drafts(&self) -> impl Iterator<Item = (Id<H>, &[u8])> {
        self.trees.0.iter().map(|(id, bytes)| (*id, bytes.as_slice()))
    }

    /// Publish while the caller still has the bytes needed to recover a pruned name.
    pub fn commit_one(self, id: Id<H>, kind: ObjectKind, data: &[u8]) -> Result<()> {
        self.commit_with(|key| (*key == id).then_some((kind, data)))
    }

    fn commit_with<'b>(self, recover: impl Fn(&Id<H>) -> Option<(ObjectKind, &'b [u8])> + Sync) -> Result<()> {
        let _phase = fori_core::trace::region("odb", "publish-loose");
        if let Some(dir) = &self.dir {
            dir.check().map_err(|e| Error::io("check temporary object directory", &dir.path, e))?;
        }
        // Revalidate the packs relied on by this transaction before publishing any names.
        if let Some(snapshot) = &self.catalog {
            for (index, touched) in snapshot.iter().zip(&self.touched) {
                if let PackUse::Fresh(ids) = touched
                    && !index.path.is_file()
                {
                    self.store.indexes(true)?;
                    for id in ids {
                        if !self.store.freshen(id)? {
                            return Err(Reason::Missing(id.to_string()).into());
                        }
                    }
                }
            }
        }
        // Git object-file.c: flush_batched_fsync. All private files have
        // completed writeout; barrier failure must precede the first link.
        // Like Git, commit the barrier even if every write was deduplicated.
        if self.store.options.fsync_loose && self.store.options.fsync_method == FsyncMethod::Batch {
            let barrier = TempFile::new(&self.store.root, FileMode::Private)?;
            fsync_with(barrier.file(), FsyncMethod::Fsync)
                .map_err(|e| Error::io("flush object batch", barrier.path(), e))?;
            barrier.discard()?;
        }
        if let Some(presence) = &self.tree_presence {
            presence.finish()?;
        }
        let pending = self.pending.iter().collect::<Vec<_>>();
        let groups =
            pending.chunk_by(|(a, _), (b, _)| a.as_bytes().first() == b.as_bytes().first()).collect::<Vec<_>>();
        let store = self.store;
        let trees = &self.trees.0;
        let blobs = &self.blobs;
        let recover = |id: &Id<H>| {
            trees
                .get(id)
                .map(|data| (ObjectKind::Tree, data.as_slice()))
                .or_else(|| blobs.get(id).map(|data| (ObjectKind::Blob, data.as_slice())))
                .or_else(|| recover(id))
        };
        let publish = |groups: &[&[(&Id<H>, &Staged)]]| -> Result<()> {
            for group in groups {
                let mut fanout = None;
                let repeated = group.len() > 1;
                for &(id, source) in *group {
                    let dest = loose_path(&store.root, id);
                    let mode = if recover(id).is_some() {
                        Publish::Move { freshen: true }
                    } else {
                        Publish::Link { freshen: true }
                    };
                    store.publish_in(id, source, &dest, mode, repeated.then_some(&mut fanout))?;
                }
            }
            Ok(())
        };
        let workers = object_workers(groups.len().div_ceil(16));
        if workers == 1 {
            publish(&groups)?;
        } else {
            fori_core::trace::count("odb", "parallel-publish");
            std::thread::scope(|scope| -> Result<()> {
                let mut tasks = Vec::new();
                for groups in groups.chunks(groups.len().div_ceil(workers)) {
                    tasks.push(
                        std::thread::Builder::new()
                            .spawn_scoped(scope, || publish(groups))
                            .map_err(|e| Error::io("start object publisher", &store.root, e))?,
                    );
                }
                for task in tasks {
                    task.join().map_err(|_| Error::invalid("object publisher failed"))??;
                }
                Ok(())
            })?;
        }
        // A peer can prune an earlier name during the batch. Recover from
        // the retained bytes after a move, or relink the original draft.
        for (id, source) in &self.pending {
            let dest = loose_path(&store.root, id);
            recovery::recover(
                dest.try_exists().map_err(|e| Error::io("stat", &dest, e))?,
                || source.moved(),
                || {
                    let (kind, data) = recover(id).ok_or_else(|| id.missing())?;
                    if hash_object(kind, data)? != *id {
                        return Err(Error::corrupt("loose object recovery ID mismatch"));
                    }
                    store.encode(kind, data, *id, &dest, None, None)
                },
                || store.publish_pending(id, source, &dest, true).map(|_| ()),
            )?;
        }
        for id in &self.reused_loose {
            if !self.store.freshen(id)? {
                return Err(Reason::Missing(id.to_string()).into());
            }
        }
        Ok(())
    }
}
impl<H: HashKind> ObjectStore<H> {
    pub fn transaction(&self) -> Transaction<'_, H> {
        Transaction {
            store: self,
            dir: None,
            pending: Default::default(),
            trees: Default::default(),
            blobs: Default::default(),
            blob_bytes: 0,
            tree_presence: None,
            catalog: None,
            touched: Vec::new(),
            reused_loose: Default::default(),
            fanout: None,
            compressor: None,
        }
    }
    fn freshen(&self, id: &Id<H>) -> Result<bool> {
        use std::sync::atomic::Ordering;
        let mut indexes = self.indexes(false)?;
        if indexes.changed() {
            indexes = self.indexes(true)?;
        }
        for idx in indexes.iter() {
            if idx.find(id)?.is_none() || super::temporary_pack(&idx.path) || idx.path.with_extension("mtimes").exists()
            {
                continue;
            }
            if idx.freshened.load(Ordering::Relaxed) && idx.path.is_file() {
                return Ok(true);
            }
            if touch(&idx.path) {
                idx.freshened.store(true, Ordering::Relaxed);
                return Ok(true);
            }
        }
        Ok(self.dirs().any(|root| touch_loose(&loose_path(root, id))))
    }
    fn publish_pending(&self, id: &Id<H>, source: &Staged, dest: &Path, freshen: bool) -> Result<bool> {
        self.publish_in(id, source, dest, Publish::Link { freshen }, None)
    }
    fn publish_in(
        &self,
        id: &Id<H>,
        source: &Staged,
        dest: &Path,
        mode: Publish,
        cached: Option<&mut Option<(fs::File, u64, u64)>>,
    ) -> Result<bool> {
        let dir = dest.parent().ok_or_else(|| Error::invalid("missing object directory"))?;
        let leaf = dest.file_name().ok_or_else(|| Error::invalid("missing object name"))?;
        let publish = |cached: Option<&mut Option<(fs::File, u64, u64)>>| -> io::Result<bool> {
            let open = || self.open_bucket(dir);
            let fresh;
            let parent = if let Some(slot) = cached {
                // Never publish into a fanout moved away since the previous link.
                if let Some((_, dev, ino)) = slot {
                    let meta = dir.symlink_metadata()?;
                    if meta.dev() != *dev || meta.ino() != *ino {
                        *slot = None;
                    }
                }
                if slot.is_none() {
                    let file = open()?;
                    let meta = file.metadata()?;
                    *slot = Some((file, meta.dev(), meta.ino()));
                }
                &slot.as_ref().ok_or_else(|| io::Error::other("missing fanout"))?.0
            } else {
                fresh = open()?;
                &fresh
            };
            fori_core::check_interrupt();
            match mode.install(id, source, parent, leaf)? {
                true => Ok(true),
                false => {
                    let file = loose_file(parent, leaf)?;
                    super::loose::decode(io::BufReader::new(&file), dest, id, Some(&mut io::sink()))
                        .map_err(io::Error::other)?;
                    if mode.freshen() {
                        renew(&file)?;
                    }
                    Ok(false)
                }
            }
        };
        let mut result = publish(cached);
        // Prune can remove an empty directory even while we hold its descriptor.
        for _ in 0..3 {
            let Err(err) = &result else { break };
            if !(err.kind() == io::ErrorKind::NotFound
                || cfg!(target_os = "macos") && err.kind() == io::ErrorKind::InvalidInput)
            {
                break;
            }
            result = publish(None);
        }
        result.map_err(|e| Error::io("publish object", dest, e))
    }

    fn open_bucket(&self, dir: &Path) -> io::Result<fs::File> {
        match fanout_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            result => return result,
        }
        let created = match fs::create_dir(dir) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        let file = fanout_dir(dir)?;
        if created && self.options.shared_repository != 0 {
            share_file(&file, dir, self.options.shared_repository).map_err(io::Error::other)?;
        }
        Ok(file)
    }

    fn destination(&self, id: &Id<H>) -> Result<PathBuf> {
        let path = loose_path(&self.root, id);
        let dir = path.parent().ok_or_else(|| Error::invalid("missing object directory"))?;
        if dir.symlink_metadata().is_ok_and(|metadata| metadata.is_dir()) {
            return Ok(path);
        }
        match fs::create_dir(dir) {
            Ok(()) if self.options.shared_repository != 0 => match fanout_dir(dir) {
                Ok(file) => share_file(&file, dir, self.options.shared_repository)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => (), // Publication retries after prune.
                Err(e) => return Err(Error::io("open", dir, e)),
            },
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(Error::io("create", dir, e)),
        }
        Ok(path)
    }
    pub fn write(&self, kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(kind, data)?;
        if self.freshen(&id)? {
            return Ok(id);
        }
        let path = self.destination(&id)?;
        self.encode(kind, data, id, &path, None, None)?;
        // A concurrent pack and retirement can consume the new loose name
        // before link returns. Restore it while the caller still owns the bytes.
        if !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            self.encode(kind, data, id, &path, None, None)?;
        }
        Ok(id)
    }
    /// Materialize a packed object before retiring its pack. Normal writes
    /// only freshen an existing pack, which would not leave a loose copy.
    /// Returns pre-link metadata only if this call published the copy.
    pub fn write_loose_copy(
        &self,
        id: Id<H>,
        kind: ObjectKind,
        data: &[u8],
        mtime: Option<u32>,
    ) -> Result<Option<fs::Metadata>> {
        struct Compare<'a>(&'a [u8]);
        impl Write for Compare<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0 = self.0.strip_prefix(bytes).ok_or_else(|| io::Error::other("different loose object"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        if hash_object::<H>(kind, data)? != id {
            return Err(Error::corrupt("object ID mismatch"));
        }
        let path = self.destination(&id)?;
        let mut published = None;
        let dir = path.parent().ok_or_else(|| Error::invalid("missing object directory"))?;
        let leaf = path.file_name().ok_or_else(|| Error::invalid("missing object name"))?;
        let read = || fanout_dir(dir).and_then(|parent| loose_file(&parent, leaf));
        let file = match read() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.encode(kind, data, id, &path, mtime, Some(&mut published))?;
                read()
            }
            result => result,
        }
        .map_err(|e| Error::io("open loose object", &path, e))?;
        let mut compare = Compare(data);
        let (actual, _) = super::loose::decode(io::BufReader::new(file), &path, &id, Some(&mut compare))?;
        if actual != kind || !compare.0.is_empty() {
            return Err(Error::corrupt("different loose object"));
        }
        Ok(published)
    }

    fn finish(&self, temp: &TempFile, method: FsyncMethod) -> Result<()> {
        if self.options.shared_repository != 0 {
            share_file(temp.file(), temp.path(), self.options.shared_repository)?;
        }
        if self.options.fsync_loose {
            fsync_with(temp.file(), method).map_err(|e| Error::io("sync", temp.path(), e))?;
        }
        Ok(())
    }
    pub fn write_stream(&self, kind: ObjectKind, size: u64, input: impl Read) -> Result<Id<H>> {
        let mut staging = self.transaction();
        let id = staging.write_stream(kind, size, input, None)?;
        staging.commit()?;
        Ok(id)
    }
}
impl<H: HashKind> Transaction<'_, H> {
    /// Stage a blob without buffering its body or publishing before commit.
    pub fn write_blob_stream(&mut self, size: u64, input: impl Read) -> Result<Id<H>> {
        self.write_stream(ObjectKind::Blob, size, input, None)
    }

    pub(crate) fn write_stream(
        &mut self,
        kind: ObjectKind,
        size: u64,
        mut input: impl Read,
        expected: Option<Id<H>>,
    ) -> Result<Id<H>> {
        let mut temp = TempFile::new(self.private_dir()?, FileMode::ReadOnly)?;
        let mut z = Deflate::new(self.store.options.compression.unwrap_or(1), true, 15);
        let mut out = crate::DraftWriter::new(&mut temp);
        compress(&mut z, kind.header(size, &mut [0; 32]), &mut out)?;
        let mut hash = ObjectHasher::<H>::new(kind, size);
        let mut buf = [0; 32768];
        let mut left = size;
        while left != 0 {
            let n = left.min(buf.len() as u64) as usize;
            let chunk = &mut buf[..n];
            input.read_exact(chunk).map_err(|e| Error::io("read object input", out.get_ref().path(), e))?;
            hash.update(chunk);
            compress(&mut z, chunk, &mut out)?;
            left -= n as u64;
        }
        compress(&mut z, &[], &mut out)?;
        out.flush().map_err(|e| Error::io("write object", out.get_ref().path(), e))?;
        drop(out);
        let id = hash.finish()?;
        if expected.is_some_and(|expected| expected != id) {
            return Err(Error::corrupt("object ID mismatch"));
        }
        if self.pending.contains_key(&id) || self.existing(&id, 1)? {
            temp.discard()?;
        } else {
            self.store.finish_pending(&temp)?;
            self.stage(id, temp)?;
        }
        Ok(id)
    }
}
impl<H: HashKind> ObjectStore<H> {
    fn encode(
        &self,
        kind: ObjectKind,
        data: &[u8],
        id: Id<H>,
        path: &Path,
        mtime: Option<u32>,
        publication: Option<&mut Option<fs::Metadata>>,
    ) -> Result<()> {
        let mut staging = self.transaction();
        let temp = staging.compressed(kind, data)?;
        // Preserve packed age only on our private file. Never backdate an
        // existing loose copy or a concurrent publisher.
        if let Some(seconds) = mtime {
            let time = std::time::UNIX_EPOCH
                .checked_add(std::time::Duration::from_secs(u64::from(seconds)))
                .ok_or_else(|| Error::invalid("invalid loose object age"))?;
            temp.file().set_modified(time).map_err(|e| Error::io("set loose object age", temp.path(), e))?;
        }
        self.finish(&temp, self.options.fsync_method)?;
        let identity = publication
            .is_some()
            .then(|| temp.file().metadata())
            .transpose()
            .map_err(|e| Error::io("stat", temp.path(), e))?;
        let source = staging.stage(id, temp)?;
        if self.publish_pending(&id, source, path, publication.is_none())?
            && let Some(slot) = publication
        {
            *slot = identity;
        }
        staging.retire()
    }
}
