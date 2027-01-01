//! A cruft pack records one age per index position, not per pack offset.
use crate::prune_packed::{Pack, Stamp};
use crate::{count_objects, prune};
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, Result, TempFile};
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

mod selection;

fn invalid() -> Error {
    Error::corrupt("invalid pack mtimes")
}
fn header<H: HashKind>() -> [u8; 12] {
    let mut bytes = *b"MTME\0\0\0\x01\0\0\0\x01";
    if H::LEN == 32
        && let Some(last) = bytes.last_mut()
    {
        *last = 2;
    }
    bytes
}
fn checksum<H: HashKind>(data: &[u8]) -> Id<H> {
    let mut hash = H::File::default();
    hash.update(data);
    hash.finish()
}
fn seconds(value: i64) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::invalid("mtime outside cruft format"))
}

#[derive(Default)]
pub(crate) struct Ages<H: HashKind> {
    times: HashMap<Id<H>, u32>,
    pub(super) blobs: Option<fori_odb::RepackBlobs<H>>,
}
impl<H: HashKind> Ages<H> {
    pub(super) fn record(&mut self, id: Id<H>, time: u32) {
        self.times.entry(id).and_modify(|age| *age = (*age).max(time)).or_insert(time);
    }
    pub(crate) fn packed(&mut self, pack: &Pack<H>, stamp: Option<Stamp>, live: &HashSet<Id<H>>) -> Result<()> {
        // Ordinary GC usually has no cruft. Keep the age map proportional
        // to the unreachable population, not the size of the repository.
        Self::visit(pack, stamp, |pos, time| {
            let id = pack.catalog.id(pos)?;
            if !live.contains(&id) {
                self.record(id, time);
            }
            Ok(())
        })
    }
    pub(super) fn check(pack: &Pack<H>, stamp: Stamp) -> Result<()> {
        Self::visit(pack, Some(stamp), |_, _| Ok(()))
    }
    fn visit(pack: &Pack<H>, stamp: Option<Stamp>, mut record: impl FnMut(usize, u32) -> Result<()>) -> Result<()> {
        let count = pack.catalog.count();
        if let Some(stamp) = stamp {
            let path = pack.path.with_extension("mtimes");
            let size = count.checked_mul(4).and_then(|n| n.checked_add(12 + 2 * H::LEN)).ok_or_else(invalid)?;
            if stamp.len != size as u64 {
                return Err(invalid());
            }
            let data = fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
            if !stamp.matches(&path) || data.len() != size {
                return Err(invalid());
            }
            let (body, trailer) = data.split_at(size - H::LEN);
            let body = body
                .strip_prefix(&header::<H>())
                .and_then(|b| b.strip_suffix(pack.catalog.checksum().as_bytes()))
                .ok_or_else(invalid)?;
            if checksum::<H>(data.get(..size - H::LEN).ok_or_else(invalid)?).as_bytes() != trailer {
                return Err(invalid());
            }
            for (pos, time) in body.as_chunks::<4>().0.iter().enumerate() {
                record(pos, u32::from_be_bytes(*time))?;
            }
        } else {
            let time = seconds(pack.seconds())?;
            for pos in 0..count {
                record(pos, time)?;
            }
        }
        Ok(())
    }
    pub(crate) fn ids(&self) -> impl Iterator<Item = &Id<H>> {
        self.times.keys()
    }
    pub(crate) fn loose(&mut self, root: &Path, live: &HashSet<Id<H>>, skipped: &HashSet<Id<H>>) -> Result<()> {
        count_objects::loose_files::<H>(root, |path, id| {
            if let Some(id) = id
                && !live.contains(&id)
                && !skipped.contains(&id)
                && let Some(stamp) = Stamp::get(path)?
            {
                let time = seconds(stamp.seconds())?;
                self.record(id, time);
            }
            Ok(())
        })
    }
    pub(super) fn remember_loose(&mut self, store: &ObjectStore<H>, expiry: u64) -> Result<()> {
        let recent = self.times.iter().filter_map(|(&id, &age)| selection::root(id, age, expiry, false, || false));
        self.blobs = Some(store.repack_blobs(recent)?);
        Ok(())
    }
    pub(super) fn collect(
        &mut self,
        store: &ObjectStore<H>,
        live: &mut HashSet<Id<H>>,
        skipped: &HashSet<Id<H>>,
        expiry: u64,
        recent: Vec<Id<H>>,
    ) -> Result<Cruft<H>> {
        self.collect_inner(store, live, skipped, expiry, None, recent)
    }

