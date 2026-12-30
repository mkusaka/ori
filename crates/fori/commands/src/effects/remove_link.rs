//! Remove only inventoried worktree entries. The repository must be outside
//! the directory before the gitfile can be unlinked.
use super::clean::{Contents, Scope};
use super::index::{Action, CheckedIndex, Updates};
use crate::submodule::children;
use crate::{Context, config, stage::Snapshot, submodule, work_path};
use fori_core::{Error, FileMode, HashKind, Lock, ObjectKind, Result, hash_object};
use fori_odb::ObjectStore;
use fori_work::FileStat;
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use std::{ffi::OsStr, fs::Permissions, io::Write, os::unix::ffi::OsStrExt};

const MANIFEST: &[u8] = b".gitmodules";

type Original = Option<(Vec<u8>, Permissions)>;

pub(crate) struct Removal<H: HashKind> {
    name: Vec<u8>,
    directory: Directory<H>,
    original: Original,
    replacement: Option<Vec<u8>>,
    remove_manifest: Option<FileStat>,
}

#[derive(Default)]
struct Directory<H: HashKind> {
    stat: Option<FileStat>,
    populated: Option<Populated<H>>,
}

struct Populated<H: HashKind> {
    fd: rustix::fd::OwnedFd,
    contents: Contents,
    absorb: Option<children::Absorb>,
    admin: std::path::PathBuf,
    nested: Vec<(Vec<u8>, Populated<H>)>,
    clean: Option<(fori_index::Image<H>, Vec<u32>)>,
    guard: Option<Lock>,
    relocated_index: Option<Vec<u8>>,
}

impl<H: HashKind> Populated<H> {
    fn clear(self, dir: &std::path::Path) -> Result<()> {
        if let Some(plan) = self.absorb {
            plan.apply()?;
        }
        // An embedded index.lock cannot move with the repository: its cleanup
        // path would be stale. Lock and revalidate it immediately after absorption.
        let guard = if let Some(before) = self.relocated_index {
            let path = self.admin.join("index");
            let lock = Lock::take(&path, FileMode::Private)?;
            if std::fs::read(&path).map_err(|e| Error::io("read", &path, e))? != before {
                return Err(Error::invalid(format!(
                    "submodule index changed; worktree retained at {}, repository at {}",
                    dir.display(),
                    self.admin.display()
                )));
            }
            Some(lock)
        } else {
            self.guard
        };
        let gitfile = || {
            fs::statat(&self.fd, ".git", AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| Error::io("inspect gitfile", dir, e.into()))
        };
        let pointer = gitfile()?;
        if fori_repo::Repository::resolve_child_git_dir(dir)?.as_ref() != Some(&self.admin)
            || fs::FileType::from_raw_mode(pointer.st_mode) != fs::FileType::RegularFile
        {
            return Err(Error::invalid("submodule repository not safely relocated"));
        }
        let mut children: Vec<_> = self.nested.into_iter().map(Some).collect();
        self.contents.clear_submodule(&self.fd, &mut |slot, fd| {
            let (path, child) = children
                .get_mut(slot)
                .and_then(Option::take)
                .ok_or_else(|| Error::invalid("missing nested submodule"))?;
            let name = OsStr::from_bytes(&path);
            let expected = fs::fstat(&child.fd).map_err(|e| Error::io("inspect", name, e.into()))?;
            let now = fs::fstat(fd).map_err(|e| Error::io("inspect", name, e.into()))?;
            if (expected.st_dev, expected.st_ino) != (now.st_dev, now.st_ino) {
                return Err(Error::invalid("nested submodule changed"));
            }
            child.clear(&dir.join(name))
        })?;
        if children.iter().any(Option::is_some) {
            return Err(Error::invalid("nested submodule disappeared"));
        }
        if FileStat::from(gitfile()?) != FileStat::from(pointer) {
            return Err(Error::invalid("gitfile changed during removal"));
        }
        if let Err(e) = fs::unlinkat(&self.fd, ".git", AtFlags::empty()) {
            let error = Error::io("remove gitfile", dir, e.into());
            if let Some((index, modes)) = self.clean {
                let restore = || {
                    if FileStat::from(gitfile()?) != FileStat::from(pointer)
                        || fori_repo::Repository::resolve_child_git_dir(dir)?.as_ref() != Some(&self.admin)
                    {
                        return Err(Error::invalid("gitfile changed after failed removal"));
                    }
                    restore_clean(&self.fd, &self.admin, &index, &modes)
                };
                if let Err(failure) = restore() {
                    eprintln!("warning: could not restore submodule worktree: {failure}");
                }
            }
            return Err(error);
        }
        if let Some(lock) = guard {
            super::submodule::unlock(lock)?;
        }
        Ok(())
    }
}

