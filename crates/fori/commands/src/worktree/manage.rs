use super::add::{pin, unchanged};
use super::{Context, Error, ExitStatus, HashKind, Registration, Result, fs, read, registrations};
use crate::stage::Snapshot;
use fori_core::{FileMode, Lock};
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
// Both add and move must check the final destination, not just whether a
// directory exists on disk. A missing worktree still owns its registration.
pub(super) struct Candidate<'a> {
    existing: Option<fs::Metadata>,
    stale: Option<(&'a Registration, fs::File)>,
    force: u8,
}

impl<'a> Candidate<'a> {
    pub(super) fn check(ctx: &Context<'_>, trees: &'a [Registration], path: &Path, force: u8) -> Result<Self> {
        let existing = match path.symlink_metadata() {
            Ok(meta)
                if meta.is_dir()
                    && fs::read_dir(path).map_err(|e| Error::io("inspect worktree", path, e))?.next().is_none() =>
            {
                Some(meta)
            }
            Ok(_) => return Err(Error::invalid(format!("'{}' already exists", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("inspect worktree", path, e)),
        };
        let root = super::resolve_root(path)?;
        let mut matches = trees.iter().filter(|wt| wt.root == root);
        let stale = if let Some(wt) = matches.next() {
            if wt.main
                || force == 0
                || matches.next().is_some()
                || (force < 2 && read(&wt.dir.join("locked"))?.is_some())
            {
                return Err(Error::invalid("worktree path is already registered"));
            }
            if wt.dir == ctx.repo.layout.git_dir || canonical(&wt.dir)? != wt.dir {
                return Err(Error::invalid("unsafe worktree registration"));
            }
            Some((wt, pin(&wt.dir)?))
        } else {
            None
        };
        Ok(Self { existing, stale, force })
    }

    pub(super) fn clear(self) -> Result<Option<fs::Metadata>> {
        let Some((wt, registration)) = self.stale else { return Ok(self.existing) };
        let link = wt.root.join(".git");
        let previous = read(&wt.dir.join("gitdir"))?.ok_or_else(|| Error::invalid("missing worktree link"))?;
        if !unchanged(&wt.dir, &registration)
            || !link.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || (self.force < 2 && read(&wt.dir.join("locked"))?.is_some())
            || (previous != link.as_os_str().as_bytes() && previous != crate::rev_parse::relative(&wt.dir, &link))
        {
            return Err(Error::invalid("worktree registration changed"));
        }
        erase(&wt.dir)?;
        Ok(self.existing)
    }
}

// Only the presence of porcelain output matters. Status must still finish
// its optional index refresh and post-index-change hook on a dirty tree.
#[derive(Default)]
struct Porcelain(bool);
impl Write for Porcelain {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 |= !bytes.is_empty();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn dirty(ctx: &Context<'_>, wt: &Registration) -> Result<bool> {
    let gitfile = wt.root.join(".git");
    let repo = fori_repo::Repository::discover_with(
        &wt.root,
        &fori_repo::DiscoverOptions { git_dir: Some(&gitfile), worktree: Some(&wt.root), overrides: &ctx.overrides },
    )?;
    if repo.layout.git_dir != wt.dir || repo.layout.worktree.as_ref() != Some(&wt.root) {
        return Err(Error::invalid("worktree registration changed"));
    }
    if repo.layout.index_file != wt.dir.join("index") || repo.layout.common_dir != ctx.repo.layout.common_dir {
        return Err(Error::unsupported("worktree status environment overrides"));
    }
    let mut output = Porcelain::default();
    let mut child = Context {
        repo,
        out: &mut output,
        cwd: wt.root.clone(),
        optional_locks: ctx.optional_locks,
        overrides: ctx.overrides.clone(),
        git_dir: Some(gitfile.into_os_string()),
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    let status = crate::status::run(&mut child, &["--porcelain".into(), "--ignore-submodules=none".into()])?;
    Ok(status != ExitStatus::Success || output.0)
}
pub(super) fn run<H: HashKind>(ctx: &Context<'_>, cmd: &[u8], args: &[OsString]) -> Result<ExitStatus> {
    if matches!(cmd, b"move" | b"repair") && ctx.repo.config.boolean("worktree.userelativepaths", false)? {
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
    let mut force = 0u8;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_bytes() {
            b"-f" | b"--force" => force = force.saturating_add(1),
            b"-ff" => force = 2,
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
    if dest.is_some() || force == 0 {
        let base = Snapshot::<H>::read(&wt.dir.join("index"))?;
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            if entry.mode == 0o160000 && exists(&wt.root.join(OsStr::from_bytes(entry.path)).join(".git"))? {
                return Err(Error::unsupported("worktree with populated submodules"));
            }
        }
    }
    if let Some(dest) = dest {
        let mut target = ctx.cwd.join(dest);
        if target.is_dir() {
            target.push(wt.root.file_name().ok_or_else(|| Error::invalid("worktree name"))?);
        }
        Candidate::check(ctx, &trees, &target, force)?.clear()?;
        fs::rename(&wt.root, &target).map_err(|e| Error::io("move worktree", &target, e))?;
        write_pointer(&wt.dir, &canonical(&target)?)?;
    } else {
        let root = pin(&wt.root)?;
        let registration = pin(&wt.dir)?;
        if force == 0 && dirty(ctx, wt)? {
            return Err(Error::invalid(format!(
                "'{}' contains modified or untracked files, use --force to delete it",
                src.to_string_lossy()
            )));
        }
        if !unchanged(&wt.root, &root) || !unchanged(&wt.dir, &registration) || linked_dir(&wt.root)? != wt.dir {
            return Err(Error::invalid("worktree changed during status"));
        }
        fs::remove_dir_all(&wt.root).map_err(|e| Error::io("remove worktree", &wt.root, e))?;
        erase(&wt.dir)?;
    }
    Ok(ExitStatus::Success)
}
