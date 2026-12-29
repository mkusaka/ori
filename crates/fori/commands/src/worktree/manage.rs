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
fn link_data(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => read(path),
        Ok(_) => Err(Error::invalid("expected a regular worktree link")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("inspect worktree link", path, e)),
    }
}
// An explicit repair may name a copy of both worktrees. In that case
// neither original link points at the copy. Require the original pair to
// be intact, the duplicate metadata to agree, and both copies to have the
// same layout. A matching registration id alone is not evidence of a copy.
fn copied_pair(old: &Path, registered: &Path, dir: &Path, root: &Path) -> Result<bool> {
    if registered == root || canonical(old)? != old || canonical(registered)? != registered {
        return Ok(false);
    }
    let Some(from) = registered.parent() else { return Ok(false) };
    let Some(to) = root.parent() else { return Ok(false) };
    if from == to
        || registered.file_name() != root.file_name()
        || !old.starts_with(from)
        || old.strip_prefix(from).ok() != dir.strip_prefix(to).ok()
    {
        return Ok(false);
    }
    let source = registered.join(".git");
    let Some(back) = link_data(&old.join("gitdir"))? else { return Ok(false) };
    if Path::new(OsStr::from_bytes(&back)) != source
        || linked_dir(registered)? != old
        || link_data(&dir.join("gitdir"))?.as_ref() != Some(&back)
        || link_data(&source)? != link_data(&root.join(".git"))?
    {
        return Ok(false);
    }
    for name in ["HEAD", "commondir"] {
        let Some(data) = link_data(&old.join(name))? else { return Ok(false) };
        if link_data(&dir.join(name))?.as_ref() != Some(&data) {
            return Ok(false);
        }
    }
    Ok(true)
}

// A regular gitfile can be damaged without its checkout having moved.
// Do not redirect another active checkout: the named repository must have
// its own main root and no index, and the registered index must identify
// the files still here. Never infer ownership from the basename alone.
fn misplaced_link<H: HashKind>(ctx: &Context<'_>, root: &Path, dir: &Path, other: &Path) -> Result<bool> {
    let Some(parent) = other.parent() else { return Ok(false) };
    if other.file_name() != Some(OsStr::new(".git"))
        || parent == root
        || canonical(other)? != other
        || !other.is_dir()
        || link_data(&dir.join("commondir"))?.as_deref() != Some(b"../..")
        || !dir.join("index").symlink_metadata().is_ok_and(|m| m.is_file())
    {
        return Ok(false);
    }
    for file in [other.join("index"), other.join("index.lock"), dir.join("index.lock")] {
        if !file.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(false);
        }
    }
    let target = fori_repo::Repository::discover_child(parent, &[])?;
    if target.layout.git_dir != other
        || target.layout.common_dir != other
        || target.layout.worktree.as_deref() != Some(parent)
        || target.layout.index_file != other.join("index")
    {
        return Ok(false);
    }
    let file = root.join(".git");
    let Some(back) = link_data(&dir.join("gitdir"))? else { return Ok(false) };
    if back != file.as_os_str().as_bytes() && back != crate::rev_parse::relative(dir, &file) {
        return Ok(false);
    }
    let work = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
    let index = dir.join("index");
    let snapshot = Snapshot::<H>::read(&index)?;
    for slot in snapshot.index.slots() {
        let entry = snapshot.index.entry(slot)?;
        if !matches!(entry.mode, 0o100644 | 0o100755)
            || entry.stage != 0
            || entry.flags != Default::default()
            || !work.stat(fori_core::RepoPath::new(entry.path)?)?.is_some_and(|actual| {
                actual.nlink == 1 && actual.mode & 0o170000 == 0o100000 && actual.stat == entry.stat
            })
        {
            return Ok(false);
        }
    }
    Ok(!snapshot.index.is_empty() && snapshot.unchanged(&index))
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
// The backlink is the stable end of a move, even for relative links.
struct OwnedRegistration<'a> {
    wt: &'a Registration,
    directory: fs::File,
    pointer: Lock,
    force: u8,
}

