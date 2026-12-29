//! Retire loose duplicates only against verified, local, still installed packs.
use crate::{Context, ExitStatus, count_objects};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::{Inspection, ObjectStore, PackIndex};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut dry = false;
    for (i, arg) in args.iter().enumerate() {
        match arg.as_bytes() {
            b"--" if i + 1 == args.len() => (),
            b"--dry-run" => dry = true,
            b"--no-dry-run" => dry = false,
            b"--quiet" | b"--no-quiet" => (),
            [b'-', flags @ ..] if !flags.is_empty() && flags.iter().all(|b| matches!(b, b'n' | b'q')) => {
                dry |= flags.contains(&b'n')
            }
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if ctx.repo.layout.precious_objects && !dry {
        return Err(Error::unsupported("pruning precious objects"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => duplicates::<Sha1>(ctx, dry),
        Format::Sha256 => duplicates::<Sha256>(ctx, dry),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn from_metadata(m: &fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
    pub(super) fn get(path: &Path) -> Result<Option<Self>> {
        match path.symlink_metadata() {
            Ok(m) if m.is_file() => Ok(Some(Self::from_metadata(&m))),
            Ok(_) => Err(Error::invalid("non-regular repository file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io("stat", path, e)),
        }
    }
    pub(super) fn matches(self, path: &Path) -> bool {
        Self::get(path).is_ok_and(|now| now == Some(self))
    }
    pub(super) fn published_from(self, metadata: &fs::Metadata) -> bool {
        // Publishing a hard link changes ctime, but not mtime or identity.
        let before = Self::from_metadata(metadata);
        self == Self { changed: self.changed, ..before }
    }
    pub(super) fn seconds(self) -> i64 {
        self.modified.0
    }
    pub(super) fn older_than_or_equal(self, expiry: u64) -> bool {
        self.modified.0 <= 0 || self.modified.0 as u64 <= expiry
    }
    pub(super) fn expired(self) -> bool {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|now| self.modified.0 <= now.as_secs() as i64)
    }
}

// A crash can leave an extra keep, never a pack that was intentionally
// unprotected. Do not adopt an existing keep or remove another writer's.
struct Pin {
    path: PathBuf,
    stamp: Stamp,
    ours: bool,
}
impl Pin {
    fn take(path: PathBuf) -> Option<Self> {
        let (stamp, ours) = match File::create_new(&path) {
            Ok(file) => (Stamp::from_metadata(&file.metadata().ok()?), true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (Stamp::get(&path).ok()??, false),
            Err(_) => return None,
        };
        Some(Self { path, stamp, ours })
    }
}
impl Drop for Pin {
    fn drop(&mut self) {
        if self.ours && self.stamp.matches(&self.path) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) struct Pack<H: HashKind> {
    pub(super) path: PathBuf,
    pack: Stamp,
    index: Stamp,
    index_path: PathBuf,
    pub(super) catalog: PackIndex<H>,
    verified: bool,
    pin: Option<Pin>,
}
impl<H: HashKind> Pack<H> {
    pub(super) fn seconds(&self) -> i64 {
        self.pack.seconds()
    }
    pub(super) fn same_pack(&self) -> bool {
        self.pack.matches(&self.path)
    }
    pub(super) fn unchanged(&self) -> bool {
        self.same_pack() && self.index.matches(&self.index_path)
    }
    pub(super) fn pin(&mut self) -> bool {
        if self.verified && self.unchanged() && self.pin.is_none() {
            self.pin = Pin::take(self.path.with_extension("keep"));
        }
        self.pinned()
    }
    pub(super) fn release_pin(&mut self) -> bool {
        let Some(pin) = self.pin.take() else { return true };
        // A borrowed keep is never ours to release, even if its owner
        // removed it after we started using the pack.
        pin.ours && pin.stamp.matches(&pin.path)
    }
    pub(super) fn pinned(&self) -> bool {
        self.pin.as_ref().is_some_and(|pin| pin.stamp.matches(&pin.path)) && self.unchanged()
    }
    pub(super) fn verify(&mut self) -> Result<()> {
        if !self.verified {
            // Compare the scanned pack against the very index that will
            // authorize removal. Don't allocate a second copy of the index.
            let result = self.catalog.verify_contents();
            if !self.unchanged() {
                let stale = io::Error::new(io::ErrorKind::Interrupted, "pack changed during verification");
                return Err(Error::io("verify pack", &self.path, stale));
            }
            result?;
            self.verified = true;
        }
        Ok(())
    }
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

pub(super) fn catalogs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), false)
}

/// pack-objects accepts a caller-selected basename. MIDX indexes those
/// packs too; ordinary loose pruning retains its narrower allow-list.
pub(super) fn midx_catalogs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), true)
}

fn inventory<H: HashKind>(dir: &Path, mut replacements: Vec<Pack<H>>, custom_names: bool) -> Result<Vec<Pack<H>>> {
    let mut packs = Vec::new();
    if !directory(dir) {
        return Ok(packs);
    }
    for entry in fs::read_dir(dir).map_err(|e| Error::io("read", dir, e))? {
        let idx = entry.map_err(|e| Error::io("read", dir, e))?.path();
        if idx.extension().is_none_or(|ext| ext != "idx") {
            continue;
        }
        let path = idx.with_extension("pack");
        let Some(pack) = Stamp::get(&path)? else { continue };
        let Some(index) = Stamp::get(&idx)? else { continue };
        // Repack already inflated and verified the installed replacement.
        // Reuse that proof only for the identical, still pinned file pair.
        if let Some(slot) = replacements
            .iter()
            .position(|prior| prior.path == path && prior.pack == pack && prior.index == index && prior.pinned())
        {
            packs.push(replacements.swap_remove(slot));
            continue;
        }
        let bytes = fs::read(&idx).map_err(|e| Error::io("read", &idx, e))?;
        let catalog = PackIndex::<H>::parse(path.clone(), bytes)?;
        catalog.verify_checksum()?;
        let Some(stem) = idx.file_stem().map(OsStrExt::as_bytes) else { continue };
        let name = if custom_names {
            stem.rsplit(|&b| b == b'-').next()
        } else {
            stem.strip_prefix(b"pack-").or_else(|| stem.strip_prefix(b"loose-"))
        };
        if name != Some(catalog.checksum().hex().as_str().as_bytes()) {
            continue;
        }
        packs.push(Pack { path, pack, index, index_path: idx, catalog, verified: false, pin: None });
    }
    Ok(packs)
}

/// A concurrent repack may have removed the loose copy since enumeration.
/// Require a complete, verified read by ID, but never transfer permission
/// to unlink to the replacement (even if it is loose again).
pub(super) fn inspect_candidate<H: HashKind>(
    store: &ObjectStore<H>,
    path: &Path,
    id: &Id<H>,
) -> Result<Option<ObjectKind>> {
    match Inspection::loose(path, id, &mut io::sink()) {
        Ok(kind) => Ok(Some(kind)),
        Err(e) if matches!(e.reason(), Reason::Io { source, .. } if source.kind() == io::ErrorKind::NotFound) => {
            store.stream(id, &mut io::sink())?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(super) fn duplicates<H: HashKind>(ctx: &mut Context<'_>, dry: bool) -> Result<ExitStatus> {
    duplicates_with(ctx, dry, Vec::<Pack<H>>::new())
}

pub(super) fn duplicates_with<H: HashKind>(
    ctx: &mut Context<'_>,
    dry: bool,
    replacements: Vec<Pack<H>>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    let pack_dir = root.join("pack");
    let mut packs = inventory(&pack_dir, replacements, false)?;
    let mut candidates = Vec::new();
    count_objects::loose_files::<H>(root, |path, id| {
        let Some(id) = id else { return Ok(()) };
        let Some(parent) = path.parent().filter(|p| directory(p)) else { return Ok(()) };
        if path.file_name().is_none_or(|name| name.as_bytes().iter().any(u8::is_ascii_uppercase)) {
            return Ok(());
        }
        for (slot, pack) in packs.iter_mut().enumerate() {
            if pack.catalog.find(&id)?.is_none() {
                continue;
            }
            let Some(stamp) = Stamp::get(path)? else { break };
            if let Err(err) = pack.verify() {
                if !pack.unchanged() {
                    // No longer a basis for deletion. Leave the loose copy alone.
                    break;
                }
                return Err(err);
            }
            if inspect_candidate(&store, path, &id)?.is_some() && stamp.matches(path) && directory(parent) {
                candidates.push((id, stamp, slot));
            }
            break;
        }
        Ok(())
    })?;
    let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
    for pack in packs.iter_mut().filter(|p| !dry && p.verified) {
        if directory(&pack_dir) {
            pack.pin();
        }
    }
    let mut path = PathBuf::new();
    let mut marker = PathBuf::new();
    for (id, stamp, slot) in candidates {
        let hex = id.hex();
        let Some((prefix, name)) = hex.as_str().split_at_checked(2) else { continue };
        path.clear();
        path.push(root);
        path.push(prefix);
        path.push(name);
        if dry {
            let display = path.strip_prefix(base).unwrap_or(&path);
            ctx.out.write_all(b"rm -f ").map_err(crate::output_error)?;
            ctx.out
                .write_all(display.as_os_str().as_bytes())
                .and_then(|()| ctx.out.write_all(b"\n"))
                .map_err(crate::output_error)?;
            continue;
        }
        marker.clear();
        marker.push(&path);
        marker.set_extension("keep");
        let Some(pack) = packs.get(slot) else { continue };
        if directory(&pack_dir)
            && path.parent().is_some_and(directory)
            && pack.pinned()
            && Stamp::get(&marker).is_ok_and(|m| m.is_none())
            && stamp.matches(&path)
            && let Err(err) = fs::remove_file(&path)
        {
            eprintln!("warning: cannot remove {}: {err}", path.display());
        }
    }
    if dry {
        return Ok(ExitStatus::Success);
    }
    for prefix in 0..=255 {
        let dir = root.join(format!("{prefix:02x}"));
        if directory(&dir) {
            let _ = fs::remove_dir(dir);
        }
    }
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_odb::{PackOptions, ReceiveOptions, StoreOptions};

    #[test]
    fn loose_moved_to_pack() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("fori-prune-retry-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("pack"))?;
        let store = ObjectStore::<Sha1>::open(&root, &StoreOptions::default())?;
        let id = store.write(ObjectKind::Blob, b"written during gc")?;
        let mut path = PathBuf::new();
        crate::prune::loose_path(&root, id, &mut path)?;
        assert_eq!(inspect_candidate(&store, &path, &id)?, Some(ObjectKind::Blob));
        let mut pack = Vec::new();
        store.write_pack(&[id], &[], &PackOptions::default(), &mut pack)?;
        fs::remove_file(&path)?;
        assert!(inspect_candidate(&store, &path, &id).is_err());
        let other = ObjectStore::<Sha1>::open(&root, &StoreOptions::default())?;
        other.receive_pack(pack.as_slice(), &ReceiveOptions::default())?;
        assert_eq!(inspect_candidate(&store, &path, &id)?, None);
        let copy = || store.write_loose_copy(id, ObjectKind::Blob, b"written during gc", Some(100));
        let first = copy()?.ok_or("copy was not published")?;
        assert!(Stamp::get(&path)?.is_some_and(|stamp| stamp.published_from(&first)));
        assert!(copy()?.is_none());
        fs::rename(&path, root.join("original"))?;
        let second = copy()?.ok_or("replacement was not published")?;
        let current = Stamp::get(&path)?.ok_or("missing loose copy")?;
        assert!(!current.published_from(&first));
        assert!(current.published_from(&second));
        fs::remove_file(&path)?;
        fs::write(&path, b"corrupt")?;
        assert!(inspect_candidate(&store, &path, &id).is_err());
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
