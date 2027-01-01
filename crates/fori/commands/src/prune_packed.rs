//! Retire loose duplicates only against verified, local, still installed packs.
use crate::{Context, ExitStatus, count_objects, prune};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::{PackIndex, Reader};
use std::ffi::OsString;
use std::fs;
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
    crate::gc::check_settings(ctx)?;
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
    pub(super) fn from_metadata(m: &fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
    pub(super) fn from_stat(s: &rustix::fs::Stat) -> Self {
        Self {
            device: s.st_dev as _,
            inode: s.st_ino,
            len: s.st_size as _,
            modified: (s.st_mtime as _, s.st_mtime_nsec as _),
            changed: (s.st_ctime as _, s.st_ctime_nsec as _),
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
        decision::old(self.seconds(), expiry)
    }
    pub(super) fn expired(self) -> bool {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|now| self.modified.0 <= now.as_secs() as i64)
    }
}

mod decision;
use decision::Verification;

// Never add a .keep to an advertised pack. Git repack may already have
// selected it for deletion but its pack-objects would then skip its IDs.
pub(super) struct Pack<H: HashKind> {
    pub(super) path: PathBuf,
    pack: Stamp,
    index: Stamp,
    index_path: PathBuf,
    pub(super) catalog: PackIndex<H>,
    verification: Verification,
}
impl<H: HashKind> Pack<H> {
    pub(super) fn mark(&self, ids: &mut std::collections::HashSet<Id<H>>) -> Result<()> {
        self.mark_within(ids, None)
    }
    pub(super) fn mark_within(
        &self,
        ids: &mut std::collections::HashSet<Id<H>>,
        candidates: Option<&std::collections::HashSet<Id<H>>>,
    ) -> Result<()> {
        for row in 0..self.catalog.count() {
            let id = self.catalog.id(row)?;
            if candidates.is_none_or(|set| set.contains(&id)) {
                ids.insert(id);
            }
        }
        Ok(())
    }
    pub(super) fn size(&self) -> u64 {
        self.pack.len
    }
    pub(super) fn seconds(&self) -> i64 {
        self.pack.seconds()
    }
    pub(super) fn same_pack(&self) -> bool {
        self.pack.matches(&self.path)
    }
    pub(super) fn unchanged(&self) -> bool {
        self.same_pack() && self.index.matches(&self.index_path)
    }
    pub(super) fn verified_unchanged(&self) -> bool {
        self.verification.verified(|| self.unchanged())
    }
    pub(super) fn source_unchanged(&self) -> bool {
        self.verification.source(|| self.catalog.repack_source_checked()) && self.unchanged()
    }
    pub(super) fn prepare_source(&mut self) -> Result<()> {
        let result = self.catalog.prepare_repack_source();
        self.record(Verification::Prepared, result)
    }
    pub(super) fn prepared(&self) -> bool {
        matches!(self.verification, Verification::Prepared)
    }
    pub(super) fn planned_unchanged(&self) -> bool {
        if self.prepared() { self.unchanged() } else { self.source_unchanged() }
    }
    pub(super) fn verify(&mut self) -> Result<()> {
        if self.verification == Verification::Full {
            return Ok(());
        }
        let result = self.catalog.verify_contents();
        self.record(Verification::Full, result)
    }
    pub(super) fn verify_source(&mut self) -> Result<()> {
        if matches!(self.verification, Verification::Full | Verification::RepackSource) {
            return Ok(());
        }
        let result = self.catalog.verify_repack_source();
        self.record(Verification::RepackSource, result)
    }
    pub(super) fn verify_output(&mut self, receipt: &fori_odb::RepackReceipt<H>) -> Result<()> {
        let result = self.catalog.verify_repack_output(receipt);
        self.record(Verification::RepackOutput, result)
    }
    fn record(&mut self, proof: Verification, result: Result<()>) -> Result<()> {
        if !self.unchanged() {
            let stale = io::Error::new(io::ErrorKind::Interrupted, "pack changed during verification");
            return Err(Error::io("verify pack", &self.path, stale));
        }
        result?;
        self.verification = proof;
        Ok(())
    }
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

enum Names {
    Standard,
    FullRepack,
    MultiIndex,
    IndexWrite,
}

pub(super) fn catalogs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), Names::Standard)
}

