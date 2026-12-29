use crate::{Files, PackedRefs, Peel, RefName, Scope, Target, files::loose, publish::prune};
use fori_core::{Error, FileMode, HashKind, Id, Reason, Result, TempFile};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    os::unix::fs::MetadataExt,
};

pub(crate) const HEADER: &[u8] = b"# pack-refs with: peeled fully-peeled sorted \n";

impl<H: HashKind> Files<H> {
    /// Pack all direct shared references. The caller supplies object peeling;
    /// None means the object was checked and is not an annotated tag.
    pub fn pack_refs(&self, peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>) -> Result<()> {
        self.pack_selected(false, true, |_| true, peel)
    }

    /// Clone owns the unpublished store exclusively. Like Git's files_transaction_finish_initial,
    /// prepare the outer transaction without loose locks and the nested one under packed-refs.lock.
    pub fn initialize_packed(
        &self,
        mut tx: crate::Transaction<'_, H>,
        peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<()> {
        use crate::{Change, Expected, Phase, transaction::notify};
        tx.validate()?;
        let mut lines = Vec::new();
        let mut records = BTreeMap::new();
        for edit in tx.edits {
            let (Expected::Missing, Change::Set(id), Scope::Shared) =
                (edit.expected, edit.change, edit.name.split_scope().0)
            else {
                return Err(Error::invalid("initial packed references must be direct shared creations"));
            };
            records.insert(edit.name, (id, Peel::Unknown));
            crate::hook_line(&mut lines, edit, edit.name.as_bytes());
        }
        for name in records.keys() {
            let bytes = name.as_bytes();
            for slash in memchr::memchr_iter(b'/', bytes) {
                if let Some(parent) = bytes.get(..slash)
                    && records.contains_key(&RefName::new(parent)?)
                {
                    return Err(Error::invalid("conflicting initial reference names"));
                }
            }
        }
        let mut phase = |phase| {
            notify(&mut tx.hook, phase, &lines).inspect_err(|_| {
                let _ = notify(&mut tx.hook, Phase::Aborted, &lines);
            })
        };
        phase(Phase::Preparing)?;
        phase(Phase::Prepared)?;
        let path = self.common.join("packed-refs");
        let _lock = self.packed_timeout.take(&path)?.close()?;
        let mut loose = BTreeMap::new();
        let mut broken = BTreeSet::new();
        self.overlay(b"refs/", false, &mut loose, &mut broken)?;
        if !loose.is_empty() || !broken.is_empty() || !self.packed()?.is_empty() {
            return Err(Error::invalid("initial reference store is not empty"));
        }
        phase(Phase::Preparing)?;
        let tmp = self.stage_packed(&path, records, peel)?;
        phase(Phase::Prepared)?;
        tmp.persist(&path)?;
        crate::published();
        Ok(())
    }

    /// Whether packing the selected loose references would pass the auto threshold.
    pub fn pack_required(&self, selected: impl Fn(&[u8]) -> bool) -> Result<bool> {
        let path = self.common.join("packed-refs");
        let size = match fs::metadata(&path) {
            Ok(stat) => stat.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(Error::io("stat packed references", &path, e)),
        };
        // Git refs/files-backend.c:should_pack_refs estimates 100 bytes per packed name.
        let limit = (size / 100).checked_ilog2().unwrap_or(0).saturating_mul(5).max(16) as usize;
        let mut refs = BTreeMap::new();
        self.overlay(b"refs/", false, &mut refs, &mut BTreeSet::new())?;
        let mut count = 0usize;
        for (key, target) in &refs {
            if matches!(target, Target::Direct(..))
                && selected(key)
                && RefName::new(key)?.split_scope().0 == Scope::Shared
            {
                count = count.saturating_add(1);
                if count >= limit {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn pack_selected(
        &self,
        auto: bool,
        prune_loose: bool,
        selected: impl Fn(&[u8]) -> bool,
        mut peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<()> {
        if auto && !self.pack_required(&selected)? {
            return Ok(());
        }
        let path = self.packed_destination()?;
        let packed_lock = self.packed_timeout.take(&path)?.close()?;
        let data = Self::packed_at(&path)?;
        let packed = PackedRefs::<H>::parse_in(&data, Some(&self.common))?;
        let mut records = BTreeMap::new();
        for record in packed.scan(b"") {
            records.insert(record.name, (record.id, record.peel));
        }
        let mut refs = BTreeMap::new();
        self.overlay(b"refs/", false, &mut refs, &mut BTreeSet::new())?;
        let mut candidates = Vec::new();
        for (key, target) in &refs {
            let name = RefName::new(key)?;
            if name.split_scope().0 != Scope::Shared || !selected(key) {
                continue;
            }
            if let Target::Direct(id, _) = target {
                // Validate before replacing an older packed value or scheduling loose pruning.
                let state = match peel(*id) {
                    Ok(Some(target)) => Peel::Peeled(target),
                    Ok(None) => Peel::NotTag,
                    Err(e) if matches!(e.reason(), Reason::Missing(hex) if *hex == id.to_string()) => {
                        eprintln!("error: {} does not point to a valid object!", String::from_utf8_lossy(key));
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                records.insert(name, (*id, state));
                if prune_loose {
                    candidates.push((name, *id));
                }
            }
        }
        let staged = self.stage_packed(&path, records, peel)?;
        // Pin this generation across rename and pruning so its inode cannot be recycled.
        let pinned = (!candidates.is_empty())
            .then(|| staged.file().try_clone())
            .transpose()
            .map_err(|e| Error::io("pin packed references", &path, e))?;
        staged.persist(&path)?;
        crate::published();
        let Some(pinned) = pinned else { return Ok(()) };
        let installed = pinned.metadata().map_err(|e| Error::io("stat packed references", &path, e))?;
        let packing = packed_lock.path().to_owned();
        drop(packed_lock);
        let path = self.common.join("packed-refs");
        self.prune_packed(candidates, || {
            // An in-flight packer could already have sampled an intervening loose value.
            matches!(packing.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
                && path.metadata().is_ok_and(|m| (m.dev(), m.ino()) == (installed.dev(), installed.ino()))
        })?;
        fori_core::close(pinned).map_err(|e| Error::io("close packed references", &path, e))
    }

    fn stage_packed(
        &self,
        path: &std::path::Path,
        records: BTreeMap<RefName<'_>, (Id<H>, Peel<H>)>,
        mut peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<TempFile> {
        let mut tmp = TempFile::create(path.with_added_extension("new"), FileMode::Normal)?;
        crate::publish::adjust(tmp.file(), path, self.shared)?;
        let err = |e| Error::io("write packed references", path, e);
        tmp.write_all(HEADER).map_err(err)?;
        for (name, (id, state)) in records {
            let peeled = match state {
                Peel::Unknown => peel(id)?,
                Peel::NotTag => None,
                Peel::Peeled(id) => Some(id),
            };
            tmp.write_all(id.hex().as_bytes())
                .and_then(|()| tmp.write_all(b" "))
                .and_then(|()| tmp.write_all(name.as_bytes()))
                .and_then(|()| tmp.write_all(b"\n"))
                .map_err(err)?;
            if let Some(target) = peeled {
                writeln!(&mut tmp, "^{}", target.hex().as_str()).map_err(err)?;
            }
        }
        if let Some(method) = self.sync {
            fori_core::fsync_with(tmp.file(), method).map_err(|e| Error::io("sync packed references", path, e))?;
        }
        Ok(tmp)
    }

    fn prune_packed(&self, candidates: Vec<(RefName<'_>, Id<H>)>, still_installed: impl Fn() -> bool) -> Result<()> {
        // The loose value can change during the rewrite. Never prune a different one.
        for (name, id) in candidates {
            let file = self.path(name, false)?;
            let lock = match self.loose_timeout.take(&file) {
                Ok(lock) => lock.close()?,
                Err(e) if matches!(e.reason(), Reason::Locked(_)) || e.is_not_found() => continue,
                Err(e) => return Err(e),
            };
            if matches!(loose::<H>(&file)?,Some(Target::Direct(current,_)) if current == id) {
                if !still_installed() {
                    break;
                }
                match fs::remove_file(&file) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("prune packed reference", &file, e)),
                }
                crate::published();
                drop(lock);
                prune(&file, crate::publish::prune_depth(name));
            }
        }
        Ok(())
    }
}
