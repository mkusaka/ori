#[cfg(test)]
mod tests;
mod tiny;
use super::{ObjectStore, loose_path};
use fori_core::{
    Error, FileMode, FsyncMethod, HashKind, Id, ObjectHasher, ObjectKind, Reason, Result, TempFile, fsync_with,
    hash_object,
};
use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_NOW, utimensat};
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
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

fn header(z: &mut Deflate, kind: ObjectKind, size: u64, out: &mut impl Write) -> Result<()> {
    let mut buf = [0; 32];
    let mut cursor = io::Cursor::new(buf.as_mut_slice());
    write!(cursor, "{} {size}\0", kind.name()).map_err(|_| Error::invalid("object header too long"))?;
    let used = cursor.position() as usize;
    compress(z, &buf[..used], out)
}

pub(super) fn shared(path: &Path, setting: i32) -> Result<()> {
    if setting == 0 {
        return Ok(());
    }
    let meta = fs::metadata(path).map_err(|e| Error::io("stat", path, e))?;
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
        fs::set_permissions(path, Permissions::from_mode(bits)).map_err(|e| Error::io("chmod", path, e))?;
    }
    Ok(())
}

fn touch(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() != 0) {
        return false;
    }
    let now = Timespec { tv_sec: 0, tv_nsec: UTIME_NOW };
    let times = Timestamps { last_access: now, last_modification: now };
    utimensat(CWD, path, &times, AtFlags::empty()).is_ok()
}

#[derive(Default)]
enum PackUse<H: HashKind> {
    #[default]
    Unseen,
    Skip,
    Fresh(Vec<Id<H>>),
}

