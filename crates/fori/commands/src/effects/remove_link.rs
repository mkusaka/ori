//! Removing an unpopulated gitlink also stages the manifest, but never
//! opens a child repository or removes anything inside its worktree.
use super::index::{Action, CheckedIndex, Updates};
use crate::{Context, config, stage::Snapshot, submodule, work_path};
use fori_core::{Error, FileMode, HashKind, Lock, ObjectKind, Result, hash_object};
use fori_odb::ObjectStore;
use fori_work::FileStat;
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
use std::{ffi::OsStr, fs::Permissions, io::Write, os::unix::ffi::OsStrExt};

const MANIFEST: &[u8] = b".gitmodules";

type Original = Option<(Vec<u8>, Permissions)>;

pub(crate) struct Removal {
    name: Vec<u8>,
    directory: Option<FileStat>,
    original: Original,
    replacement: Option<Vec<u8>>,
}

fn directory(ctx: &Context<'_>, name: &[u8], section: Option<&[u8]>) -> Result<Option<FileStat>> {
    let root = ctx.root()?;
    let p = work_path::parent(root, name)?;
    let stat = match fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => FileStat::from(stat),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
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
    let entries = Dir::new(fd).map_err(|e| Error::io("open submodule", p.leaf, e.into()))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("read submodule", p.leaf, e.into()))?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Err(Error::unsupported("rm populated submodule"));
        }
    }
    Ok(Some(stat))
}

impl Removal {
    pub(crate) fn plan<H: HashKind>(
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        name: &[u8],
        edits: &mut Updates<H>,
    ) -> Result<Self> {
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
            if let Some(section) = section.as_deref() {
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
        let directory = directory(ctx, name, section.as_deref())?;
        Ok(Self { name: name.to_vec(), directory, original, replacement })
    }

    pub(crate) fn publish<H: HashKind>(
        self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        checked: CheckedIndex<H>,
    ) -> Result<()> {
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
            if now != self.directory {
                return Err(Error::invalid("submodule changed during removal"));
            }
            if now.is_some() {
                fs::unlinkat(&p.dir, p.leaf, AtFlags::REMOVEDIR)
                    .map_err(|e| Error::io("remove directory", p.leaf, e.into()))?;
            }
            let Some(lock) = lock else { return Ok(Vec::new()) };
            lock.commit()?;
            let stat = fs::lstat(&path).map_err(|e| Error::io("inspect", &path, e.into()))?;
            Ok(vec![(MANIFEST.to_vec(), FileStat::from(stat).stat)])
        })
    }
}
