use super::{ObjectStore, PackOptions, RepackReceipt, invalid};
use crate::DraftWriter;
use crate::{
    PackIndex, ReceiveOptions, ReceivedPack,
    receive::{build_sidecars, install_index_files},
    write::share_file,
};
use fori_core::{Error, HashKind, Id, Result};
use std::{os::unix::fs::MetadataExt, thread};

impl<H: HashKind> ObjectStore<H> {
    /// Repack a unique set of local objects. Unlike a network receipt the
    /// producer knows the IDs, order and CRCs; no second scan is needed to
    /// build the index. This is not a proof for retiring any source pack.
    pub fn install_repack(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
    ) -> Result<ReceivedPack<H>> {
        self.install_repack_from(ids, pack, options, &[]).map(RepackReceipt::into_pack)
    }

    /// Prefer previously inspected indexes. This neither adds a source to
    /// the object's search path nor exempts the pinned file from checks.
    pub fn install_repack_from(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
        prior: &[&PackIndex<H>],
    ) -> Result<RepackReceipt<H>> {
        self.install_repack_bounded(ids, pack, options, (prior, None), 0, |_| Ok(None))?.ok_or_else(invalid)
    }

    /// Include verified endpoints not yet visible to a repository reader.
    pub fn install_protection(
        &self,
        ids: &[Id<H>],
        options: &ReceiveOptions,
        source: &crate::Verified<'_, H>,
        selected: &std::collections::BTreeMap<Id<H>, fori_core::ObjectKind>,
    ) -> Result<ReceivedPack<H>> {
        let pack = PackOptions::default();
        let input = super::Input::Received(source, selected);
        self.install_from(ids, &pack, options, input, 0, &mut |_| Ok(None))?
            .map(RepackReceipt::into_pack)
            .ok_or_else(invalid)
    }