// Only unforced, raw-blob-verified paths qualify. Never overwrite a concurrent checkout.
fn restore_clean<H: HashKind>(
    root: &rustix::fd::OwnedFd,
    admin: &std::path::Path,
    index: &fori_index::Image<H>,
    modes: &[u32],
) -> Result<()> {
    use std::{os::unix::fs::PermissionsExt, path::Path};
    let objects = ObjectStore::<H>::open(admin.join("objects"), &Default::default())?;
    let mut created = std::collections::BTreeMap::new();
    let mut data = Vec::new();
    let mut collision = false;
    let mut modes = modes.iter();
    for slot in index.slots() {
        let item = index.entry(slot)?;
        if item.mode == 0o160000 {
            continue;
        }
        let mode = *modes.next().ok_or_else(|| Error::invalid("missing submodule file mode"))?;
        fori_core::RepoPath::new(item.path)?;
        let name = Path::new(OsStr::from_bytes(item.path));
        let io = |e: rustix::io::Errno| Error::io("restore", name, e.into());
        let mut dir = rustix::io::dup(root).map_err(io)?;
        let mut components = name.iter();
        let leaf = components.next_back().ok_or_else(|| Error::invalid("empty submodule path"))?;
        let mut prefix = std::path::PathBuf::new();
        for part in components {
            prefix.push(part);
            if !created.contains_key(&prefix) {
                fs::mkdirat(&dir, part, Mode::from_raw_mode(0o700)).map_err(io)?;
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
            dir = fs::openat(&dir, part, flags, Mode::empty()).map_err(io)?;
            let st = fs::fstat(&dir).map_err(io)?;
            let id = (st.st_dev, st.st_ino);
            if *created.entry(prefix.clone()).or_insert(id) != id {
                return Err(Error::invalid("submodule recovery directory changed"));
            }
        }
        if objects.read(&item.id, &mut data)? != ObjectKind::Blob || hash_object(ObjectKind::Blob, &data)? != item.id {
            return Err(Error::invalid("changed submodule recovery blob"));
        }
        let mut temp = fori_core::TempFile::new(admin, FileMode::Private)?;
        temp.write_all(&data).map_err(|e| Error::io("restore", name, e))?;
        temp.file().set_permissions(Permissions::from_mode(mode)).map_err(|e| Error::io("chmod", name, e))?;
        let stamp =
            crate::prune_packed::Stamp::from_metadata(&temp.file().metadata().map_err(|e| Error::io("stat", name, e))?);
        let draft = temp.close()?;
        if !stamp.matches(draft.path()) {
            return Err(Error::invalid("submodule recovery draft changed"));
        }
        match super::claim::move_new_at(fs::CWD, draft.path(), &dir, Path::new(leaf)) {
            Ok(()) => draft.keep(),
            Err(rustix::io::Errno::EXIST) => collision = true,
            Err(e) => return Err(io(e)),
        }
    }
    if collision {
        return Err(Error::invalid("submodule recovery kept concurrent files"));
    }
    Ok(())
}

fn directory<H: HashKind>(
    ctx: &Context<'_>,
    entry: fori_index::Entry<'_, H>,
    force: bool,
    section: Option<&[u8]>,
    layout: &fori_repo::Layout,
    depth: usize,
) -> Result<Option<Directory<H>>> {
    if depth >= 32 {
        return Err(Error::unsupported("deep submodule removal"));
    }
    let name = entry.path;
    let root = ctx.root()?;
    let p = work_path::parent(root, name)?;
    let stat = match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => FileStat::from(stat),
        Err(rustix::io::Errno::NOENT) => return Ok(Some(Directory::default())),
        Err(e) => return Err(Error::io("inspect submodule", p.leaf, e.into())),
    };
    if stat.mode & 0o170000 != 0o040000 {
        return Err(Error::unsupported("gitlink replaced by non-directory"));
    }
    let fd = fs::openat(
        &p.dir,
        p.leaf,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|e| Error::io("open submodule", p.leaf, e.into()))?;
    // Even -f must not overwrite the existing repository when absorption
    // of an embedded git directory would collide with its destination.
    if let Some(module) = section.and_then(|key| key.strip_prefix(b"submodule."))
        && fs::statat(&fd, ".git", AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|st| fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Directory)
    {
        let destination = ctx.repo.layout.git_dir.join("modules").join(OsStr::from_bytes(module));
        if destination.join("HEAD").is_file() {
            let source = root.join(OsStr::from_bytes(name)).join(".git");
            return Err(Error::invalid(format!(
                "could not migrate git directory from '{}' to '{}'",
                source.display(),
                destination.display()
            )));
        }
    }
    let entries = Dir::read_from(&fd).map_err(|e| Error::io("open submodule", p.leaf, e.into()))?;
    for row in entries {
        let row = row.map_err(|e| Error::io("read submodule", p.leaf, e.into()))?;
        if matches!(row.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        let module = section.and_then(|key| key.strip_prefix(b"submodule."));
        let repo = children::removal(ctx, name, module)?;
        let dir = root.join(OsStr::from_bytes(name));
        let (absorb, admin) = if repo.layout.git_dir == dir.join(".git") {
            let module = module.ok_or_else(|| Error::unsupported("rm unmapped embedded submodule"))?;
            if entry.stage != 0 || ctx.repo.config.pathspec_defaults.icase()? {
                return Err(Error::unsupported("rm ambiguous embedded gitlink"));
            }
            (
                Some(children::absorb(ctx, name)?),
                ctx.repo.layout.git_dir.join("modules").join(OsStr::from_bytes(module)),
            )
        } else {
            (None, repo.layout.git_dir.clone())
        };
        let index_path = &repo.layout.index_file;
        let guard = if absorb.is_none() {
            Some(Lock::take(index_path, FileMode::Private)?)
        } else {
            if index_path.with_file_name("index.lock").try_exists().map_err(|e| Error::io("inspect", index_path, e))? {
                return Err(Error::invalid(format!("submodule index locked: {}", index_path.display())));
            }
            None
        };
        let image = Snapshot::<H>::read(index_path)?;
        let relocated_index = absorb.as_ref().map(|_| image.index.original_bytes().to_vec());
        let mut sink = std::io::sink();
        let child = children::context(repo, dir, &[], &mut sink);
        let mut nested = Vec::new();
        for slot in image.index.slots() {
            let item = image.index.entry(slot)?;
            if item.mode != 0o160000 {
                continue;
            }
            if item.stage != 0 || absorb.is_some() {
                return Err(Error::unsupported("complex nested submodule removal"));
            }
            let (bytes, _) = submodule::manifest_contents(child.root()?)?
                .ok_or_else(|| Error::unsupported("missing child manifest"))?;
            let key = submodule::manifest_section(&bytes, item.path)?
                .ok_or_else(|| Error::unsupported("missing child mapping"))?;
            let Some(plan) = directory(&child, item, force, Some(&key), layout, depth + 1)? else {
                return Ok(None);
            };
            if let Some(plan) = plan.populated {
                nested.push((item.path.to_vec(), plan));
            }
        }
        let names: Vec<_> = nested.iter().map(|(name, _)| name.as_slice()).collect();
        let contents = Contents::inspect(layout, &fd, Scope::Submodule(&names))?
            .ok_or_else(|| Error::unsupported("rm nested or special submodule contents"))?;
        if contents.links().next().is_some() {
            return Err(Error::unsupported("rm hardlinked submodule files"));
        }
        let mut modes = Vec::new();
        if !force {
            if crate::revision::head::<H>(&child.repo.layout)?.id != Some(entry.id) {
                return Ok(None);
            }
            let objects = child.objects::<H>()?;
            let mut data = Vec::new();
            let tree = crate::revision::tree(&objects, entry.id, &mut data)?;
            if !fori_diff::merge::staged_paths(&crate::stage::Store(&objects), tree, &image.index)?.is_empty()
                || !fori_work::scan(&child.repo, &image.index, fori_work::Untracked::Unfiltered)?.untracked.is_empty()
            {
                return Ok(None);
            }
            let mut cleaner = fori_work::Cleaner::new(&child.repo, &image.index)?;
            for slot in image.index.slots() {
                let item = image.index.entry(slot)?;
                if item.mode == 0o160000 {
                    continue;
                }
                if !matches!(item.mode, 0o100644 | 0o100755)
                    || item.flags.skip_worktree
                    || item.flags.intent_to_add
                    || item.stage != 0
                {
                    return Err(Error::unsupported("rm special child index"));
                }
                let Some(actual) = cleaner.read_raw_stat(item.path, &mut data)? else {
                    return Ok(None);
                };
                modes.push(actual.mode & 0o777);
                if actual.mode & 0o170000 != 0o100000
                    || (actual.mode & 0o100 != 0) != (item.mode == 0o100755)
                    || hash_object::<H>(ObjectKind::Blob, &data)? != item.id
                {
                    return Ok(None);
                }
            }
        }
        let clean = (!force && nested.is_empty()).then_some((image.index, modes));
        return Ok(Some(Directory {
            stat: Some(stat),
            populated: Some(Populated { fd, contents, absorb, admin, nested, guard, relocated_index, clean }),
        }));
    }
    Ok(Some(Directory { stat: Some(stat), populated: None }))
}

impl<H: HashKind> Removal<H> {
    /// None means local changes; let rm report these with its ordinary advice.
    pub(crate) fn plan(
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        target: fori_index::Entry<'_, H>,
        force: bool,
        remove_manifest: Option<FileStat>,
        edits: &mut Updates<H>,
    ) -> Result<Option<Self>> {
        let name = target.path;
        let root = ctx.root()?;
        let original = submodule::manifest_contents(root)?;
        let section =
            original.as_ref().map(|(bytes, _)| submodule::manifest_section(bytes, name)).transpose()?.flatten();
        let mut replacement = None;
        if let Some((bytes, _)) = &original {
            let entry = base
                .index
                .cursor()
                .get(MANIFEST, 0)?
                .ok_or_else(|| Error::unsupported("untracked or unmerged .gitmodules"))?;
            if !matches!(entry.mode, 0o100644 | 0o100755)
                || entry.flags.skip_worktree
                || entry.flags.intent_to_add
                || entry.flags.assume_valid
            {
                return Err(Error::unsupported("special .gitmodules index entry"));
            }
            if hash_object(ObjectKind::Blob, bytes)? != entry.id {
                return Err(Error::invalid("please stage your changes to .gitmodules or stash them to proceed"));
            }
            if remove_manifest.is_none()
                && let Some(section) = section.as_deref()
            {
                let mut after = Vec::new();
                let request = config::Request::Section { old: section, new: None };
                if !matches!(config::edit::rewrite(bytes, request, &mut after)?, config::Outcome::Changed) {
                    return Err(Error::invalid("missing submodule section"));
                }
                let id = hash_object(ObjectKind::Blob, &after)?;
                edits.push(MANIFEST, Action::Stage(0, id, entry.mode, Default::default(), Default::default()));
                replacement = Some(after);
            }
        }
        let directory = directory(ctx, target, force, section.as_deref(), &ctx.repo.layout, 0)?;
        Ok(directory.map(|directory| Self { name: name.to_vec(), directory, original, replacement, remove_manifest }))
    }

    pub(crate) fn publish(self, ctx: &Context<'_>, store: &ObjectStore<H>, checked: CheckedIndex<H>) -> Result<()> {
        let root = ctx.root()?;
        let path = root.join(".gitmodules");
        checked.publish_paths(ctx, || {
            let mut lock = self.replacement.as_ref().map(|_| Lock::take(&path, FileMode::Normal)).transpose()?;
            if submodule::manifest_contents(root)? != self.original {
                return Err(Error::invalid(".gitmodules changed during removal"));
            }
            if let (Some(file), Some(data), Some((_, mode))) = (&mut lock, &self.replacement, &self.original) {
                file.file().set_permissions(mode.clone()).map_err(|e| Error::io("chmod", &path, e))?;
                file.write_all(data).map_err(|e| Error::io("write", &path, e))?;
                store.write(ObjectKind::Blob, data)?;
            }
            let p = work_path::parent(root, &self.name)?;
            let now = match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Some(FileStat::from(stat)),
                Err(rustix::io::Errno::NOENT) => None,
                Err(e) => return Err(Error::io("inspect submodule", p.leaf, e.into())),
            };
            if now != self.directory.stat {
                return Err(Error::invalid("submodule changed during removal"));
            }
            if let Some(child) = self.directory.populated {
                let dir = root.join(OsStr::from_bytes(&self.name));
                let admin = child.admin.clone();
                child.clear(&dir).map_err(|err| {
                    Error::invalid(format!(
                        "{err}; inspect worktree {} and repository {}",
                        dir.display(),
                        admin.display()
                    ))
                })?;
                if self.original.is_some() && self.replacement.is_none() && self.remove_manifest.is_none() {
                    eprintln!(
                        "warning: Could not find section in .gitmodules where path={}",
                        String::from_utf8_lossy(&self.name)
                    );
                }
            }
            if now.is_some() {
                fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR)
                    .map_err(|e| Error::io("remove directory", p.leaf, e.into()))?;
            }
            if let Some(stat) = self.remove_manifest {
                work_path::remove(root, MANIFEST, stat, &ctx.repo.layout.prefix)?;
            }
            let Some(lock) = lock else { return Ok(Vec::new()) };
            lock.commit()?;
            let stat = fs::lstat(&path).map_err(|e| Error::io("inspect", &path, e.into()))?;
            Ok(vec![(MANIFEST.to_vec(), FileStat::from(stat).stat)])
        })
    }
}
