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
    /// The same file at the same length, whatever its times.
    pub(super) fn same_file(self, other: Self) -> bool {
        (self.device, self.inode, self.len) == (other.device, other.inode, other.len)
    }
    pub(super) fn matches(self, path: &Path) -> bool {
        Self::get(path).is_ok_and(|now| now == Some(self))
    }
    pub(super) fn published_from(self, metadata: &fs::Metadata) -> bool {
        // Publishing a hard link changes ctime, but not mtime or identity.
        let before = Self::from_metadata(metadata);
        self == Self { changed: self.changed, ..before }
    }
    /// The same file, last written at the same time. Renaming changes ctime.
    pub(super) fn renamed(self, now: Self) -> bool {
        self == Self { changed: self.changed, ..now }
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
        if let Some(candidates) = candidates {
            return self.catalog.mark_members(candidates, ids);
        }
        for row in 0..self.catalog.count() {
            ids.insert(self.catalog.id(row)?);
        }
        Ok(())
    }
    pub(super) fn size(&self) -> u64 {
        self.pack.len
    }
    pub(super) fn seconds(&self) -> i64 {
        self.pack.seconds()
    }
    /// The planned bytes are still there. A writer refreshes a pack's time
    /// when it reuses an object in it, which changes no content.
    pub(super) fn same_pack(&self) -> bool {
        Stamp::get(&self.path).is_ok_and(|now| {
            now.is_some_and(|now| now == self.pack || now.same_file(self.pack) && self.ends_as_planned())
        })
    }
    /// The time is unchanged too. It is the age of whatever in this pack
    /// nothing else reaches.
    pub(super) fn same_age(&self) -> bool {
        self.pack.matches(&self.path)
    }
    fn ends_as_planned(&self) -> bool {
        use std::os::unix::fs::FileExt;
        let planned = self.catalog.checksum();
        let planned = planned.as_bytes();
        let mut end = H::Bytes::default();
        self.pack
            .len
            .checked_sub(planned.len() as u64)
            .is_some_and(|at| fs::File::open(&self.path).is_ok_and(|file| file.read_exact_at(end.as_mut(), at).is_ok()))
            && end.as_ref() == planned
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

/// Leave fanouts in place: a writer may already have selected the directory
/// for a publication from a temporary object store, even while it is empty.
pub(super) fn unlink_loose(path: &Path, checked: Option<&fs::Metadata>) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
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
    fs::remove_file(path)
}

/// A loose object moved aside by a collector. Git and fori treat the name as garbage.
const ASIDE: &str = "tmp_obj_fori_gone_";

/// Remove the checked copies of unreachable objects, given in name order,
/// adding to `left` those that stay. A writer can renew a copy at any time, so
/// each is moved aside first, where no writer finds it, and then looked at. One
/// that changed or that a peer took stays.
pub(super) fn retire_loose<H: HashKind>(
    root: &Path,
    batch: &[(Id<H>, Stamp)],
    guard: impl Fn() -> Result<()>,
    left: &mut Vec<Id<H>>,
) -> Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags, open, renameat, statat, unlinkat};
    use rustix::io::Errno;
    let mut path = PathBuf::new();
    let mut aside = String::new();
    // One open fan-out directory for each run of names that begin alike.
    let mut open_dir = None;
    for &(id, stamp) in batch {
        guard()?;
        prune::loose_path(root, id, &mut path)?;
        let failed = |e: Errno| Error::io("prune loose object", &path, e.into());
        let first = id.as_bytes().first().copied();
        let dir = match &open_dir {
            Some((byte, dir)) if *byte == first => dir,
            _ => {
                let parent = path.parent().ok_or_else(|| Error::invalid("missing object directory"))?;
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                match open(parent, flags, Mode::empty()) {
                    // No longer the directory that was listed.
                    Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
                        left.push(id);
                        continue;
                    }
                    result => &open_dir.insert((first, result.map_err(failed)?)).1,
                }
            }
        };
        let hex = id.hex();
        let leaf = hex.as_str().get(2..).ok_or_else(|| Error::invalid("object name"))?;
        aside.clear();
        aside.push_str(ASIDE);
        aside.push_str(leaf);
        let removed = match renameat(dir, leaf, dir, aside.as_str()) {
            Err(Errno::NOENT) => false,
            result => {
                result.map_err(failed)?;
                match statat(dir, aside.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                    Err(Errno::NOENT) => false,
                    moved => prune::race::moved(
                        stamp.renamed(Stamp::from_stat(&moved.map_err(failed)?)),
                        || match unlinkat(dir, aside.as_str(), AtFlags::empty()) {
                            Err(Errno::NOENT) => Ok(false),
                            result => result.map(|()| true),
                        },
                        || put_back(dir, Path::new(&aside), Path::new(leaf)).map(|()| false),
                    )
                    .map_err(failed)?,
                }
            }
        };
        if !removed {
            left.push(id);
        }
    }
    Ok(())
}

