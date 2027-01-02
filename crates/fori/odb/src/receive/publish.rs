mod order;
use super::{Batch, ReceiveOptions, ReceivedPack, invalid, io_error};
use crate::{index::PackStamp, write::share_file};
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, Result, TempFile};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub(crate) struct Row<H: HashKind> {
    pub(crate) id: Id<H>,
    pub(crate) offset: u64,
    pub(crate) crc: u32,
    pub(crate) order: usize,
    pub(crate) redundant: bool,
}
fn sidecar<H: HashKind>(path: &Path, mut data: Vec<u8>, checksum: Id<H>) -> Result<TempFile> {
    data.extend_from_slice(checksum.as_bytes());
    let mut hash = H::File::default();
    hash.update(&data);
    data.extend_from_slice(hash.finish().as_bytes());
    let mut file = TempFile::new(path.parent().ok_or_else(invalid)?, FileMode::ReadOnly)?;
    file.write_all(&data).map_err(io_error)?;
    Ok(file)
}
fn indexes<H: HashKind>(mut rows: Vec<Row<H>>, v1: bool, limit: u64) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut fanout = [0u32; 256];
    for row in &rows {
        let bucket = usize::from(*row.id.as_bytes().first().ok_or_else(invalid)?);
        let count = fanout.get_mut(bucket).ok_or_else(invalid)?;
        *count = count.checked_add(1).ok_or_else(invalid)?;
    }
    // lower_bound must pick the base that broke a REF_DELTA cycle.
    rows.sort_unstable_by(|a, b| a.id.cmp(&b.id).then_with(|| a.redundant.cmp(&b.redundant)));
    let v1 = v1 && rows.iter().all(|row| row.offset <= limit);
    let mut index = if v1 { Vec::new() } else { b"\xfftOc\0\0\0\x02".to_vec() };
    let mut total = 0u32;
    for count in fanout {
        total = total.checked_add(count).ok_or_else(invalid)?;
        index.extend_from_slice(&total.to_be_bytes());
    }
    for row in &rows {
        if v1 {
            index.extend_from_slice(&(row.offset as u32).to_be_bytes());
        }
        index.extend_from_slice(row.id.as_bytes());
    }
    if !v1 {
        for row in &rows {
            index.extend_from_slice(&row.crc.to_be_bytes());
        }
    }
    let mut big = Vec::new();
    let mut order = vec![0u32; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        *order.get_mut(row.order).ok_or_else(invalid)? = u32::try_from(i).map_err(|_| invalid())?;
        if v1 {
            continue;
        }
        let offset = if row.offset <= limit {
            row.offset as u32
        } else {
            let n = u32::try_from(big.len()).map_err(|_| invalid())?;
            if n >= 0x8000_0000 {
                return Err(invalid());
            }
            big.push(row.offset);
            n | 0x8000_0000
        };
        index.extend_from_slice(&offset.to_be_bytes());
    }
    for offset in big {
        index.extend_from_slice(&offset.to_be_bytes());
    }
    let mut reverse = b"RIDX\0\0\0\x01".to_vec();
    reverse.extend_from_slice(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes());
    for n in order {
        reverse.extend_from_slice(&n.to_be_bytes());
    }
    Ok((index, reverse))
}

/// Finish an unpublished pack attempt before retrying or publishing other output.
pub fn discard_pack_draft(mut file: TempFile) -> Result<()> {
    close_writer(&mut file)?;
    file.release_private()
}

pub(super) fn close_writer(file: &mut TempFile) -> Result<PackStamp> {
    let (reader, opened) = fori_core::open_regular(file.path()).map_err(io_error)?;
    let stamp = PackStamp::from(opened);
    if stamp != PackStamp::from(file.file().metadata().map_err(io_error)?) {
        return Err(Error::invalid("pack draft changed before close"));
    }
    let writer = std::mem::replace(file.file_mut(), reader);
    fori_core::close(writer).map_err(|e| Error::io("close", file.path(), e))?;
    Ok(stamp)
}