    pub(crate) fn for_pack(
        &mut self,
        store: &ObjectStore<H>,
        fresh: &mut HashSet<Id<H>>,
        expiry: u64,
        tips: &HashSet<Id<H>>,
    ) -> Result<Cruft<H>> {
        self.collect_inner(store, fresh, &HashSet::new(), expiry, Some(tips), Vec::new())
    }

    fn collect_inner(
        &mut self,
        store: &ObjectStore<H>,
        live: &mut HashSet<Id<H>>,
        skipped: &HashSet<Id<H>>,
        expiry: u64,
        standalone: Option<&HashSet<Id<H>>>,
        mut recent: Vec<Id<H>>,
    ) -> Result<Cruft<H>> {
        self.times.retain(|id, _| !live.contains(id) && !skipped.contains(id));
        // Age is a root-selection criterion, not a filter on the closure.
        // A recent tree may still need a much older packed or loose blob.
        if expiry != 0 {
            // Verified blob leaves have no edges. Do not also queue them for traversal.
            if let Some(blobs) = &self.blobs {
                live.extend(blobs.ids());
            }
            recent.extend(self.times.iter().filter_map(|(&id, &age)| {
                selection::root(id, age, expiry, live.contains(&id), || {
                    standalone.is_some_and(|tips| tips.contains(&id))
                })
            }));
            if standalone.is_some() {
                let rescued = crate::pack_objects::cruft_closure(store, &recent, live)?;
                // pack-objects records the cutoff for older links, even in unlisted packs.
                for id in rescued {
                    self.record(id, u32::try_from(expiry).map_err(|_| invalid())?);
                }
            } else if !recent.is_empty() {
                prune::mark_recent(store, recent, live)?;
            }
        }
        if u32::try_from(self.times.len()).is_err() {
            return Err(Error::unsupported("too many objects for a cruft pack"));
        }
        let mut ids = self.times.keys().filter(|id| expiry == 0 || live.contains(*id)).copied().collect::<Vec<_>>();
        ids.sort_unstable();
        let mut data = header::<H>().to_vec();
        for id in &ids {
            // A hook or a recent ancestor can rescue a row older than the cutoff.
            let age = u64::from(*self.times.get(id).ok_or_else(invalid)?).max(expiry);
            data.extend_from_slice(&u32::try_from(age).map_err(|_| invalid())?.to_be_bytes());
        }
        Ok(Cruft { ids, data })
    }
    pub(crate) fn age(&self, id: &Id<H>) -> Option<u32> {
        self.times.get(id).copied()
    }
}

#[test]
fn split_output_ages_follow_index_rows() -> Result<()> {
    use fori_core::Sha1;
    let mut data = header::<Sha1>().to_vec();
    for age in [10u32, 30, 20] {
        data.extend_from_slice(&age.to_be_bytes());
    }
    let table = Cruft::<Sha1> { ids: Vec::new(), data };
    assert_eq!(&table.part(0, 1)?.data[12..], &10u32.to_be_bytes());
    assert_eq!(&table.part(1, 2)?.data[12..], &[0, 0, 0, 30, 0, 0, 0, 20]);
    assert!(table.part(2, 2).is_err());
    Ok(())
}

pub(crate) struct Cruft<H: HashKind> {
    pub(crate) ids: Vec<Id<H>>,
    data: Vec<u8>,
}
impl<H: HashKind> Cruft<H> {
    // Split in index order, before either half has a checksum or trailer.
    pub(super) fn split(&mut self) -> Result<Self> {
        let mid = self.ids.len() / 2;
        if mid == 0 || self.data.len() != 12 + 4 * self.ids.len() {
            return Err(invalid());
        }
        let ids = self.ids.split_off(mid);
        let mut data = header::<H>().to_vec();
        data.extend_from_slice(self.data.get(12 + 4 * mid..).ok_or_else(invalid)?);
        self.data.truncate(12 + 4 * mid);
        Ok(Self { ids, data })
    }