/// Give a name back without replacing a copy that a writer made meanwhile.
pub(super) fn put_back(dir: impl std::os::fd::AsFd + Copy, aside: &Path, name: &Path) -> rustix::io::Result<()> {
    use rustix::{fs, io::Errno};
    match crate::effects::claim::rename_new_at(dir, aside, dir, name) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(Errno::EXIST) => fs::unlinkat(dir, aside, fs::AtFlags::empty()),
        // Without a no-replace rename, another copy has the same content.
        Err(Errno::NOTSUP | Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL) => fs::renameat(dir, aside, dir, name),
        Err(e) => Err(e),
    }
}

/// A collector that was stopped between moving an object aside and deciding
/// leaves it there, possibly after a writer has published a reference to it.
/// Give such a file its name back and say which object it is.
pub(super) fn restore<H: HashKind>(reader: &mut Reader<'_, H>, aside: &Path) -> Result<Option<Id<H>>> {
    let (Some(parent), Some(name)) = (aside.parent(), aside.file_name()) else { return Ok(None) };
    let Some(leaf) = name.as_bytes().strip_prefix(ASIDE.as_bytes()) else { return Ok(None) };
    let mut hex = parent.file_name().map_or_else(Vec::new, |name| name.as_bytes().to_vec());
    hex.extend_from_slice(leaf);
    let Some(id) = Id::<H>::from_hex(&hex) else { return Ok(None) };
    let path = parent.join(std::ffi::OsStr::from_bytes(leaf));
    // A damaged copy stays garbage; it must not fail the command.
    if path.symlink_metadata().is_ok() || reader.verify_loose_at(aside, &id, None).is_err() {
        return Ok(None);
    }
    match put_back(rustix::fs::CWD, aside, &path).map_err(io::Error::from) {
        Ok(()) => Ok(Some(id)),
        // A repository that cannot be written can still be read and checked.
        Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem) => Ok(None),
        Err(e) => Err(Error::io("restore loose object", path, e)),
    }
}

pub(super) fn restore_aside<H: HashKind>(ctx: &Context<'_>) -> Result<()> {
    let store = ctx.objects::<H>()?;
    let Some(root) = store.dirs().next() else { return Ok(()) };
    let mut reader = store.reader();
    count_objects::loose_files::<H>(root, |path, id| {
        if id.is_none() {
            restore(&mut reader, path)?;
        }
        Ok(())
    })
}

pub(super) fn duplicates<H: HashKind>(ctx: &mut Context<'_>, dry: bool) -> Result<ExitStatus> {
    duplicates_with(ctx, dry, Vec::<Pack<H>>::new(), None)
}

