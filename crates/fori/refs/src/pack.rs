use crate::{
    Files, PackedRefs, Peel, Phase, RefName, Scope, Target, TransactionHook,
    files::{loose, packed_destination, same_generation},
    publish::{check_draft, check_path, prune},
    transaction::notify,
};
use fori_core::{ClosedLock, Error, FileMode, HashKind, Id, Reason, Result, TempFile};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) const HEADER: &[u8] = b"# pack-refs with: peeled fully-peeled sorted \n";

pub(crate) struct PackedGuard {
    common: PathBuf,
    pub(crate) path: PathBuf,
    lock: ClosedLock,
    owner: fs::Metadata,
    original: Option<fs::Metadata>,
}

pub(crate) struct Rewrite {
    file: TempFile,
    stamp: fs::Metadata,
}

pub(crate) fn generation(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Err(Error::invalid(format!("expected regular file: {}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect packed references", path, e)),
    }
}

pub(crate) fn unchanged(path: &Path, expected: Option<&fs::Metadata>) -> Result<()> {
    match (generation(path)?, expected) {
        (None, None) => Ok(()),
        (Some(now), Some(old)) if same_generation(&now, old) => Ok(()),
        _ => Err(Error::invalid(format!("{} changed during packed reference update", path.display()))),
    }
}

impl Rewrite {
    pub(crate) fn new(file: TempFile) -> Result<Self> {
        let stamp = file.file().metadata().map_err(|e| Error::io("inspect packed draft", file.path(), e))?;
        Ok(Self { file, stamp })
    }
}

impl PackedGuard {
    pub(crate) fn after_install(&self, draft: Option<&Rewrite>) -> Option<fs::Metadata> {
        draft.map(|file| &file.stamp).or(self.original.as_ref()).cloned()
    }

    pub(crate) fn check(&self, draft: Option<&Rewrite>) -> Result<()> {
        if packed_destination(&self.common)? != self.path {
            return Err(Error::invalid("packed reference destination changed"));
        }
        unchanged(&self.path, self.original.as_ref())?;
        unchanged(self.lock.path(), Some(&self.owner))?;
        if let Some(draft) = draft {
            unchanged(draft.file.path(), Some(&draft.stamp))?;
        }
        Ok(())
    }

    pub(crate) fn install(&self, draft: Rewrite) -> Result<fs::Metadata> {
        self.check(Some(&draft))?;
        draft.file.persist(&self.path)?;
        crate::published();
        Ok(draft.stamp)
    }
}

// A veto releases the draft or loose lock before the aborted hook runs.
fn phase<T>(hook: &mut Option<&mut dyn TransactionHook>, event: Phase, lines: &[u8], held: T) -> Result<T> {
    if let Err(error) = notify(hook, event, lines) {
        drop(held);
        let _ = notify(hook, Phase::Aborted, lines);
        return Err(error);
    }
    Ok(held)
}

fn row<H: HashKind>(lines: &mut Vec<u8>, name: RefName<'_>, old: Id<H>, new: Id<H>) {
    let edit = crate::Edit {
        name,
        expected: crate::Expected::Id(old),
        change: if new.is_null() { crate::Change::Delete } else { crate::Change::Set(new) },
        follow: crate::Follow::NoDeref,
        message: b"",
    };
    crate::hook_line(lines, &edit, name.as_bytes());
}

impl<H: HashKind> Files<H> {
    pub(crate) fn lock_packed(&self) -> Result<PackedGuard> {
        self.lock_packed_at(packed_destination(&self.common)?)
    }

    fn lock_packed_at(&self, path: PathBuf) -> Result<PackedGuard> {
        let (lock, owner) = self.packed_timeout.take(&path)?.close_empty_sealed()?;
        let original = generation(&path)?;
        Ok(PackedGuard { common: self.common.clone(), path, lock, owner, original })
    }

    /// Pack all direct shared references. The caller supplies object peeling;
    /// None means the object was checked and is not an annotated tag.
    pub fn pack_refs(&self, peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>) -> Result<()> {
        self.pack_selected(false, true, |_| true, peel)
    }

    /// Check the shared store after a failed initialization, once our guards have
    /// dropped. Count broken refs, dangling links and pending writers, not the
    /// bootstrap HEAD. An inspection error is not proof of absence.
    pub fn initial_refs_present(&self) -> Result<bool> {
        for name in ["packed-refs.lock", "packed-refs.new"] {
            let path = self.common.join(name);
            match path.symlink_metadata() {
                Ok(_) => return Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect packed transaction", path, e)),
            }
        }
        self.initial_names_present()
    }