// An earlier link or lock wait can leave a later draft exposed to replacement.
fn checked_draft(file: TempFile, stamp: PackStamp) -> Result<TempFile> {
    if !fs::symlink_metadata(file.path()).is_ok_and(|meta| PackStamp::from(meta) == stamp) {
        file.into_closed_path()?;
        return Err(Error::invalid("pack draft changed before publication"));
    }
    Ok(file)
}
fn compare(file: &fs::File, path: &Path, sync: Option<fori_core::FsyncMethod>) -> Result<PackStamp> {
    let (other, before) = fori_core::open_regular(path).map_err(io_error)?;
    let len = file.metadata().map_err(io_error)?.len();
    let conflict = || Error::invalid(format!("different file already exists: {}", path.display()));
    if before.len() != len {
        return Err(conflict());
    }
    let mut a = vec![0; 32768];
    let mut b = vec![0; 32768];
    let mut pos = 0;
    while pos < len {
        let n = (len - pos).min(a.len() as u64) as usize;
        file.read_exact_at(&mut a[..n], pos).map_err(io_error)?;
        other.read_exact_at(&mut b[..n], pos).map_err(io_error)?;
        if a[..n] != b[..n] {
            return Err(conflict());
        }
        pos += n as u64;
    }
    let stamp = PackStamp::from(before);
    if let Some(method) = sync {
        // The draft's barrier does not cover a different inode with the same bytes.
        fori_core::fsync_with(&other, method).map_err(|e| Error::io("sync adopted pack file", path, e))?;
        check_adopted(path, &stamp)?;
    }
    Ok(stamp)
}
/// A transport may release only a keep it created. A standalone index-pack
/// transfers ownership to its caller instead.
pub struct KeepGuard {
    path: Option<PathBuf>,
    file: fs::File,
    expected: Vec<u8>,
}
impl KeepGuard {
    pub(crate) fn pin(pack: &Path) -> Result<Option<Self>> {
        let path = pack.with_extension("keep");
        match fs::File::create_new(&path) {
            Ok(file) => Ok(Some(Self { path: Some(path), file, expected: Vec::new() })),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(Error::io("pin pack", path, e)),
        }
    }
    pub(crate) fn current(&self) -> bool {
        self.stamp().is_some()
    }
    fn stamp(&self) -> Option<PackStamp> {
        let path = self.path.as_ref()?;
        // A peer can adopt a pin by rewriting it without replacing the inode.
        let before = self.file.metadata().ok()?;
        if before.len() != self.expected.len() as u64 {
            return None;
        }
        let mut bytes = [0; 1024];
        let mut offset = 0;
        for chunk in self.expected.chunks(bytes.len()) {
            let buf = bytes.get_mut(..chunk.len())?;
            self.file.read_exact_at(buf, offset).ok()?;
            if buf != chunk {
                return None;
            }
            offset += chunk.len() as u64;
        }
        let stamp = PackStamp::from(before);
        (stamp == PackStamp::from(fs::symlink_metadata(path).ok()?)).then_some(stamp)
    }
    fn release(&self, mut unlink: impl FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
        let (Some(path), Some(stamp)) = (&self.path, self.stamp()) else { return Ok(()) };
        // Retry once while the original descriptor is live, never across a peer change.
        if let Err(err) = unlink(path)
            && err.kind() != io::ErrorKind::NotFound
            && self.stamp() == Some(stamp)
        {
            unlink(path)?;
        }
        Ok(())
    }
    pub fn persist(mut self) {
        self.path.take();
    }
}
impl Drop for KeepGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path
            && let Err(err) = self.release(|p| fs::remove_file(p))
            && err.kind() != io::ErrorKind::NotFound
        {
            let _ = writeln!(io::stderr(), "warning: unable to remove '{}': {err}", path.display());
        }
    }
}
// A peer can rely on the link before either index appears. Never roll back a
// published pack or sidecar, even after a later link fails.
fn try_link(temp: &TempFile, path: &Path) -> Result<bool> {
    match fs::hard_link(temp.path(), path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) => {
            Ok(false)
        }
        Err(e) => Err(Error::io("link", path, e)),
    }
}