pub(super) fn duplicates_with<H: HashKind>(
    ctx: &mut Context<'_>,
    dry: bool,
    mut replacements: Vec<Pack<H>>,
    proof: Option<(&prune::CheckedRoots<H>, Id<H>)>,
) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let root = store.dirs().next().ok_or_else(|| Error::invalid("missing object directory"))?;
    let pack_dir = root.join("pack");
    let mut packs =
        (!dry).then(|| inventory(&pack_dir, std::mem::take(&mut replacements), Names::Standard)).transpose()?;
    let mut candidates = Vec::new();
    let mut entries = Vec::new();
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
        for (slot, pack) in packs.iter().flatten().enumerate() {
            let Some(offset) = pack.catalog.find(&id)? else { continue };
            let Some(stamp) = Stamp::get(path)? else { break };
            // A writer may freshen the loose copy even after the last stat.
            // A cruft row cannot record that later use.
            if Stamp::get(&pack.path.with_extension("mtimes"))?.is_some() {
                continue;
            }
            if inspect_candidate(&mut reader, path, &id, None)?.is_some()
                && (!dry || stamp.matches(path) && directory(parent))
            {
                entries.push((slot, offset, id));
                candidates.push((id, stamp, slot));
            }
            break;
        }
        Ok(())
    })?;
    let packs = packs.unwrap_or_default();
    let mut verified = vec![false; packs.len()];
    entries.sort_unstable_by_key(|&(slot, offset, _)| (slot, offset));
    for batch in entries.chunk_by(|a, b| a.0 == b.0) {
        let Some(&(slot, _, _)) = batch.first() else { continue };
        let Some((pack, verified)) = packs.get(slot).zip(verified.get_mut(slot)) else { continue };
        if !pack.unchanged() {
            continue;
        }
        if !matches!(pack.verification, Verification::Full | Verification::RepackOutput) {
            let result = reader.verify_pack_entries(
                &pack.catalog,
                batch.iter().map(|&(_, offset, id)| (offset, id)),
                |metadata| Stamp::from_metadata(metadata).same_file(pack.pack),
            );
            if !pack.unchanged() {
                continue;
            }
            result?;
        }
        *verified = true;
    }
    candidates.retain(|&(_, _, slot)| verified.get(slot) == Some(&true));
    // A concurrent full repack may drop a pack containing a writer's
    // not-yet-referenced object. Keep its fresh loose copy through publication.
    let expiry = prune::expiry(ctx.repo.config.get("gc.pruneexpire").unwrap_or(b"2.weeks.ago")).unwrap_or(0);
    let young = || candidates.iter().filter(|(_, stamp, _)| !stamp.older_than_or_equal(expiry));
    let has_young = young().next().is_some();
    let reused = proof.filter(|&(roots, output)| {
        // Every young copy must be from this run's fully covered ordinary
        // output. Reads for root collection are still fresh and checked.
        has_young
            && young().all(|(_, _, slot)| {
                packs.get(*slot).is_some_and(|pack| {
                    pack.verification == Verification::RepackOutput && pack.catalog.checksum() == output
                })
            })
            && roots.current(ctx, &store).unwrap_or(false)
    });
    let shallow =
        reused.and_then(|(roots, _)| roots.shallow()).map(|stamp| (ctx.repo.layout.common_dir.join("shallow"), stamp));
    if has_young && reused.is_none() {
        let mut live = std::collections::HashSet::new();
        if prune::mark_for_pack(&store, ctx, false, &mut live, !dry, &[], None).is_err() {
            // An incomplete walk cannot prove any young copy redundant.
            live.clear();
        }
        candidates.retain(|(id, stamp, _)| decision::candidate(stamp.seconds(), expiry, || live.contains(id)));
    }
    #[cfg(test)]
    prune::at("proved");
    if dry {
        let base = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
        let mut path = PathBuf::new();
        for (id, _, _) in candidates {
            prune::loose_path(root, id, &mut path)?;
            let display = path.strip_prefix(base).unwrap_or(&path);
            ctx.out.write_all(b"rm -f ").map_err(crate::output_error)?;
            ctx.out
                .write_all(display.as_os_str().as_bytes())
                .and_then(|()| ctx.out.write_all(b"\n"))
                .map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    let remove = |batch: &[(Id<H>, Stamp, usize)]| -> Result<()> {
        let mut path = PathBuf::new();
        let mut marker = PathBuf::new();
        for &(id, stamp, slot) in batch {
            prune::loose_path(root, id, &mut path)?;
            marker.clear();
            marker.push(&path);
            marker.set_extension("keep");
            let Some(pack) = packs.get(slot) else { continue };
            if directory(&pack_dir)
                && Stamp::get(&marker).is_ok_and(|m| m.is_none())
                && Stamp::get(&pack.path.with_extension("mtimes"))?.is_none()
                && stamp.matches(&path)
                && pack.unchanged()
                && (stamp.older_than_or_equal(expiry)
                    || shallow.as_ref().is_none_or(|(path, stamp)| stamp.matches(path)))
                && let Some(parent) = path.parent().and_then(|p| p.symlink_metadata().ok()).filter(fs::Metadata::is_dir)
                && let Err(err) = unlink_loose(&path, Some(&parent))
            {
                crate::maintenance::report(format_args!("warning: cannot remove {}: {err}", path.display()))?;
            }
        }
        Ok(())
    };
    // Keep neighboring fanouts together, but never pin a directory per candidate.
    let workers = if cfg!(target_os = "macos") { fori_core::threads(candidates.len() / 256).min(4) } else { 1 };
    if workers <= 1 {
        remove(&candidates)?;
    } else {
        std::thread::scope(|scope| {
            let jobs = candidates
                .chunks(candidates.len().div_ceil(workers))
                .map(|batch| std::thread::Builder::new().spawn_scoped(scope, || remove(batch)))
                .collect::<io::Result<Vec<_>>>()
                .map_err(|e| Error::io("start loose removal", root, e))?;
            for job in jobs {
                job.join().map_err(|_| Error::invalid("loose removal worker panicked"))??;
            }
            Ok::<_, Error>(())
        })?;
    }
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_odb::{ObjectStore, PackOptions, ReceiveOptions, StoreOptions};

    #[test]
    fn loose_unlink_preserves_the_fanout_and_refuses_a_symlink() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("fori-fanout-{}", std::process::id()));
        fs::create_dir(&root)?;
        let parent = root.join("aa");
        fs::create_dir(&parent)?;
        let path = parent.join("a".repeat(38));
        fs::write(&path, b"test")?;
        unlink_loose(&path, None)?;
        assert!(!path.exists() && parent.is_dir());
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&parent, &alias)?;
        fs::write(&path, b"peer")?;
        assert!(unlink_loose(&alias.join(path.file_name().expect("file name")), None).is_err());
        assert_eq!(fs::read(path)?, b"peer");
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