pub(super) fn repack_catalogs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), Names::FullRepack)
}

/// pack-objects accepts a caller-selected basename. MIDX indexes those
/// packs too; ordinary loose pruning retains its narrower allow-list.
pub(super) fn midx_catalogs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), Names::MultiIndex)
}

/// A standalone index can describe a renamed pair. Never use this wider
/// inventory to authorize retirement or omission of another copy.
pub(super) fn index_inputs<H: HashKind>(dir: &Path) -> Result<Vec<Pack<H>>> {
    inventory(dir, Vec::new(), Names::IndexWrite)
}

pub(super) fn standard_hash(stem: &[u8]) -> Option<&[u8]> {
    stem.strip_prefix(b"pack-").or_else(|| stem.strip_prefix(b"loose-"))
}

pub(super) fn index_names(dir: &Path) -> Result<impl Iterator<Item = Result<PathBuf>>> {
    let entries = directory(dir).then(|| fs::read_dir(dir)).transpose().map_err(|e| Error::io("read", dir, e))?;
    Ok(entries.into_iter().flatten().filter_map(move |entry| match entry {
        Ok(entry) if entry.file_name().as_bytes().ends_with(b".idx") => Some(Ok(entry.path())),
        Ok(_) => None,
        Err(err) => Some(Err(Error::io("read", dir, err))),
    }))
}

pub(super) fn listed_catalogs<H: HashKind>(indexes: Vec<PathBuf>) -> Result<Vec<Pack<H>>> {
    inventory_from(indexes.into_iter().map(Ok), Vec::new(), Names::Standard)
}

fn inventory<H: HashKind>(dir: &Path, replacements: Vec<Pack<H>>, names: Names) -> Result<Vec<Pack<H>>> {
    inventory_from(index_names(dir)?, replacements, names)
}

fn inventory_from<H: HashKind>(
    indexes: impl IntoIterator<Item = Result<PathBuf>>,
    mut replacements: Vec<Pack<H>>,
    names: Names,
) -> Result<Vec<Pack<H>>> {
    let mut packs = Vec::new();
    for idx in indexes {
        let idx = idx?;
        if idx.extension().is_none_or(|ext| ext != "idx") {
            continue;
        }
        let Some(stem) = idx.file_stem().map(OsStrExt::as_bytes) else { continue };
        let name = if fori_odb::temporary_pack(&idx) {
            // Only a full repack can retire a completed .tmp-PID-<digest>
            // pair. It is never a durable basis for skipping a copy.
            if !matches!(names, Names::FullRepack) {
                continue;
            }
            let Some(tmp) = stem.strip_prefix(b".tmp-") else { continue };
            let mut parts = tmp.splitn(2, |&b| b == b'-');
            let (Some(pid), Some(hash)) = (parts.next(), parts.next()) else { continue };
            if pid.is_empty()
                || pid.starts_with(b"0")
                || !pid.iter().all(u8::is_ascii_digit)
                || std::str::from_utf8(pid).ok().and_then(|s| s.parse::<i32>().ok()).is_none()
                || hash.len() != 2 * H::LEN
                || !hash.iter().all(u8::is_ascii_hexdigit)
            {
                continue;
            }
            Some(hash)
        } else if matches!(names, Names::MultiIndex) {
            stem.rsplit(|&b| b == b'-').next()
        } else {
            standard_hash(stem)
        };
        let path = idx.with_extension("pack");
        let Some(pack) = Stamp::get(&path)? else { continue };
        let Some(index) = Stamp::get(&idx)? else { continue };
        // Repack already verified the installed replacement against its receipt.
        // Reuse that proof only for the identical file pair.
        if let Some(slot) = replacements.iter().position(|prior| {
            prior.path == path && prior.pack == pack && prior.index == index && prior.verified_unchanged()
        }) {
            packs.push(replacements.swap_remove(slot));
            continue;
        }
        let bytes = fori_odb::read_pack_index(&idx).map_err(|e| Error::io("read", &idx, e))?;
        let catalog = PackIndex::<H>::parse(path.clone(), bytes)?;
        catalog.verify_checksum()?;
        if !matches!(names, Names::IndexWrite) && name != Some(catalog.checksum().hex().as_str().as_bytes()) {
            continue;
        }
        packs.push(Pack { path, pack, index, index_path: idx, catalog, verification: Verification::Unchecked });
    }
    Ok(packs)
}

