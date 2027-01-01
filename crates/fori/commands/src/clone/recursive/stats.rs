//! Revalidate cache stats for leaves moved out of a private checkout.
use crate::{
    Context,
    effects::index::{Action, LockedIndex, Updates},
};
use fori_core::{Error, HashKind, ObjectDigest, Result};
use fori_repo::Repository;
use fori_work::FileStat;
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, Stat};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn same(a: Stat, b: Stat) -> bool {
    (a.st_dev, a.st_ino, a.st_size, FileStat::from(a)) == (b.st_dev, b.st_ino, b.st_size, FileStat::from(b))
}

pub(super) fn refresh<H: HashKind>(root: &Path, overrides: &[OsString], dest: &File, names: &[PathBuf]) -> Result<()> {
    let root = root.canonicalize().map_err(|e| Error::io("resolve staging directory", root, e))?;
    let repo = Repository::discover_child(&root, overrides)?;
    if repo.layout.git_dir != root.join(".git") || repo.layout.index_file != repo.layout.git_dir.join("index") {
        return Err(Error::invalid("clone index path changed"));
    }
    if !repo.layout.index_file.try_exists().map_err(|e| Error::io("inspect", &repo.layout.index_file, e))? {
        return Ok(());
    }
    let ctx = Context {
        repo,
        cwd: root,
        out: &mut io::sink(),
        optional_locks: true,
        overrides: overrides.to_vec(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    let locked = LockedIndex::<H>::take(&ctx)?;
    let base = locked.base();
    let mut updates = Updates::for_image(base);
    let mut cursor = base.index.cursor();
    let mut proved = Vec::new();
    let mut buf = [0; 8192];
    let policy = crate::working::policy(&ctx)?;
    let stat = |path: &Path| fs::statat(dest, path, AtFlags::SYMLINK_NOFOLLOW);
    for name in names {
        let path = name.as_os_str().as_bytes();
        let Some(entry) = cursor.get(path, 0)? else { continue };
        let Ok(before) = stat(name) else { continue };
        let observed = FileStat::from(before);
        let mut cached = entry.stat;
        cached.ctime = observed.stat.ctime;
        if cached != observed.stat
            || entry.stat == observed.stat
            || crate::working::mode(&observed, Some(entry.mode), policy)? != entry.mode
        {
            continue;
        }
        let kind = FileType::from_raw_mode(before.st_mode);
        let read_error = |error| Error::io("read moved checkout file", name, error);
        let mut digest = H::Object::default();
        if kind == FileType::RegularFile {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let Ok(fd) = fs::openat(dest, name, flags, Mode::empty()) else { continue };
            if !fs::fstat(&fd).is_ok_and(|s| same(before, s)) {
                continue;
            }
            digest.update(format!("blob {}\0", before.st_size).as_bytes());
            let mut file = File::from(fd).take(before.st_size as u64);
            while file.limit() != 0 {
                let n = file.read(&mut buf).map_err(read_error)?;
                if n == 0 {
                    break;
                }
                digest.update(&buf[..n]);
            }
            if file.limit() != 0 || !fs::fstat(file.get_ref()).is_ok_and(|s| same(before, s)) {
                continue;
            }
        } else if kind == FileType::Symlink {
            let Ok(link) = fs::readlinkat(dest, name, Vec::new()) else { continue };
            digest.update(format!("blob {}\0", link.as_bytes().len()).as_bytes());
            digest.update(link.as_bytes());
        } else {
            continue;
        }
        // Do not start a clean filter again just to fix ctime. If the on-disk
        // representation is not the staged blob, leave its cached stat stale.
        if digest.finish()? == entry.id && stat(name).is_ok_and(|s| same(before, s)) {
            updates.push(path, Action::Refresh(observed.stat));
            proved.push((name.as_os_str(), before));
        }
    }
    locked.check_observed(&ctx, updates)?.publish_clone_stats(&ctx, || {
        for (name, expected) in proved {
            if !stat(Path::new(name)).is_ok_and(|s| same(expected, s)) {
                return Err(Error::invalid(format!(
                    "clone file '{}' changed during stat refresh",
                    OsStr::to_string_lossy(name)
                )));
            }
        }
        Ok(())
    })
}