    pub(super) fn changed(&self, path: &Path, stamp: Stamp) -> Result<bool> {
        let bytes = fs::read(path).map_err(|e| Error::io("read", path, e))?;
        if !stamp.matches(path) {
            return Err(Error::invalid("cruft ages changed during repack"));
        }
        // The validated source has the same pack checksum, so rows are in the same index order.
        Ok(!bytes.starts_with(&self.data))
    }

    // Named outputs consume consecutive ranges of the sorted object IDs.
    pub(crate) fn part(&self, start: usize, count: usize) -> Result<Self> {
        let mut data = header::<H>().to_vec();
        let rows = self.data.get(12..).ok_or_else(invalid)?.as_chunks::<4>().0;
        data.extend_from_slice(rows.get(start..).and_then(|r| r.get(..count)).ok_or_else(invalid)?.as_flattened());
        Ok(Self { ids: Vec::new(), data })
    }

    pub(super) fn rows(&self) -> Vec<u8> {
        self.data.clone()
    }

    pub(super) fn existing(&mut self, path: &Path, id: Id<H>) -> Result<Option<Stamp>> {
        self.data.extend_from_slice(id.as_bytes());
        self.data.extend_from_slice(checksum::<H>(&self.data).as_bytes());
        if let Some(stamp) = Stamp::get(path)? {
            if stamp.len == self.data.len() as u64
                && fs::read(path).map_err(|e| Error::io("read", path, e))? == self.data
                && stamp.matches(path)
            {
                return Ok(Some(stamp));
            }
            // A peer can advance ages between any stamp check and rename.
            return Err(Error::invalid("existing cruft ages differ"));
        }
        Ok(None)
    }

    // A pruning rewrite can produce the same pack and identical age rows.
    // Refresh only the validated inode, never replace a concurrent writer's table.
    pub(super) fn refresh(&self, path: &Path, stamp: Stamp, sync: Option<fori_core::FsyncMethod>) -> Result<Stamp> {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::unix::fs::MetadataExt;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let file = fs::File::from(open(path, flags, Mode::empty()).map_err(|e| Error::io("open", path, e.into()))?);
        let before = file.metadata().map_err(|e| Error::io("stat", path, e))?;
        if Stamp::from_metadata(&before) != stamp || !stamp.matches(path) {
            return Err(invalid());
        }
        // A local clone can share this inode with another repository.
        if before.nlink() != 1 || before.uid() != rustix::process::geteuid().as_raw() {
            return Ok(stamp);
        }
        file.set_modified(std::time::SystemTime::now()).map_err(|e| Error::io("refresh", path, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(&file, method).map_err(|e| Error::io("sync", path, e))?;
        }
        let after = Stamp::from_metadata(&file.metadata().map_err(|e| Error::io("stat", path, e))?);
        fori_core::close(file).map_err(|e| Error::io("close", path, e))?;
        if !after.matches(path)
            || fs::read(path).map_err(|e| Error::io("read", path, e))? != self.data
            || !after.matches(path)
        {
            return Err(invalid());
        }
        Ok(after)
    }

    pub(crate) fn publish(&mut self, path: &Path, id: Id<H>, sync: Option<fori_core::FsyncMethod>) -> Result<Stamp> {
        let dir = path.parent().ok_or_else(invalid)?;
        if let Some(stamp) = self.existing(path, id)? {
            return Ok(stamp);
        }
        let mut temp = TempFile::new(dir, FileMode::ReadOnly)?;
        temp.write_all(&self.data).map_err(|e| Error::io("write", path, e))?;
        if let Some(method) = sync {
            fori_core::fsync_with(temp.file(), method).map_err(|e| Error::io("sync", path, e))?;
        }
        let staged = temp.file().metadata().map_err(|e| Error::io("stat", temp.path(), e))?;
        temp.persist_new(path)?;
        Stamp::get(path)?.filter(|stamp| stamp.published_from(&staged)).ok_or_else(invalid)
    }
}