/// A concurrent repack may have removed the loose copy since enumeration.
/// Require a complete, verified read by ID, but never transfer permission
/// to unlink to the replacement (even if it is loose again).
pub(super) fn inspect_candidate<H: HashKind>(
    reader: &mut Reader<'_, H>,
    path: &Path,
    id: &Id<H>,
    links: Option<&mut Vec<u8>>,
) -> Result<Option<ObjectKind>> {
    match reader.verify_loose_at(path, id, links) {
        Ok(kind) => Ok(Some(kind)),
        Err(e) if matches!(e.reason(), Reason::Io { source, .. } if source.kind() == io::ErrorKind::NotFound) => {
            reader.stream(id, &mut io::sink())?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Keep a receipt only for directories where we actually removed a loose
/// object. A pre-existing empty fanout may be a writer's staging target.
#[derive(Default)]
pub(super) struct Touched(std::collections::BTreeMap<PathBuf, (u64, u64)>);

impl Touched {
    pub(super) fn unlink(&mut self, path: &Path, checked: Option<&fs::Metadata>) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if self.0.contains_key(parent) {
            return fs::remove_file(path);
        }
        let fresh;
        let dir = if let Some(dir) = checked {
            dir
        } else {
            fresh = parent.symlink_metadata()?;
            &fresh
        };
        if !dir.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        fs::remove_file(path)?;
        self.0.insert(parent.to_owned(), (dir.dev(), dir.ino()));
        Ok(())
    }

    pub(super) fn finish(self) {
        for (path, identity) in self.0 {
            if path.symlink_metadata().is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == identity) {
                // Nonrecursive rmdir: another writer may have populated it.
                let _ = fs::remove_dir(path);
            }
        }
    }
}

pub(super) fn duplicates<H: HashKind>(ctx: &mut Context<'_>, dry: bool) -> Result<ExitStatus> {
    duplicates_with(ctx, dry, Vec::<Pack<H>>::new())
}

pub(super) fn duplicates_with<H: HashKind>(
    ctx: &mut Context<'_>,
    dry: bool,
    mut replacements: Vec<Pack<H>>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    let pack_dir = root.join("pack");
    let mut packs =
        (!dry).then(|| inventory(&pack_dir, std::mem::take(&mut replacements), Names::Standard)).transpose()?;
    let mut candidates = Vec::new();
    let mut reader = store.reader();
    count_objects::loose_files::<H>(root, |path, id| {
        let Some(id) = id else { return Ok(()) };
        let Some(parent) = path.parent().filter(|p| directory(p)) else { return Ok(()) };
        if path.file_name().is_none_or(|name| name.as_bytes().iter().any(u8::is_ascii_uppercase)) {
            return Ok(());
        }
        // A packed-only dry run has no duplicate to report.
        if packs.is_none() {
            packs = Some(inventory(&pack_dir, std::mem::take(&mut replacements), Names::Standard)?);
        }
        for (slot, pack) in packs.iter_mut().flatten().enumerate() {
            if pack.catalog.find(&id)?.is_none() {
                continue;
            }
            let Some(stamp) = Stamp::get(path)? else { break };
            // A writer may freshen the loose copy even after the last stat.
            // A cruft row cannot record that later use.
            if Stamp::get(&pack.path.with_extension("mtimes"))?.is_some() {
                continue;
            }
            if pack.verification != Verification::RepackOutput
                && let Err(err) = pack.verify()
            {
                if !pack.unchanged() {
                    // No longer a basis for deletion. Leave the loose copy alone.
                    break;
                }
                return Err(err);
            }
            if inspect_candidate(&mut reader, path, &id, None)?.is_some() && stamp.matches(path) && directory(parent) {
                candidates.push((id, stamp, slot));
            }
            break;
        }
        Ok(())
    })?;
    // A concurrent full repack may drop a pack containing a writer's
    // not-yet-referenced object. Keep its fresh loose copy through publication.
    let expiry = prune::expiry(ctx.repo.config.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago")).unwrap_or(0);
    if candidates.iter().any(|(_, stamp, _)| !stamp.older_than_or_equal(expiry)) {
        let mut live = std::collections::HashSet::new();
        if prune::mark_for_pack(&store, ctx, false, &mut live, !dry, &[], None).is_err() {
            // An incomplete walk cannot prove any young copy redundant.
            live.clear();
        }
        candidates.retain(|(id, stamp, _)| decision::candidate(stamp.seconds(), expiry, || live.contains(id)));
    }
    let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
    let mut path = PathBuf::new();
    let mut marker = PathBuf::new();
    let mut touched = Touched::default();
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
        let Some(pack) = packs.as_ref().and_then(|packs| packs.get(slot)) else { continue };
        if directory(&pack_dir)
            && path.parent().is_some_and(directory)
            && Stamp::get(&marker).is_ok_and(|m| m.is_none())
            && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none()
            && stamp.matches(&path)
            && pack.verified_unchanged()
            && let Err(err) = touched.unlink(&path, None)
        {
            crate::maintenance::report(format_args!("warning: cannot remove {}: {err}", path.display()))?;
        }
    }
    touched.finish();
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_odb::{ObjectStore, PackOptions, ReceiveOptions, StoreOptions};

    #[test]
    fn only_empty_unchanged_touched_fanouts() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("fori-fanout-{}", std::process::id()));
        fs::create_dir(&root)?;
        let mut touched = Touched::default();
        for dir in ["aa", "bb", "cc", "dd"] {
            let parent = root.join(dir);
            fs::create_dir(&parent)?;
            let path = parent.join("a".repeat(38));
            if dir == "aa" {
                assert!(touched.unlink(&path, None).is_err());
                continue;
            }
            fs::write(&path, b"test")?;
            touched.unlink(&path, None)?;
        }
        let alias = root.join("alias");
        std::os::unix::fs::symlink(root.join("aa"), &alias)?;
        let peer = root.join("aa/peer");
        fs::write(&peer, b"peer")?;
        assert!(touched.unlink(&alias.join("peer"), None).is_err());
        assert_eq!(fs::read(peer)?, b"peer");
        fs::rename(root.join("bb"), root.join("saved"))?;
        fs::create_dir(root.join("bb"))?;
        fs::write(root.join("cc/new"), b"writer")?;
        touched.finish();
        assert!(root.join("aa").is_dir());
        assert!(root.join("bb").is_dir());
        assert_eq!(fs::read(root.join("cc/new"))?, b"writer");
        assert!(!root.join("dd").exists());
        fs::remove_dir_all(root)
    }

    #[test]
    fn loose_moved_to_pack() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("fori-prune-retry-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("pack"))?;
        let store = ObjectStore::<Sha1>::open(&root, &StoreOptions::default())?;
        let id = store.write(ObjectKind::Blob, b"written during gc")?;
        let mut reader = store.reader();
        let mut path = PathBuf::new();
        crate::prune::loose_path(&root, id, &mut path)?;
        assert_eq!(inspect_candidate(&mut reader, &path, &id, None)?, Some(ObjectKind::Blob));
        let mut pack = Vec::new();
        store.write_pack(&[id], &[], &PackOptions::default(), &mut pack)?;
        fs::remove_file(&path)?;
        assert!(inspect_candidate(&mut reader, &path, &id, None).is_err());
        let other = ObjectStore::<Sha1>::open(&root, &StoreOptions::default())?;
        other.receive_pack(pack.as_slice(), &ReceiveOptions::default())?;
        assert_eq!(inspect_candidate(&mut reader, &path, &id, None)?, None);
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
        assert!(inspect_candidate(&mut reader, &path, &id, None).is_err());
        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