    fn initial_names_present(&self) -> Result<bool> {
        let packed = self.common.join("packed-refs");
        match packed.symlink_metadata() {
            Ok(meta) if !meta.is_file() || meta.len() != 0 => return Ok(true),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect packed references", packed, e)),
        }
        // Only names matter. Never open an untrusted leaf or follow a dangling symref.
        let mut dirs = vec![self.common.join("refs")];
        while let Some(dir) = dirs.pop() {
            match dir.symlink_metadata() {
                Ok(meta) if !meta.is_dir() => return Ok(true),
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io("inspect reference directory", dir, e)),
            }
            let list = |e| Error::io("list references", &dir, e);
            for entry in fs::read_dir(&dir).map_err(list)? {
                let entry = entry.map_err(list)?;
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                if !entry.file_type().map_err(list)?.is_dir() {
                    return Ok(true);
                }
                dirs.push(entry.path());
            }
        }
        Ok(false)
    }

    /// Like Git's files_transaction_finish_initial,
    /// prepare the outer transaction without loose locks and the nested one under packed-refs.lock.
    pub fn initialize_packed(
        &self,
        mut tx: crate::Transaction<'_, H>,
        peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<()> {
        use crate::{Change, Expected};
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
        let guard = self.lock_packed_at(self.common.join("packed-refs"))?;
        let require_empty = || {
            if self.initial_names_present()? {
                return Err(Error::invalid("initial reference store is not empty"));
            }
            Ok(())
        };
        require_empty()?;
        phase(Phase::Preparing)?;
        let tmp = self.stage_packed(&guard.path, records, peel)?;
        phase(Phase::Prepared)?;
        // The packed lock does not exclude a loose writer during peeling or hooks.
        require_empty()?;
        guard.install(tmp)?;
        Ok(())
    }

    /// Whether packing the selected loose references would pass the auto threshold.
    pub fn pack_required(&self, selected: impl Fn(&[u8]) -> bool) -> Result<bool> {
        self.pack_required_with(|key, _| Ok(selected(key)))
    }

    /// Count only eligible tips; callers with an object store can reject missing objects.
    pub fn pack_required_with(&self, selected: impl Fn(&[u8], Id<H>) -> Result<bool>) -> Result<bool> {
        let path = self.common.join("packed-refs");
        let size = match fs::metadata(&path) {
            Ok(stat) => stat.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(Error::io("stat packed references", &path, e)),
        };
        // Git refs/files-backend.c:should_pack_refs estimates 100 bytes per packed name.
        let limit = (size / 100).checked_ilog2().unwrap_or(0).saturating_mul(5).max(16) as usize;
        let mut refs = BTreeMap::new();
        // Keep the same name order as packing: the threshold ends missing-tip diagnostics.
        self.visit_entries(b"refs/", false, |name, entry| {
            if let Some((Target::Direct(id, _), _)) = entry
                && !crate::name::local(name)
            {
                refs.insert(name.to_vec(), id);
            }
        })?;
        let mut count = 0usize;
        for (key, id) in refs {
            if selected(&key, id)? {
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
        peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<()> {
        if auto && !self.pack_required(&selected)? {
            return Ok(());
        }
        self.pack_with_hook(prune_loose, selected, peel, None)
    }

    pub fn pack_with_hook(
        &self,
        prune_loose: bool,
        selected: impl Fn(&[u8]) -> bool,
        peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
        hook: Option<&mut dyn TransactionHook>,
    ) -> Result<()> {
        self.pack_checked(prune_loose, |key, _| Ok(selected(key)), peel, hook)
    }

    /// Re-evaluate selection on the locked scan, not the earlier auto-pack probe.
    pub fn pack_checked(
        &self,
        prune_loose: bool,
        selected: impl Fn(&[u8], Id<H>) -> Result<bool>,
        mut peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
        mut hook: Option<&mut dyn TransactionHook>,
    ) -> Result<()> {
        let guard = self.lock_packed()?;
        let path = &guard.path;
        let data = Self::packed_at(path)?;
        let packed = PackedRefs::<H>::parse_in(&data, Some(&self.common))?;
        let mut records = BTreeMap::new();
        for record in packed.scan(b"") {
            records.insert(record.name, (record.id, record.peel));
        }
        let mut refs = BTreeMap::new();
        self.visit_entries(b"refs/", false, |name, entry| {
            if let Some((Target::Direct(id, _), stamp)) = entry
                && !crate::name::local(name)
            {
                refs.insert(name.to_vec(), (id, stamp));
            }
        })?;
        let mut candidates = Vec::new();
        let mut lines = Vec::new();
        for (key, &(id, ref stamp)) in &refs {
            let name = RefName::new(key)?;
            if !selected(key, id)? {
                continue;
            }
            // Validate before replacing an older packed value or scheduling loose pruning.
            let state = match peel(id) {
                Ok(Some(target)) => Peel::Peeled(target),
                Ok(None) => Peel::NotTag,
                Err(e) if matches!(e.reason(), Reason::Missing(hex) if *hex == id.to_string()) => {
                    eprintln!("error: {} does not point to a valid object!", String::from_utf8_lossy(key));
                    continue;
                }
                Err(e) => return Err(e),
            };
            records.insert(name, (id, state));
            if hook.is_some() {
                row(&mut lines, name, Id::null(), id);
            }
            if prune_loose {
                candidates.push((name, id, stamp));
            }
        }
        phase(&mut hook, Phase::Preparing, &lines, ())?;
        let staged = self.stage_packed(path, records, peel)?;
        let staged = phase(&mut hook, Phase::Prepared, &lines, staged)?;
        // Pin this generation across rename and pruning so its inode cannot be recycled.
        let pinned = (!candidates.is_empty())
            .then(|| staged.file.file().try_clone())
            .transpose()
            .map_err(|e| Error::io("pin packed references", path, e))?;
        let stamp = guard.install(staged)?;
        // Do not adopt edits made by a committed hook as the generation we installed.
        let installed = pinned.as_ref().map(fs::File::metadata);
        let _ = notify(&mut hook, Phase::Committed, &lines);
        let (Some(pinned), Some(installed)) = (pinned, installed) else { return Ok(()) };
        let installed = installed.map_err(|e| Error::io("stat packed references", path, e))?;
        // Rename changes ctime. Check the draft before using the new generation for pruning.
        check_draft(path, &stamp)?;
        let packing = guard.lock.path().to_owned();
        drop(guard);
        let path = self.common.join("packed-refs");
        self.prune_packed(candidates, hook, || {
            // An in-flight packer could already have sampled an intervening loose value.
            matches!(packing.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
                && path.metadata().is_ok_and(|m| same_generation(&m, &installed))
        })?;
        fori_core::close(pinned).map_err(|e| Error::io("close packed references", &path, e))
    }

    fn stage_packed(
        &self,
        path: &std::path::Path,
        records: BTreeMap<RefName<'_>, (Id<H>, Peel<H>)>,
        mut peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>,
    ) -> Result<Rewrite> {
        let mut tmp = TempFile::create(path.with_added_extension("new"), FileMode::Normal)?;
        crate::publish::adjust(tmp.file(), path, self.shared)?;
        let err = |e| Error::io("write packed references", path, e);
        let mut file = io::BufWriter::new(&mut tmp);
        file.write_all(HEADER).map_err(err)?;
        for (name, (id, state)) in records {
            let peeled = match state {
                Peel::Unknown => peel(id)?,
                Peel::NotTag => None,
                Peel::Peeled(id) => Some(id),
            };
            file.write_all(id.hex().as_bytes())
                .and_then(|()| file.write_all(b" "))
                .and_then(|()| file.write_all(name.as_bytes()))
                .and_then(|()| file.write_all(b"\n"))
                .map_err(err)?;
            if let Some(target) = peeled {
                writeln!(&mut file, "^{}", target.hex().as_str()).map_err(err)?;
            }
        }
        file.flush().map_err(err)?;
        drop(file);
        if let Some(method) = self.sync {
            fori_core::fsync_with(tmp.file(), method).map_err(|e| Error::io("sync packed references", path, e))?;
        }
        Rewrite::new(tmp)
    }

    fn prune_packed(
        &self,
        candidates: Vec<(RefName<'_>, Id<H>, &fs::Metadata)>,
        mut hook: Option<&mut dyn TransactionHook>,
        still_installed: impl Fn() -> bool,
    ) -> Result<()> {
        let mut lines = Vec::new();
        // Git prepends each selected reference to its prune list.
        for (name, id, stamp) in candidates.into_iter().rev() {
            let file = self.path(name, false)?;
            if hook.is_some() {
                lines.clear();
                row(&mut lines, name, id, Id::null());
                phase(&mut hook, Phase::Preparing, &lines, ())?;
            }
            check_path(&file, name, false)?;
            let lock = match self.loose_timeout.take(&file) {
                Ok(lock) => lock,
                Err(e) if matches!(e.reason(), Reason::Locked(_)) || e.is_not_found() => continue,
                Err(e) => return Err(e),
            };
            let (lock, owner) = lock.close_empty_sealed()?;
            check_path(&file, name, false)?;
            unchanged(lock.path(), Some(&owner))?;
            let matches_tip = || -> Result<bool> {
                match loose::<H>(&file) {
                    // A previously pruned referent can leave a relative storage link dangling.
                    Err(e) if stamp.is_symlink() && e.is_not_found() => {
                        let name = String::from_utf8_lossy(name.as_bytes());
                        eprintln!("error: cannot lock ref '{name}': unable to resolve reference '{name}'");
                        Ok(false)
                    }
                    result => Ok(matches!(result?, Some(Target::Direct(current, _)) if current == id)),
                }
            };
            if matches_tip()? {
                let lock = phase(&mut hook, Phase::Prepared, &lines, lock)?;
                check_path(&file, name, false)?;
                unchanged(lock.path(), Some(&owner))?;
                // The link's own generation says nothing about edits to its referent.
                if stamp.is_symlink() && !matches_tip()? {
                    continue;
                }
                if !still_installed() {
                    break;
                }
                // A same-tip replacement is not the loose file selected for packing.
                match file.symlink_metadata() {
                    Ok(now) if same_generation(&now, stamp) => (),
                    Ok(_) => continue,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("inspect loose reference", &file, e)),
                }
                match fs::remove_file(&file) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(Error::io("prune packed reference", &file, e)),
                }
                crate::published();
                drop(lock);
                prune(&file, crate::publish::prune_depth(name));
                let _ = notify(&mut hook, Phase::Committed, &lines);
            }
        }
        Ok(())
    }
}