impl<'a> OwnedRegistration<'a> {
    fn take(wt: &'a Registration, directory: fs::File, force: u8) -> Result<Self> {
        if wt.main || canonical(&wt.dir)? != wt.dir || !unchanged(&wt.dir, &directory) {
            return Err(Error::invalid("unsafe worktree registration"));
        }
        let pointer = Lock::take(&wt.dir.join("gitdir"), FileMode::Normal)?;
        let owned = Self { wt, directory, pointer, force };
        owned.check()?;
        Ok(owned)
    }

    fn check(&self) -> Result<()> {
        let dir = &self.wt.dir;
        let link = self.wt.root.join(".git");
        if !unchanged(dir, &self.directory)
            || canonical(dir)? != *dir
            || !unchanged(self.pointer.path(), self.pointer.file())
            || (self.force < 2 && link_data(&dir.join("locked"))?.is_some())
            || link_data(&dir.join("commondir"))?.as_deref() != Some(b"../..")
            || link_data(&dir.join("gitdir"))?.is_none_or(|back| {
                back != link.as_os_str().as_bytes() && back != crate::rev_parse::relative(dir, &link)
            })
        {
            return Err(Error::invalid("worktree registration changed"));
        }
        Ok(())
    }

    // Removing a registration also removes private refs and index files.
    // A busy child must stop removal before the working tree disappears.
    fn removable(&self) -> Result<()> {
        self.check()?;
        let dir = &self.wt.dir;
        if link_data(&dir.join("HEAD"))?.is_none_or(|head| head.is_empty()) {
            return Err(Error::invalid("missing worktree HEAD"));
        }
        let mut pending = vec![dir.clone()];
        while let Some(path) = pending.pop() {
            let inspect = |e| Error::io("inspect worktree registration", &path, e);
            for item in fs::read_dir(&path).map_err(inspect)? {
                let item = item.map_err(inspect)?;
                if item.file_name().as_bytes().ends_with(b".lock") && item.path() != self.pointer.path() {
                    return Err(Error::invalid("worktree registration is busy"));
                }
                if item.file_type().map_err(inspect)?.is_dir() {
                    pending.push(item.path());
                }
            }
        }
        Ok(())
    }

    fn erase(self) -> Result<()> {
        self.removable()?;
        let dir = &self.wt.dir;
        if !self
            .wt
            .root
            .join(".git")
            .symlink_metadata()
            .is_err_and(|e| matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory))
        {
            return Err(Error::invalid("worktree link still present"));
        }
        fs::remove_dir_all(dir).map_err(|e| Error::io("remove worktree registration", dir, e))?;
        drop(self.pointer);
        if let Some(parent) = dir.parent() {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }
}

struct LinkedRoot {
    root: fs::File,
    gitfile: fs::File,
}

impl LinkedRoot {
    fn check(&self, wt: &Registration) -> Result<()> {
        if canonical(&wt.root)? != wt.root
            || !unchanged(&wt.root, &self.root)
            || !unchanged(&wt.root.join(".git"), &self.gitfile)
            || linked_dir(&wt.root)? != wt.dir
            || !wt.root.join(".git.lock").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(Error::invalid("worktree changed or locked"));
        }
        Ok(())
    }
}

struct MovedRoot<'a> {
    source: OwnedRegistration<'a>,
    target: PathBuf,
    pins: LinkedRoot,
}