// Only an existing file needs a generation check after waiting for its publisher.
fn link(temp: TempFile, path: &Path, sync: Option<fori_core::FsyncMethod>) -> Result<Option<PackStamp>> {
    let published = try_link(&temp, path)?;
    order::after_replacement(
        temp,
        |temp| if published { Ok(None) } else { compare(temp.file(), path, sync).map(Some) },
        |draft| draft.release_private(),
    )
}

fn check_adopted(path: &Path, stamp: &PackStamp) -> Result<()> {
    if *stamp != PackStamp::from(fs::symlink_metadata(path).map_err(io_error)?) {
        return Err(Error::invalid("pack changed during adoption"));
    }
    Ok(())
}
// Advisory locking only orders cooperating receivers. Filesystems without
// flock still have atomic link publication and the first-publisher rule.
fn coordinate(result: io::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::Unsupported
                || e.raw_os_error() == Some(rustix::io::Errno::NOLCK.raw_os_error()) =>
        {
            Ok(())
        }
        Err(e) => Err(io_error(e)),
    }
}

/// The first publisher holds its lock for a few links. One that is stopped, as
/// by Ctrl-Z, must not hang others for as long as it sleeps.
fn wait_shared(file: &fs::File, limit: std::time::Duration) -> Result<()> {
    let end = std::time::Instant::now() + limit;
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::Error(e)) => return coordinate(Err(e)),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() >= end => {
                return Err(Error::invalid("another process is still publishing the same pack"));
            }
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

#[test]
fn a_stopped_publisher_is_not_waited_for_without_end() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("fori-publisher-{}", std::process::id()));
    let held = fs::File::create(&path)?;
    held.lock()?;
    let other = fs::File::open(&path)?;
    assert!(wait_shared(&other, std::time::Duration::from_millis(20)).is_err());
    held.unlock()?;
    assert!(wait_shared(&other, std::time::Duration::from_millis(20)).is_ok());
    fs::remove_file(path)
}

pub(super) fn install<H: HashKind>(
    temp: Option<TempFile>,
    batch: Batch<H>,
    dir: &Path,
    opts: &ReceiveOptions,
    mode: i32,
) -> Result<ReceivedPack<H>> {
    let mut rows = Vec::with_capacity(batch.items.len());
    for (order, item) in batch.items.into_iter().enumerate() {
        let (id, _) = item.resolved.ok_or_else(invalid)?;
        rows.push(Row { id, order, offset: item.offset, crc: item.crc, redundant: item.redundant });
    }
    let mut installed = install_rows(temp, rows, batch.checksum, dir, opts, mode)?;
    installed.tail = batch.tail;
    Ok(installed)
}

pub(crate) fn install_rows<H: HashKind>(
    temp: Option<TempFile>,
    rows: Vec<Row<H>>,
    checksum: Id<H>,
    dir: &Path,
    opts: &ReceiveOptions,
    mode: i32,
) -> Result<ReceivedPack<H>> {
    let count = u32::try_from(rows.len()).map_err(|_| invalid())?;
    install_index_files(temp.map(|file| (file, false)), count, checksum, dir, opts, mode, |idx, _| {
        build_sidecars(rows, checksum, idx, opts, None)
    })
}

pub(crate) fn build_sidecars<H: HashKind>(
    rows: Vec<Row<H>>,
    checksum: Id<H>,
    sibling: &Path,
    opts: &ReceiveOptions,
    ages: Option<Vec<u8>>,
) -> Result<(TempFile, Option<TempFile>, Option<TempFile>)> {
    let (index, reverse) = indexes(rows, opts.index_v1, opts.inline_limit())?;
    let reverse = if opts.no_reverse_index { None } else { Some(sidecar(sibling, reverse, checksum)?) };
    let index = sidecar(sibling, index, checksum)?;
    let mtimes = ages.map(|data| sidecar(sibling, data, checksum)).transpose()?;
    Ok((index, reverse, mtimes))
}