    /// Partition an oversized repack before publishing any part. Each receipt
    /// holds a live keep descriptor through retirement, so bound their number.
    /// The installer must still check the actual encoded size of every part.
    pub fn split_repack<'a>(
        &self,
        ids: &'a [Id<H>],
        pack: &PackOptions,
        prior: &[&PackIndex<H>],
        limit: u64,
    ) -> Result<Vec<&'a [Id<H>]>> {
        if ids.len() < 2 || limit == 0 {
            return Err(invalid());
        }
        let (left, right) = ids.split_at(ids.len() / 2);
        self.bounded_parts(vec![right, left], pack, Some(super::Input::Indexed(prior, None)), limit)
    }

    /// Plan the filtered complement before installing a split primary. A
    /// named external output uses write_pack, not the indexed reuse path.
    /// An empty complement still produces one zero-row pack.
    pub fn filtered_parts<'a>(
        &self,
        ids: &'a [Id<H>],
        pack: &PackOptions,
        prior: Option<&[&PackIndex<H>]>,
        limit: u64,
    ) -> Result<Vec<&'a [Id<H>]>> {
        let input = prior.map(|indexes| super::Input::Indexed(indexes, None));
        self.bounded_parts(vec![ids], pack, input, limit)
    }

    /// Measure with the same indexed sources and optional recent leaves as the installer.
    pub fn indexed_parts<'a>(
        &self,
        ids: &'a [Id<H>],
        pack: &PackOptions,
        sources: (&[&PackIndex<H>], Option<&super::RepackBlobs<H>>),
        limit: u64,
    ) -> Result<Vec<&'a [Id<H>]>> {
        let input = super::Input::Indexed(sources.0, sources.1);
        self.bounded_parts(vec![ids], pack, Some(input), limit)
    }

    fn bounded_parts<'a>(
        &self,
        mut pending: Vec<&'a [Id<H>]>,
        pack: &PackOptions,
        input: Option<super::Input<'_, H>>,
        limit: u64,
    ) -> Result<Vec<&'a [Id<H>]>> {
        const MAX_PARTS: usize = 16;
        let mut parts = Vec::new();
        while let Some(batch) = pending.pop() {
            // Re-encode independently: a delta may lose its base at a cut.
            if limit != 0 && batch.len() > 1 {
                let result = self.pack_ids(batch, &[], &Default::default(), pack, &mut std::io::sink(), input)?;
                if result.bytes > limit {
                    if parts.len() + pending.len() + 2 > MAX_PARTS {
                        return Err(Error::unsupported("too many pinned repack outputs"));
                    }
                    let (left, right) = batch.split_at(batch.len() / 2);
                    pending.extend([right, left]);
                    continue;
                }
            }
            parts.push(batch);
        }
        Ok(parts)
    }

    /// Return None before publication when the encoded pack needs splitting.
    /// Like Git, allow a single indivisible object to exceed the limit.
    pub fn install_repack_bounded(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
        sources: (&[&PackIndex<H>], Option<&super::RepackBlobs<H>>),
        limit: u64,
        ages: impl FnOnce(Id<H>) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<RepackReceipt<H>>> {
        let mut ages = Some(ages);
        self.install_from(ids, pack, options, super::Input::Indexed(sources.0, sources.1), limit, &mut |id| {
            ages.take().ok_or_else(invalid)?(id)
        })
    }

    fn install_from(
        &self,
        ids: &[Id<H>],
        pack: &PackOptions,
        options: &ReceiveOptions,
        sources: super::Input<'_, H>,
        limit: u64,
        ages: &mut dyn FnMut(Id<H>) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<RepackReceipt<H>>> {
        if pack.thin
            || options.explicit_keep
            || options.pack_path.is_some()
            || options.output.is_some()
            || options.promisor.as_ref().is_some_and(|marker| !marker.is_empty() || options.keep.is_none())
            || options.strict
            || options.fsck_objects
            || options.fix_thin
            || options.pipe
            || options.compression.is_some()
            || options.workers.is_some()
        {
            return Err(Error::invalid("invalid repack installation options"));
        }
        let count = u32::try_from(ids.len()).map_err(|_| invalid())?;
        let mode = self.options.shared_repository;
        let mut publication = options.clone();
        // Do not reclassify a peer's pack. Even an identical ordinary output
        // must not rely on a promisor copy that a later filter could discard.
        let conflicts: &[&str] = if options.promisor.is_some() {
            &["pack", "idx", "rev", "keep", "promisor", "mtimes", "bitmap"]
        } else {
            &["promisor"]
        };
        let mut alternate;
        let mut encoding = pack;
        let mut first = None;
        // A level may reproduce the donor, or a previous interrupted attempt.
        let mut levels = [9, 1, 0].into_iter();
        let (temp, checksum, rows, path, before) = loop {
            let mut temp = self.pack_temp()?;
            let result = self.pack_ids(
                ids,
                &[],
                &Default::default(),
                encoding,
                &mut DraftWriter::with_capacity(65536, &mut temp),
                Some(sources),
            )?;
            let stats = &result.stats;
            for (key, count) in [
                ("written", stats.objects as u64),
                ("written/delta", stats.deltas as u64),
                ("reused", stats.reused as u64),
                ("reused/delta", stats.reused_deltas as u64),
                ("range_bytes", stats.range_bytes),
            ] {
                fori_core::trace::number("fori-repack-copy", key, count);
            }
            let rows = result.rows.filter(|rows| rows.len() == ids.len()).ok_or_else(invalid)?;
            let before = temp.file().metadata().map_err(|e| Error::io("stat", temp.path(), e))?;
            if limit != 0 && count > 1 && before.len() > limit {
                crate::discard_pack_draft(temp)?;
                return Ok(None);
            }
            let path = self.root.join("pack").join(format!("pack-{}.pack", result.checksum));
            if !occupied(&path, conflicts)? {
                break (temp, result.checksum, rows, path, before);
            }
            crate::discard_pack_draft(temp)?;
            if !encoding.version_three {
                first = Some(result.checksum);
                alternate = PackOptions { version_three: true, ..pack.clone() };
                encoding = &alternate;
                continue;
            }
            // Verify both ordinary destinations before recompressing. Later
            // attempts skip occupied names without relying on their contents.
            let conflict = || Error::invalid("promisor pack destination already exists");
            let compression = levels.next().ok_or_else(conflict)?;
            if pack.version_three
                || count == 0
                || options.promisor.is_none()
                || !matches!(sources, super::Input::Received(..))
            {
                return Err(conflict());
            }
            if let Some(sum) = first.take()
                && (!self.ordinary_peer(sum)? || !self.ordinary_peer(result.checksum)?)
            {
                return Err(conflict());
            }
            alternate = PackOptions {
                version_three: true,
                compression,
                reuse_objects: false,
                reuse_deltas: false,
                ..pack.clone()
            };
            encoding = &alternate;
        };
        let _phase = fori_core::trace::region("fori-repack", "index-install");
        let stat = |e| Error::io("stat", temp.path(), e);
        if options.promisor.is_some() {
            publication.pack_path = Some(path);
            publication.adopt_identical = false;
        }
        // Hold the producer inode through link and temporary-name removal. A
        // canonical file adopted instead cannot share this live inode number.
        let (pinned, _) = fori_core::open_regular(temp.path()).map_err(stat)?;
        let ages = ages(checksum)?;
        let build = || {
            let _build = fori_core::trace::region("fori-repack", "index-build");
            let fingerprint = RepackReceipt::fingerprint(&rows);
            Ok((fingerprint, build_sidecars(rows, checksum, temp.path(), options, ages)?))
        };
        let sync_draft =
            options.fsync_pack && before.len() >= 8 << 20 && pack.threads != 1 && fori_core::threads(2) > 1;
        let (fingerprint, files) = if sync_draft {
            share_file(temp.file(), temp.path(), mode)?;
            sync_and_build(
                || {
                    fori_core::fsync_with(temp.file(), options.fsync_method)
                        .map_err(|e| Error::io("sync", temp.path(), e))
                },
                build,
            )?
        } else {
            build()?
        };
        let installed = install_index_files(
            Some((temp, sync_draft)),
            count,
            checksum,
            &self.root.join("pack"),
            &publication,
            mode,
            |_, _| Ok(files),
        )?;
        let after = pinned.metadata().map_err(|e| Error::io("stat", self.root.join("pack"), e))?;
        let published = (before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && after.nlink() == 1)
            .then(|| after.into());
        Ok(Some(RepackReceipt::new(installed, fingerprint, published)))
    }

    fn ordinary_peer(&self, sum: Id<H>) -> Result<bool> {
        let path = self.root.join("pack").join(format!("pack-{sum}.pack"));
        let idx = path.with_extension("idx");
        let stamp = |p: &std::path::Path| {
            fori_core::open_regular(p)
                .map(|(_, meta)| crate::index::PackStamp::from(meta))
                .map_err(|e| Error::io("open", p, e))
        };
        if occupied(&path, &["promisor"])? {
            return Ok(false);
        }
        let before = stamp(&idx)?;
        let Some(index) = PackIndex::<H>::open(path.clone(), &idx)? else { return Ok(false) };
        let (file, meta) = fori_core::open_regular(&path).map_err(|e| Error::io("open", &path, e))?;
        index.verify_file(&file)?;
        Ok(index.checksum() == sum
            && stamp(&path)? == meta.into()
            && stamp(&idx)? == before
            && !occupied(&path, &["promisor"])?)
    }
}

fn occupied(path: &std::path::Path, suffixes: &[&str]) -> Result<bool> {
    for suffix in suffixes {
        let sidecar = path.with_extension(suffix);
        match std::fs::symlink_metadata(&sidecar) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("stat", &sidecar, e)),
            Ok(_) => return Ok(true),
        }
    }
    Ok(false)
}

