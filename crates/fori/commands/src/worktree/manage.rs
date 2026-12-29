use super::{Context, Error, ExitStatus, HashKind, Registration, Result, fs, read, registrations};
use crate::{effects::index, stage::Snapshot};
use fori_core::{FileMode, Lock, ObjectKind, hash_object};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn lookup<'a>(ctx: &Context<'_>, trees: &'a [Registration], name: &OsStr) -> Result<&'a Registration> {
    let mut matches = trees.iter().filter(|wt| wt.root.ends_with(name));
    if let Some(wt) = matches.next()
        && matches.next().is_none()
    {
        return Ok(wt);
    }
    let full = ctx.cwd.join(name);
    let absolute = match full.canonicalize() {
        Ok(p) => p,
        Err(_) => full
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .zip(full.file_name())
            .map(|(dir, file)| dir.join(file))
            .unwrap_or(full),
    };
    trees
        .iter()
        .find(|wt| wt.root == absolute)
        .ok_or_else(|| Error::invalid(format!("'{}' is not a working tree", name.to_string_lossy())))
}
fn exists(path: &Path) -> Result<bool> {
    path.try_exists().map_err(|e| Error::io("inspect worktree", path, e))
}
fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|e| Error::io("resolve worktree", path, e))
}
fn linked_dir(root: &Path) -> Result<PathBuf> {
    let file = root.join(".git");
    if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Error::invalid("expected worktree gitfile"));
    }
    let data = read(&file)?.ok_or_else(|| Error::invalid("missing worktree gitfile"))?;
    let dir = data.strip_prefix(b"gitdir: ").ok_or_else(|| Error::invalid("invalid worktree gitfile"))?;
    canonical(&root.join(OsStr::from_bytes(dir)))
}
fn write_pointer(dir: &Path, root: &Path) -> Result<()> {
    let file = dir.join("gitdir");
    let mut lock = Lock::take(&file, FileMode::Normal)?;
    lock.file_mut()
        .write_all(&[root.as_os_str().as_bytes(), b"/.git\n"].concat())
        .map_err(|e| Error::io("write worktree link", &file, e))?;
    lock.commit()
}
pub(super) fn erase(dir: &Path) -> Result<()> {
    if canonical(dir)? != dir {
        return Err(Error::invalid("unsafe worktree registration"));
    }
    fs::remove_dir_all(dir).map_err(|e| Error::io("remove worktree registration", dir, e))?;
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(())
}
fn dirty<H: HashKind>(ctx: &Context<'_>, wt: &Registration) -> Result<bool> {
    let repo = fori_repo::Repository::discover(&wt.root, &ctx.overrides)?;
    if repo.layout.git_dir != wt.dir || repo.layout.worktree.as_ref() != Some(&wt.root) {
        return Err(Error::invalid("worktree registration changed"));
    }
    let snapshot = Snapshot::<H>::read(&repo.layout.index_file)?;
    let image = &snapshot.index;
    if image.conflicts().len() != 0 {
        return Ok(true);
    }
    let objects = ctx.objects::<H>()?;
    let head = crate::revision::head::<H>(&repo.layout)?.id;
    let tree = head.map(|id| crate::revision::tree(&objects, id, &mut Vec::new())).transpose()?;
    let leaves = crate::restore::Leaves::read(&crate::stage::Store(&objects), tree)?;
    let scan = fori_work::scan(&repo, image, fori_work::Untracked::Normal)?;
    if !scan.untracked.is_empty() {
        return Ok(true);
    }
    let mut cleaner = fori_work::Cleaner::with_blobs(&repo, image, |id, data| {
        objects.read(id, data)?;
        Ok(())
    })?;
    let mut data = Vec::new();
    let policy = repo.policies()?.stat;
    for (n, slot) in image.slots().enumerate() {
        let e = image.entry(slot)?;
        if !leaves.get(n)?.is_some_and(|(path, item)| path == e.path && item.id == e.id && item.mode == e.mode)
            || e.mode == 0o160000
            || e.flags.skip_worktree
            || e.flags.intent_to_add
        {
            return Ok(true);
        }
        let Some(file) = cleaner.stat(e.path)? else { return Ok(true) };
        if index::mode(&file, Some(e.mode), policy)? != e.mode {
            return Ok(true);
        }
        data.clear();
        cleaner.read(e.path, &file, &mut data)?;
        if hash_object::<H>(ObjectKind::Blob, &data)? != e.id {
            return Ok(true);
        }
    }
    Ok(leaves.get(image.len())?.is_some())
}
pub(super) fn run<H: HashKind>(ctx: &Context<'_>, cmd: &[u8], args: &[OsString]) -> Result<ExitStatus> {
    if ctx.repo.config.boolean("worktree.userelativepaths", false)? {
        return Err(Error::unsupported("relative worktree links"));
    }
    let trees = registrations(ctx)?;
    if cmd == b"prune" {
        let dry = match args {
            [] => false,
            [arg] if arg == "-n" || arg == "--dry-run" => true,
            _ => return Err(Error::unsupported("worktree prune option")),
        };
        for wt in trees.iter().filter(|wt| !wt.main) {
            if !exists(&wt.dir.join("locked"))? && !exists(&wt.root.join(".git"))? {
                if dry {
                    eprintln!(
                        "Removing worktrees/{}: gitdir file points to non-existent location",
                        wt.dir.file_name().unwrap_or_default().to_string_lossy()
                    );
                } else {
                    erase(&wt.dir)?;
                }
            }
        }
        return Ok(ExitStatus::Success);
    }
    if cmd == b"repair" {
        let mut changes = Vec::new();
        for arg in args {
            if arg.as_bytes().starts_with(b"-") {
                return Err(Error::unsupported("worktree repair option"));
            }
            let root = canonical(&ctx.cwd.join(arg))?;
            let dir = linked_dir(&root)?;
            let wt = trees
                .iter()
                .find(|wt| !wt.main && wt.dir == dir)
                .ok_or_else(|| Error::invalid("not a linked worktree"))?;
            if wt.root != root {
                changes.push((dir, root));
            }
        }
        // A main worktree move leaves linked roots in place but their
        // gitfiles still name the former common directory. Do not overwrite
        // an unrelated registration, even if the worktree id is the same.
        let mut gitfiles = Vec::new();
        for wt in trees.iter().filter(|wt| !wt.main) {
            let file = wt.root.join(".git");
            if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
                continue;
            }
            let Some(data) = read(&file)? else { continue };
            let Some(link) = data.strip_prefix(b"gitdir: ") else { continue };
            let old = wt.root.join(OsStr::from_bytes(link));
            if old == wt.dir || old.canonicalize().is_ok_and(|p| p == wt.dir) {
                continue;
            }
            if exists(&old)?
                || old.file_name() != wt.dir.file_name()
                || old.parent().and_then(Path::file_name) != Some(OsStr::new("worktrees"))
                || canonical(&wt.root)? != wt.root
                || canonical(&wt.dir)? != wt.dir
            {
                return Err(Error::invalid("unrelated worktree gitfile"));
            }
            gitfiles.push((file, &wt.dir, data));
        }
        for (file, dir, previous) in gitfiles {
            let mut lock = Lock::take(&file, FileMode::Normal)?;
            if read(&file)?.as_ref() != Some(&previous) {
                return Err(Error::invalid("worktree gitfile changed"));
            }
            lock.file_mut()
                .write_all(&[b"gitdir: ".as_slice(), dir.as_os_str().as_bytes(), b"\n"].concat())
                .map_err(|e| Error::io("repair worktree link", &file, e))?;
            lock.commit()?;
            eprintln!("repair: .git file broken: {}", file.display());
        }
        for (dir, root) in changes {
            write_pointer(&dir, &root)?;
            eprintln!("repair: gitdir incorrect: {}/gitdir", dir.display());
        }
        return Ok(ExitStatus::Success);
    }
    let mut force = 0;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_bytes() {
            b"-f" | b"--force" => force += 1,
            b"-ff" => force += 2,
            s if s.starts_with(b"-") => return Err(Error::unsupported("worktree option")),
            _ => names.push(arg),
        }
    }
    let (src, dest) = match (cmd, names.as_slice()) {
        (b"remove", [src]) => (*src, None),
        (b"move", [src, dest]) => (*src, Some(*dest)),
        _ => return Ok(ExitStatus::Usage),
    };
    let wt = lookup(ctx, &trees, src)?;
    if wt.main || ctx.cwd.starts_with(&wt.root) || ctx.repo.layout.common_dir.starts_with(&wt.root) {
        return Err(Error::invalid("cannot move or remove this working tree"));
    }
    if force < 2 && exists(&wt.dir.join("locked"))? {
        return Err(Error::invalid("working tree is locked"));
    }
    if !exists(&wt.root)? && dest.is_none() {
        erase(&wt.dir)?;
        return Ok(ExitStatus::Success);
    }
    if canonical(&wt.root)? != wt.root || linked_dir(&wt.root)? != wt.dir || canonical(&wt.dir)? != wt.dir {
        return Err(Error::invalid("invalid linked worktree"));
    }
    if exists(&wt.dir.join("modules"))? {
        return Err(Error::unsupported("worktree with submodules"));
    }
    if let Some(dest) = dest {
        let mut target = ctx.cwd.join(dest);
        if target.is_dir() {
            target.push(wt.root.file_name().ok_or_else(|| Error::invalid("worktree name"))?);
        }
        if target.symlink_metadata().is_ok() {
            return Err(Error::invalid("destination already exists"));
        }
        fs::rename(&wt.root, &target).map_err(|e| Error::io("move worktree", &target, e))?;
        write_pointer(&wt.dir, &canonical(&target)?)?;
    } else {
        if force == 0 && dirty::<H>(ctx, wt)? {
            return Err(Error::invalid(format!(
                "'{}' contains modified or untracked files, use --force to delete it",
                src.to_string_lossy()
            )));
        }
        fs::remove_dir_all(&wt.root).map_err(|e| Error::io("remove worktree", &wt.root, e))?;
        erase(&wt.dir)?;
    }
    Ok(ExitStatus::Success)
}