/// Both in-memory and spilled indexes enter the same publication protocol.
pub(crate) fn install_index_files<H: HashKind>(
    temp: Option<(TempFile, bool)>,
    count: u32,
    checksum: Id<H>,
    dir: &Path,
    opts: &ReceiveOptions,
    mode: i32,
    build: impl FnOnce(&Path, &Path) -> Result<(TempFile, Option<TempFile>, Option<TempFile>)>,
) -> Result<ReceivedPack<H>> {
    let pack = opts.pack_path.clone().unwrap_or_else(|| dir.join(format!("pack-{checksum}.pack")));
    let idx = opts.output.clone().unwrap_or_else(|| pack.with_extension("idx"));
    let rev = idx.with_extension("rev");
    if idx == pack
        || (!opts.no_reverse_index && (rev == idx || rev == pack))
        || (opts.keep.is_some() && pack.with_extension("keep") == idx)
    {
        return Err(Error::invalid("conflicting pack output paths"));
    }
    let mut files = Vec::new();
    let installing = temp.is_some();
    let exclusive = installing && opts.pack_path.is_some() && !opts.adopt_identical;
    let marked_repack = exclusive && opts.promisor.is_some();
    if exclusive && pack.try_exists().map_err(io_error)? {
        return Err(Error::invalid("pack already exists"));
    }
    let mut pack_synced = false;
    if let Some((temp, synced)) = temp {
        pack_synced = synced;
        files.push((temp, pack.clone()));
    }
    let (index, reverse, mtimes) = build(&idx, &rev)?;
    let cruft =
        order::sidecars(&mut files, mtimes, || pack.with_extension("mtimes"), reverse, rev, index, || idx.clone());
    // Separate private index construction from the sync and publication boundary.
    let _publication = fori_core::trace::region("fori-odb", "index-publish");
    let pack_sync = opts.fsync_pack.then_some(opts.fsync_method);
    let metadata_sync = opts.fsync_index.then_some(opts.fsync_method);
    let mut stamps = Vec::with_capacity(files.len());
    for (i, (file, _)) in files.iter_mut().enumerate() {
        share_file(file.file(), file.path(), mode)?;
        let sync = if installing && i == 0 { pack_sync.filter(|_| !pack_synced) } else { metadata_sync };
        if let Some(method) = sync {
            fori_core::fsync_with(file.file(), method).map_err(|e| Error::io("sync", file.path(), e))?;
        }
        stamps.push(close_writer(file)?);
    }
    for (file, path) in &files {
        if let Ok(meta) = fs::symlink_metadata(path)
            && !meta.is_file()
        {
            return Err(Error::invalid("pack destination is not a regular file"));
        }
        if installing && path.try_exists().map_err(io_error)? {
            compare(file.file(), path, None)?;
        }
    }
    let marker_mode = if opts.private_markers { 0 } else { mode };
    let marker = if let Some(contents) = &opts.promisor {
        let path = pack.with_extension("promisor");
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() => return Err(Error::invalid("invalid promisor marker")),
            Ok(_) => None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut file = TempFile::new(dir, FileMode::Private)?;
                file.write_all(contents).map_err(io_error)?;
                share_file(file.file(), file.path(), marker_mode)?;
                if opts.fsync_index {
                    fori_core::fsync_with(file.file(), opts.fsync_method).map_err(io_error)?;
                }
                let stamp = close_writer(&mut file)?;
                Some((file, path, stamp))
            }
            Err(e) => return Err(Error::io("stat", &path, e)),
        }
    } else {
        None
    };
    let pending_keep = if let Some(message) = &opts.keep
        && (installing || opts.explicit_keep)
    {
        let mut keep = TempFile::new(pack.parent().ok_or_else(invalid)?, FileMode::Private)?;
        if !message.is_empty() {
            keep.write_all(message).map_err(io_error)?;
            keep.write_all(b"\n").map_err(io_error)?;
        }
        share_file(keep.file(), keep.path(), marker_mode)?;
        let stamp = close_writer(&mut keep)?;
        let path = pack.with_extension("keep");
        if let Ok(meta) = fs::symlink_metadata(&path)
            && !meta.is_file()
        {
            return Err(Error::invalid("invalid keep marker"));
        }
        Some((keep, path, message, stamp))
    } else {
        None
    };
    // Never temporarily change an existing pack's eligibility during a concurrent
    // repack: the parent may already have scheduled it for deletion while
    // its pack-objects child would skip a newly kept pack. Only the first
    // publisher may install a keep, before the index makes the pack visible.
    let adoption_sync = |sync: Option<_>| sync.filter(|_| opts.fsync_adopted);
    let mut files = files.into_iter().zip(stamps);
    let mut guard = None;
    let mut publishing = None;
    let mut published = false;
    let mut adopted = None;
    if installing {
        let ((file, path), stamp) = files.next().ok_or_else(invalid)?;
        // Synchronize the gap between the pack link and its marker links
        // with another receiver of the same pack. Lock the private inode
        // before anyone can open it by its final name.
        if pending_keep.is_some() || opts.promisor.is_some() {
            let fd = file.file().try_clone().map_err(io_error)?;
            coordinate(fd.lock())?;
            publishing = Some(fd);
        }
        adopted = link(checked_draft(file, stamp)?, &path, adoption_sync(pack_sync))?;
        published = adopted.is_none();
        if !published && exclusive {
            return Err(Error::invalid("pack already exists"));
        }
    }
    if order::wait(published, || idx.try_exists().map_err(io_error))? {
        // A concurrent first publisher must finish its keep decision
        // before this receiver can expose the pack through its index.
        // An explicit input may be a symlink; an adopted destination may not.
        let (fd, _) =
            if installing { fori_core::open_regular(&pack) } else { crate::open_pack_file(&pack) }.map_err(io_error)?;
        wait_shared(&fd, std::time::Duration::from_secs(10))?;
    }
    if marked_repack && (!published || marker.is_none() || idx.try_exists().map_err(io_error)?) {
        return Err(Error::invalid("promisor pack changed during publication"));
    }
    // A user's explicit index-pack --keep is a persistent request, not
    // a temporary guard for a transport or maintenance operation.
    if let Some((keep, path, message, stamp)) = pending_keep {
        let publish = order::keep(
            opts.explicit_keep,
            published,
            || idx.try_exists().map_err(io_error),
            || pack.with_extension("idx").try_exists().map_err(io_error),
        )?;
        let keep = checked_draft(keep, stamp)?;
        if publish {
            let file = keep.file().try_clone().map_err(io_error)?;
            if try_link(&keep, &path)? {
                let mut expected = message.clone();
                if !expected.is_empty() {
                    expected.push(b'\n');
                }
                guard = Some(KeepGuard { path: Some(path), file, expected });
            }
        }
        keep.release_private()?;
    }
    // A concurrent receiver waiting on the pack must not expose its index
    // before the cruft ages have been linked.
    if cruft {
        let ((file, path), stamp) = files.next().ok_or_else(invalid)?;
        link(checked_draft(file, stamp)?, &path, adoption_sync(metadata_sync))?;
    }
    let mut promisor = None;
    if let Some((file, path, stamp)) = marker {
        let file = checked_draft(file, stamp)?;
        // Another fetch can adopt this promise as soon as the link is visible.
        // Preserve an existing marker even when the requested tips differ.
        let created = try_link(&file, &path)?;
        if marked_repack && (!created || !guard.as_ref().is_some_and(KeepGuard::current)) {
            return Err(Error::invalid("promisor protection changed during publication"));
        }
        // Removing the private link changes ctime. Stamp the pinned inode afterwards.
        let pinned = created.then(|| file.file().try_clone()).transpose().map_err(io_error)?;
        file.release_private()?;
        if let Some(pinned) = pinned {
            let stamp = PackStamp::from(pinned.metadata().map_err(io_error)?);
            check_adopted(&path, &stamp)?;
            promisor = Some(stamp);
        }
    }
    if opts.promisor.is_some() && promisor.is_none() {
        let meta = fs::symlink_metadata(pack.with_extension("promisor")).map_err(io_error)?;
        if !meta.is_file() {
            return Err(Error::invalid("invalid adopted promisor marker"));
        }
        promisor = Some(meta.into());
    }
    // An adopting receiver must not expose the index before the promise.
    drop(publishing);
    for ((file, path), stamp) in files {
        if let Some(stamp) = &promisor {
            check_adopted(&pack.with_extension("promisor"), stamp)?;
            if marked_repack && !guard.as_ref().is_some_and(KeepGuard::current) {
                return Err(Error::invalid("promisor protection changed before indexing"));
            }
        }
        if opts.adopt_identical
            && let Some(stamp) = &adopted
        {
            check_adopted(&pack, stamp)?;
        }
        let file = checked_draft(file, stamp)?;
        if !installing && path.try_exists().map_err(io_error)? {
            file.persist(&path)?;
        } else {
            link(file, &path, adoption_sync(metadata_sync))?;
        }
    }
    // Only an exclusive replacement may certify protection for retirement.
    if !marked_repack {
        promisor = None;
    }
    Ok(ReceivedPack { checksum, count, kept: guard.is_some(), guard, tail: Vec::new(), promisor })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;

    #[test]
    fn failed_keep_unlink_rechecks_ownership() -> Result<()> {
        let dir = std::env::temp_dir();
        for replaced in [false, true] {
            let temp = TempFile::new(&dir, FileMode::Private)?;
            let guard = KeepGuard::pin(temp.path())?.ok_or_else(invalid)?;
            let mut attempts = 0;
            let result = guard.release(|path| {
                attempts += 1;
                if replaced {
                    fs::remove_file(path)?;
                    fs::hard_link(temp.path(), path)?;
                }
                Err(io::ErrorKind::PermissionDenied.into())
            });
            assert_eq!(attempts, if replaced { 1 } else { 2 });
            assert_eq!(result.is_ok(), replaced);
            drop(guard);
            let path = temp.path().with_extension("keep");
            assert_eq!(path.exists(), replaced);
            if replaced {
                fs::remove_file(path).map_err(io_error)?;
            }
        }
        Ok(())
    }

    #[test]
    fn adoption_requires_identical_bytes_and_stable_path() -> Result<()> {
        let dir = std::env::temp_dir();
        let make = |bytes: &[u8]| -> Result<TempFile> {
            let mut file = TempFile::new(&dir, FileMode::Private)?;
            file.write_all(bytes).map_err(io_error)?;
            Ok(file)
        };
        let existing = make(b"pack")?;
        let path = existing.path();
        assert!(link(make(b"peer")?, path, None).is_err());
        let stamp = link(make(b"pack")?, path, Some(fori_core::FsyncMethod::default()))?.ok_or_else(invalid)?;
        check_adopted(path, &stamp)?;
        make(b"pack")?.persist(path)?;
        assert!(check_adopted(path, &stamp).is_err());
        Ok(())
    }

    #[test]
    fn peer_adopts_pack_after_custom_index_failure() -> Result<()> {
        let dir = std::env::temp_dir();
        let mut temp = TempFile::new(&dir, FileMode::ReadOnly)?;
        let pack = temp.path().with_extension("pack");
        let idx = pack.with_extension("idx");
        let mut hash = <Sha1 as HashKind>::File::default();
        let header = b"PACK\x00\x00\x00\x02\x00\x00\x00\x00";
        hash.update(header);
        let checksum = hash.finish();
        temp.write_all(header).map_err(io_error)?;
        temp.write_all(checksum.as_bytes()).map_err(io_error)?;
        assert!(link(temp, &pack, None)?.is_none());
        let other = TempFile::new(&dir, FileMode::ReadOnly)?;
        assert!(link(other, &dir, None).is_err());
        assert!(pack.is_file());
        // Model the other process publishing the canonical index after our pack link.
        let mut empty = b"\xfftOc\0\0\0\x02".to_vec();
        empty.resize(1032, 0);
        sidecar(&idx, empty, checksum)?.persist_new(&idx)?;
        assert!(pack.is_file() && idx.is_file());
        fs::remove_file(idx).map_err(io_error)?;
        fs::remove_file(pack).map_err(io_error)?;
        Ok(())
    }
}