/// Writes in a private namespace until all clean filters have succeeded.
pub struct Transaction<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    dir: Option<PathBuf>,
    pending: std::collections::BTreeMap<Id<H>, PathBuf>,
    catalog: Option<std::sync::Arc<super::pack::Snapshot<H>>>,
    touched: Vec<PackUse<H>>,
    fanout: Option<[bool; 256]>,
    compressor: Option<Deflate>,
}
impl<H: HashKind> Drop for Transaction<'_, H> {
    fn drop(&mut self) {
        for path in self.pending.values() {
            let _ = fs::remove_file(path);
        }
        if let Some(dir) = &self.dir {
            let _ = fs::remove_dir(dir);
        }
    }
}
impl<H: HashKind> Transaction<'_, H> {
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
                        self.dir = Some(dir);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(Error::io("create temporary object directory", &self.store.root, e)),
                }
            }
        }
        self.dir.as_deref().ok_or_else(|| {
            Error::io("create temporary object directory", &self.store.root, io::ErrorKind::AlreadyExists.into())
        })
    }
    fn existing(&mut self, id: &Id<H>) -> Result<bool> {
        if self.catalog.is_none() {
            let snapshot = self.store.indexes(false)?;
            let snapshot = if snapshot.changed() { self.store.indexes(true)? } else { snapshot };
            self.touched.resize_with(snapshot.iter().len(), PackUse::default);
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
        if self.fanout.is_none() {
            self.fanout = Some(self.store.fanout()?);
        }
        let first = id.as_bytes().first().ok_or_else(|| Error::invalid("empty object ID"))?;
        Ok(self.fanout.as_ref().is_some_and(|dirs| dirs[usize::from(*first)])
            && self.store.dirs().any(|root| touch(&loose_path(root, id))))
    }
    pub fn write(&mut self, kind: ObjectKind, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object(kind, data)?;
        if self.pending.contains_key(&id) || self.existing(&id)? {
            return Ok(id);
        }
        let path = self.private_dir()?.join(id.hex().as_str());
        let level = self.store.options.compression.unwrap_or(1);
        let mut temp = TempFile::new(
            path.parent().ok_or_else(|| Error::invalid("missing private directory"))?,
            FileMode::ReadOnly,
        )?;
        if level != 1 || !tiny::encode(kind, data, &mut temp)? {
            let z = self.compressor.get_or_insert_with(|| Deflate::new(level, true, 15));
            let result = (|| {
                let mut out = io::BufWriter::new(&mut temp);
                header(z, kind, data.len() as u64, &mut out)?;
                if !data.is_empty() {
                    compress(z, data, &mut out)?;
                }
                compress(z, &[], &mut out)?;
                out.flush().map_err(|e| Error::io("write object", &path, e))
            })();
            z.reset();
            result?;
        }
        let method = match self.store.options.fsync_method {
            FsyncMethod::Batch => FsyncMethod::default(),
            method => method,
        };
        self.store.finish(&temp, method)?;
        temp.persist(&path)?;
        self.pending.insert(id, path);
        Ok(id)
    }
    pub fn commit(self) -> Result<()> {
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
        }
        let mut previous = None;
        for (id, source) in &self.pending {
            let bucket = id.as_bytes().first().copied();
            let dest =
                if previous == bucket { loose_path(&self.store.root, id) } else { self.store.destination(id)? };
            previous = bucket;
            self.store.publish_pending(id, source, &dest)?;
            // A collector can retire the destination while the private link
            // is still live. Reuse the already synced file before releasing it.
            if !dest.try_exists().map_err(|e| Error::io("stat", &dest, e))? {
                self.store.publish_pending(id, source, &dest)?;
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
            catalog: None,
            touched: Vec::new(),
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
        Ok(self.dirs().any(|root| touch(&loose_path(root, id))))
    }
    fn publish_pending(&self, id: &Id<H>, source: &Path, dest: &Path) -> Result<()> {
        let mut result = fs::hard_link(source, dest);
        // Concurrent prune can remove the empty fanout between mkdir and
        // link. Darwin can report EINVAL rather than ENOENT for that race.
        if let Err(err) = &result
            && (err.kind() == io::ErrorKind::NotFound
                || cfg!(target_os = "macos") && err.kind() == io::ErrorKind::InvalidInput)
            && let Some(parent) = dest.parent()
            && fs::symlink_metadata(parent).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && fs::symlink_metadata(source).is_ok_and(|m| m.is_file())
        {
            // Retry once, only with an intact staged object. A simultaneous
            // publisher must still win without being overwritten.
            super::loose::read(source, id, Some(&mut io::sink()))?;
            self.destination(id)?;
            if fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir()) {
                result = fs::hard_link(source, dest);
            }
        }
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                super::loose::read(dest, id, Some(&mut io::sink()))?;
                Ok(())
            }
            Err(e) => Err(Error::io("publish object", dest, e)),
        }
    }

    fn destination(&self, id: &Id<H>) -> Result<PathBuf> {
        let path = loose_path(&self.root, id);
        let dir = path.parent().ok_or_else(|| Error::invalid("missing object directory"))?;
        match fs::create_dir(dir) {
            Ok(()) => shared(dir, self.options.shared_repository)?,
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
        self.encode(kind, data.len() as u64, data, Some((id, path.clone())), None, None)?;
        // A concurrent pack and retirement can consume the new loose name
        // before link returns. Restore it while the caller still owns the bytes.
        if !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            self.write_loose_copy(id, kind, data, None)?;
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
        if !path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
            self.encode(kind, data.len() as u64, data, Some((id, path.clone())), mtime, Some(&mut published))?;
        }
        let mut compare = Compare(data);
        let (actual, _) = super::loose::read(&path, &id, Some(&mut compare))?;
        if actual != kind || !compare.0.is_empty() {
            return Err(Error::corrupt("different loose object"));
        }
        Ok(published)
    }

    pub fn write_stream(&self, kind: ObjectKind, size: u64, input: impl Read) -> Result<Id<H>> {
        self.encode(kind, size, input, None, None, None)
    }
    fn finish(&self, temp: &TempFile, method: FsyncMethod) -> Result<()> {
        shared(temp.path(), self.options.shared_repository)?;
        if self.options.fsync_loose {
            fsync_with(temp.file(), method).map_err(|e| Error::io("sync", temp.path(), e))?;
        }
        Ok(())
    }
    fn encode(
        &self,
        kind: ObjectKind,
        size: u64,
        mut input: impl Read,
        known: Option<(Id<H>, PathBuf)>,
        mtime: Option<u32>,
        publication: Option<&mut Option<fs::Metadata>>,
    ) -> Result<Id<H>> {
        // Until a stream has been hashed its fanout directory is unknown.
        let dir = known.as_ref().and_then(|(_, path)| path.parent()).unwrap_or(&self.root);
        let mut temp = TempFile::new(dir, FileMode::ReadOnly)?;
        let mut z = Deflate::new(self.options.compression.unwrap_or(1), true, 15);
        header(&mut z, kind, size, &mut temp)?;
        let mut hash = known.is_none().then(|| ObjectHasher::<H>::new(kind, size));
        let mut buf = [0; 32768];
        let mut left = size;
        while left != 0 {
            let n = left.min(buf.len() as u64) as usize;
            let chunk = &mut buf[..n];
            input.read_exact(chunk).map_err(|e| Error::io("read object input", temp.path(), e))?;
            if let Some(hash) = hash.as_mut() {
                hash.update(chunk);
            }
            compress(&mut z, chunk, &mut temp)?;
            left -= n as u64;
        }
        compress(&mut z, &[], &mut temp)?;
        let (id, path) = match known {
            Some(pair) => pair,
            None => {
                let id = hash.ok_or_else(|| Error::invalid("missing stream hash"))?.finish()?;
                if self.freshen(&id)? {
                    return Ok(id);
                }
                (id, self.destination(&id)?)
            }
        };
        // Preserve packed age only on our private file. Never backdate an
        // existing loose copy or a concurrent winner of persist_new.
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
        match temp.persist_new(&path) {
            Ok(()) => {
                if let Some(slot) = publication {
                    *slot = identity;
                }
                Ok(id)
            }
            Err(e) if matches!(e.reason(),Reason::Io{source,..} if source.kind()==io::ErrorKind::AlreadyExists) => {
                super::loose::read(&path, &id, Some(&mut io::sink()))?;
                Ok(id)
            }
            Err(e) => Err(e),
        }
    }
}