fn sync_and_build<T>(sync: impl FnOnce() -> Result<()> + Send, build: impl FnOnce() -> Result<T>) -> Result<T> {
    thread::scope(|scope| {
        let worker =
            thread::Builder::new().spawn_scoped(scope, sync).map_err(|e| Error::io("start sync", "pack", e))?;
        let files = build();
        let synced = worker.join().map_err(|_| Error::invalid("pack sync worker failed")).and_then(|result| result);
        match (synced, files) {
            (Ok(()), result) => result,
            (Err(sync), Ok(_)) => Err(sync),
            (Err(sync), Err(index)) => Err(Error::invalid(format!("{sync}; {index}"))),
        }
    })
}

#[test]
fn joined_private_failures() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    for fail_sync in [false, true] {
        for fail_index in [false, true] {
            let finished = AtomicBool::new(false);
            let (tx, rx) = std::sync::mpsc::sync_channel(0);
            let done = &finished;
            let result = sync_and_build(
                move || {
                    rx.recv_timeout(std::time::Duration::from_secs(5)).map_err(|_| invalid())?;
                    done.store(true, Ordering::Release);
                    if fail_sync { Err(Error::invalid("sync failed")) } else { Ok(()) }
                },
                || {
                    tx.send(()).map_err(|_| invalid())?;
                    if fail_index { Err(Error::invalid("index failed")) } else { Ok(()) }
                },
            );
            assert!(finished.load(Ordering::Acquire));
            assert_eq!(result.is_err(), fail_sync || fail_index);
            if let Err(err) = result {
                assert_eq!(err.to_string().contains("sync failed"), fail_sync);
                assert_eq!(err.to_string().contains("index failed"), fail_index);
            }
        }
    }
    Ok(())
}