impl MovedRoot<'_> {
    fn publish(self, link: &[u8]) -> Result<()> {
        let file = self.target.join(".git");
        let mut lock = Lock::take(&file, FileMode::Normal)?;
        self.source.check()?;
        if canonical(&self.target)? != self.target
            || !unchanged(&self.target, &self.pins.root)
            || !unchanged(&file, &self.pins.gitfile)
        {
            return Err(Error::invalid("worktree changed during move"));
        }
        lock.write_all(&[b"gitdir: ".as_slice(), link, b"\n"].concat())
            .map_err(|e| Error::io("move worktree link", &file, e))?;
        lock.commit()?;
        self.source.pointer.commit()
    }
}
// Both add and move must check the final destination, not just whether a
// directory exists on disk. A missing worktree still owns its registration.
pub(super) struct Candidate<'a> {
    existing: Option<fs::Metadata>,
    stale: Option<(&'a Registration, fs::File)>,
    force: u8,
}

impl<'a> Candidate<'a> {
    pub(super) fn check(
        ctx: &Context<'_>,
        trees: &'a [Registration],
        path: &Path,
        force: u8,
        command: &str,
    ) -> Result<Self> {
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
            if wt.main || matches.next().is_some() {
                return Err(Error::invalid("worktree path is already registered"));
            }
            let label = path.strip_prefix(&ctx.cwd).unwrap_or(path).display();
            if force < 2 && read(&wt.dir.join("locked"))?.is_some() {
                return Err(Error::invalid(format!(
                    "'{label}' is a missing but locked worktree;\nuse '{command} -f -f' to override, or 'unlock' and 'prune' or 'remove' to clear"
                )));
            }
            if force == 0 {
                return Err(Error::invalid(format!(
                    "'{label}' is a missing but already registered worktree;\nuse '{command} -f' to override, or 'prune' or 'remove' to clear"
                )));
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
        OwnedRegistration::take(wt, registration, self.force)?.erase()?;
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
    let trees = registrations(ctx)?;
    if cmd == b"prune" {
        let dry = match args {
            [] => false,
            [arg] if arg == "-n" || arg == "--dry-run" => true,
            _ => return Err(Error::unsupported("worktree prune option")),
        };
        for wt in trees.iter().filter(|wt| !wt.main) {
            if exists(&wt.dir.join("locked"))? {
                continue;
            }
            let file = wt.root.join(".git");
            if let Err(err) = file.symlink_metadata() {
                if !matches!(err.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) {
                    return Err(Error::io("inspect worktree", &file, err));
                }
                if dry {
                    eprintln!(
                        "Removing worktrees/{}: gitdir file points to non-existent location",
                        wt.dir.file_name().unwrap_or_default().to_string_lossy()
                    );
                } else {
                    OwnedRegistration::take(wt, pin(&wt.dir)?, 0)?.erase()?;
                }
            }
        }
        return Ok(ExitStatus::Success);
    }
    if cmd == b"repair" {
        let mut relative = ctx.repo.config.boolean("worktree.userelativepaths", false)?;
        let mut explicit = std::collections::BTreeMap::new();
        let mut inspected = std::collections::BTreeMap::new();
        for arg in args {
            match arg.as_bytes() {
                b"--relative-paths" => relative = true,
                b"--no-relative-paths" => relative = false,
                s if s.starts_with(b"-") => return Err(Error::unsupported("worktree repair option")),
                _ => {
                    let Ok(root) = ctx.cwd.join(arg).canonicalize() else {
                        eprintln!("error: not a valid path: {}", arg.to_string_lossy());
                        return Ok(ExitStatus::Failure);
                    };
                    let file = root.join(".git");
                    if file.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                        eprintln!("error: .git is not a file: {}", root.display());
                        return Ok(ExitStatus::Failure);
                    }
                    let Some(data) = link_data(&file)? else {
                        eprintln!("error: unable to locate repository; .git file broken: {}", file.display());
                        return Ok(ExitStatus::Failure);
                    };
                    let Some(target) = data.strip_prefix(b"gitdir: ") else {
                        eprintln!("error: unable to locate repository; .git file broken: {}", file.display());
                        return Ok(ExitStatus::Failure);
                    };
                    let old = root.join(OsStr::from_bytes(target));
                    let Some(id) = old
                        .file_name()
                        .filter(|_| old.parent().and_then(Path::file_name) == Some(OsStr::new("worktrees")))
                    else {
                        eprintln!(
                            "error: unable to locate repository; .git file does not reference a repository: {}",
                            file.display()
                        );
                        return Ok(ExitStatus::Failure);
                    };
                    let dir = ctx.repo.layout.common_dir.join("worktrees").join(id);
                    if canonical(&dir)? != dir || !dir.join("HEAD").is_file() || !dir.join("commondir").is_file() {
                        return Err(Error::invalid("invalid worktree registration"));
                    }
                    // A moved pair can still name the previous common directory.
                    // Never redirect a live link on just a matching worktree id.
                    if old != dir && !old.canonicalize().is_ok_and(|path| path == dir) {
                        let Some(wt) = trees.iter().find(|wt| wt.dir == dir) else {
                            return Err(Error::invalid("unrelated worktree gitfile"));
                        };
                        if (exists(&old)? || exists(&wt.root)?) && !copied_pair(&old, &wt.root, &dir, &root)? {
                            return Err(Error::invalid("unrelated worktree gitfile"));
                        }
                    }
                    inspected.insert(dir.clone(), data);
                    explicit.insert(dir, root);
                }
            }
        }
        if explicit.is_empty() && ctx.repo.layout.git_dir != ctx.repo.layout.common_dir {
            explicit.insert(ctx.repo.layout.git_dir.clone(), canonical(ctx.root()?)?);
        }
        let mut format = super::add::link_format(ctx, relative)?;
        let mut changes = Vec::new();
        // A main worktree move leaves linked roots in place but their
        // gitfiles still name the former common directory. Do not overwrite
        // an unrelated registration, even if the worktree id is the same.
        let known = trees.iter().filter(|wt| !wt.main).map(|wt| (&wt.dir, &wt.root));
        let missing = explicit.iter().filter(|(dir, _)| !trees.iter().any(|wt| wt.dir == **dir));
        for (dir, registered) in known.chain(missing) {
            let selected = explicit.get(dir);
            let root = selected.unwrap_or(registered);
            if !exists(root)? {
                continue;
            }
            if !root.is_dir() {
                eprintln!("error: not a directory: {}", root.display());
                return Ok(ExitStatus::Failure);
            }
            if canonical(root)? != *root || canonical(dir)? != *dir {
                return Err(Error::invalid("unsafe worktree registration"));
            }
            let file = root.join(".git");
            let pointer = dir.join("gitdir");
            let back = link_data(&pointer)?;
            if file.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                eprintln!("error: .git is not a file: {}", root.display());
                return Ok(ExitStatus::Failure);
            }
            let data = link_data(&file)?;
            if inspected.get(dir).is_some_and(|prior| data.as_ref() != Some(prior)) {
                return Err(Error::invalid("worktree link changed during repair"));
            }
            let mut misplaced = None;
            let reason = if back.is_none() && selected.is_some() {
                Some(("gitdir unreadable", pointer))
            } else if root != registered {
                Some(("gitdir incorrect", pointer))
            } else if selected.is_some()
                && back.as_deref().is_some_and(|b| Path::new(OsStr::from_bytes(b)).is_relative() != relative)
            {
                Some(("gitdir absolute/relative path mismatch", pointer))
            } else {
                let broken = (".git file broken", root.clone());
                if let Some(data) = &data {
                    let link =
                        data.strip_prefix(b"gitdir: ").ok_or_else(|| Error::invalid("invalid worktree gitfile"))?;
                    let path = Path::new(OsStr::from_bytes(link));
                    let old = root.join(path);
                    if old == *dir || old.canonicalize().is_ok_and(|p| p == *dir) {
                        (path.is_relative() != relative)
                            .then(|| (".git file absolute/relative path mismatch", root.clone()))
                    } else if !exists(&old)? {
                        Some(broken)
                    } else if selected.is_none()
                        && trees.iter().filter(|wt| wt.root == *root).count() == 1
                        && misplaced_link::<H>(ctx, root, dir, &old)?
                    {
                        misplaced = Some(old);
                        Some((".git file incorrect", root.clone()))
                    } else {
                        return Err(Error::invalid("unrelated worktree gitfile"));
                    }
                } else {
                    Some(broken)
                }
            };
            if let Some(reason) = reason {
                changes.push((root, dir, data, back, reason, misplaced));
            }
        }
        for (root, dir, previous, back, (reason, label), misplaced) in changes {
            let file = root.join(".git");
            let pointer = dir.join("gitdir");
            let mut lock = Lock::take(&file, FileMode::Normal)?;
            let mut registration = Lock::take(&pointer, FileMode::Normal)?;
            if canonical(root)? != *root
                || canonical(dir)? != *dir
                || link_data(&file)? != previous
                || link_data(&pointer)? != back
            {
                return Err(Error::invalid("worktree link changed during repair"));
            }
            if let Some(other) = misplaced
                && !misplaced_link::<H>(ctx, root, dir, &other)?
            {
                return Err(Error::invalid("worktree ownership changed during repair"));
            }
            let (backlink, target) = super::add::links(ctx, format.take(), root, dir)?;
            format = relative.then_some(super::add::RelativeLinks::Enabled);
            lock.file_mut()
                .write_all(&[b"gitdir: ".as_slice(), &target, b"\n"].concat())
                .map_err(|e| Error::io("repair worktree link", &file, e))?;
            registration
                .file_mut()
                .write_all(&[backlink.as_slice(), b"\n"].concat())
                .map_err(|e| Error::io("repair worktree link", &pointer, e))?;
            lock.commit()?;
            registration.commit()?;
            eprintln!("repair: {reason}: {}", label.display());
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
    let registration = pin(&wt.dir)?;
    if !exists(&wt.root)? && dest.is_none() {
        OwnedRegistration::take(wt, registration, force)?.erase()?;
        return Ok(ExitStatus::Success);
    }
    if canonical(&wt.root)? != wt.root || linked_dir(&wt.root)? != wt.dir || canonical(&wt.dir)? != wt.dir {
        return Err(Error::invalid("invalid linked worktree"));
    }
    let pins = LinkedRoot { root: pin(&wt.root)?, gitfile: pin(&wt.root.join(".git"))? };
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
        // The outgoing link can be relative even when the current config
        // requests absolute links. Both ends must follow the new location.
        let format = super::add::link_format(ctx, ctx.repo.config.boolean("worktree.userelativepaths", false)?)?;
        let candidate = Candidate::check(ctx, &trees, &target, force, "move")?;
        let target = super::resolve_root(&target)?;
        let mut source = OwnedRegistration::take(wt, registration, force)?;
        pins.check(wt)?;
        let (backlink, link) = super::add::links(ctx, format, &target, &wt.dir)?;
        source
            .pointer
            .write_all(&[backlink.as_slice(), b"\n"].concat())
            .map_err(|e| Error::io("write worktree link", &wt.dir, e))?;
        candidate.clear()?;
        source.check()?;
        pins.check(wt)?;
        fs::rename(&wt.root, &target).map_err(|e| Error::io("move worktree", &target, e))?;
        let moved = MovedRoot { source, target: target.clone(), pins };
        moved.publish(&link).map_err(|e| {
            Error::invalid(format!(
                "worktree moved from '{}' to '{}', links not updated: {e}",
                wt.root.display(),
                target.display()
            ))
        })?;
    } else {
        if force == 0 && dirty(ctx, wt)? {
            return Err(Error::invalid(format!(
                "'{}' contains modified or untracked files, use --force to delete it",
                src.to_string_lossy()
            )));
        }
        let source = OwnedRegistration::take(wt, registration, force)?;
        source.removable()?;
        pins.check(wt)?;
        fs::remove_dir_all(&wt.root).map_err(|e| Error::io("remove worktree", &wt.root, e))?;
        source.erase()?;
    }
    Ok(ExitStatus::Success)
}
