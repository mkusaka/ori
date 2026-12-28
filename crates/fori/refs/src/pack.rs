use crate::{Files, PackedRefs, Peel, RefName, References, Scope, Target, files::loose, publish::prune};
use fori_core::{Error, FileMode, HashKind, Id, Reason, Result, TempFile};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
};

impl<H: HashKind> Files<H> {
    /// Pack all direct shared references. The caller supplies object peeling;
    /// None means the object was checked and is not an annotated tag.
    pub fn pack_refs(&self, mut peel: impl FnMut(Id<H>) -> Result<Option<Id<H>>>) -> Result<()> {
        let path = self.common.join("packed-refs");
        let packed_lock = self.packed_timeout.take(&path)?;
        let data = self.packed()?;
        let packed = PackedRefs::<H>::parse(&data)?;
        let mut records = BTreeMap::new();
        for record in packed.scan(b"") {
            records.insert(record.name, (record.id, record.peel));
        }
        let mut refs = References::new();
        self.overlay(b"refs/", false, &mut refs, &mut BTreeSet::new())?;
        let mut candidates = Vec::new();
        for (key, target) in &refs {
            let name = RefName::new(key)?;
            if name.split_scope().0 != Scope::Shared {
                continue;
            }
            if let Target::Direct(id, _) = target {
                records.insert(name, (*id, Peel::Unknown));
                candidates.push((name, *id));
            }
        }
        let mut tmp = TempFile::new(&self.common, FileMode::Normal)?;
        let err = |e| Error::io("write packed references", &path, e);
        tmp.write_all(b"# pack-refs with: peeled fully-peeled sorted \n").map_err(err)?;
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
        if self.sync {
            fori_core::fsync(tmp.file()).map_err(|e| Error::io("sync packed references", &path, e))?;
        }
        tmp.persist(&path)?;
        crate::published();
        drop(packed_lock);
        // The loose value can change during the rewrite. Never prune a different one.
        for (name, id) in candidates {
            let file = self.path(name, false)?;
            let lock = match self.loose_timeout.take(&file) {
                Ok(lock) => lock,
                Err(e) if matches!(e.reason(), Reason::Locked(_)) || e.is_not_found() => continue,
                Err(e) => return Err(e),
            };
            if matches!(loose::<H>(&file)?,Some(Target::Direct(current,_)) if current == id) {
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
