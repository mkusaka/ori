use super::{Context, Error, ExitStatus, HashKind, Registration, Result, fs, read, registrations};
use crate::effects::registration::{
    LinkedRoot, MoveSource, Repair, RepairLink, Reserved, Retirement, canonical, link_data, linked_dir, ownership, pin,
    unchanged,
};
use crate::stage::Snapshot;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

fn exists(path: &Path) -> Result<bool> {
    path.try_exists().map_err(|e| Error::io("inspect worktree", path, e))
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

// Both add and move must check the final destination, not just whether a
// directory exists on disk. A missing worktree still owns its registration.
pub(super) struct Candidate<'a> {
    path: &'a Path,
    root: PathBuf,
    parent: fs::File,
    existing: Option<fs::File>,
    stale: Option<Retirement<'a>>,
    force: u8,
}

impl<'a> Candidate<'a> {
    pub(super) fn check(
        ctx: &Context<'_>,
        trees: &'a [Registration],
        path: &'a Path,
        force: u8,
        command: &str,
        display: &Path,
    ) -> Result<Self> {
        let directory =
            |path: &Path| fori_core::open_parent(path).map_err(|e| Error::io("pin worktree directory", path, e));
        let existing = match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                let file = directory(path)?;
                if !unchanged(path, &file) || !empty(path)? {
                    return Err(Error::invalid(format!("'{}' already exists", display.display())));
                }
                Some(file)
            }
            Ok(_) => return Err(Error::invalid(format!("'{}' already exists", display.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("inspect worktree", path, e)),
        };
        // Add can create missing parents. Pin the nearest existing ancestor.
        let (base, tail) =
            super::resolve_prefix(path.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?)?;
        let parent = directory(&base)?;
        let root = if existing.is_some() {
            canonical(path)?
        } else {
            base.join(tail).join(path.file_name().ok_or_else(|| Error::invalid("invalid worktree name"))?)
        };
        let mut matches = trees.iter().filter(|wt| wt.root == root);
        let stale = if let Some(wt) = matches.next() {
            if wt.main || matches.next().is_some() {
                return Err(Error::invalid("worktree path is already registered"));
            }
            let label = display.display();
            if ownership::blocked(force, || Ok::<_, Error>(read(&wt.dir.join("locked"))?.is_some()))? {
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
            retirement_parent(&ctx.repo.layout.common_dir)?;
            Some(Retirement::plan(wt, pin(&wt.dir)?, ctx.repo.layout.ref_storage)?)
        } else {
            None
        };
        Ok(Self { path, root, parent, existing, stale, force })
    }

    pub(super) fn check_registration(&self, before: &[Registration], after: &[Registration]) -> Result<()> {
        // A hook can register the destination and take it offline again. Force
        // only authorizes the registration inspected before the hook ran.
        let matches = |wt: &&Registration| wt.root == self.root;
        let old = before.iter().filter(matches).map(|wt| &wt.dir);
        if !old.eq(after.iter().filter(matches).map(|wt| &wt.dir)) {
            return Err(Error::invalid("worktree destination registration changed"));
        }
        Ok(())
    }

    pub(super) fn reserve(&mut self) -> Result<Option<Reserved<'a>>> {
        self.stale.take().map(|plan| plan.reserve(self.force)).transpose()
    }

    pub(super) fn verify_add<'p>(
        &self,
        layout: &'p fori_repo::Layout,
        stage: bool,
        parent: &'p Path,
    ) -> Result<(Option<fs::Metadata>, &'p Path)> {
        let common = &layout.common_dir;
        registration_parent(common)?;
        if layout.ref_payload.is_some() {
            registration_parent(layout.ref_dirs().1)?;
        }
        let existing = self.verify(self.existing.is_none())?;
        if let Some(root) = &existing {
            writable(&self.root)?;
            // Existing roots receive individual entries. The private checkout can
            // live elsewhere, provided the final renames stay on one device.
            if stage && (device(parent)? != root.dev() || writable(parent).is_err()) {
                writable(common)?;
                if device(common)? != root.dev() {
                    return Err(Error::invalid("no same-device worktree staging directory"));
                }
                return Ok((existing, common));
            }
        }
        Ok((existing, parent))
    }

    fn verify(&self, write_parent: bool) -> Result<Option<fs::Metadata>> {
        let changed = || Error::invalid("worktree destination changed");
        let (base, tail) = super::resolve_prefix(self.path.parent().ok_or_else(changed)?)?;
        if !unchanged(&base, &self.parent) || self.root.parent() != Some(base.join(tail).as_path()) {
            return Err(changed());
        }
        // canonicalize also reports ENOENT for a dangling symlink. It is
        // not a missing directory that create_dir_all can populate.
        if let Some(first) = tail.iter().next()
            && !base.join(first).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(changed());
        }
        if write_parent {
            writable(&base)?;
        }
        match &self.existing {
            Some(file) if unchanged(self.path, file) && empty(self.path)? => {
                file.metadata().map(Some).map_err(|e| Error::io("inspect worktree", self.path, e))
            }
            None if self.path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Ok(None),
            _ => Err(changed()),
        }
    }
}

fn device(dir: &Path) -> Result<u64> {
    dir.metadata().map(|m| m.dev()).map_err(|e| Error::io("inspect worktree directory", dir, e))
}

fn registration_parent(common: &Path) -> Result<()> {
    let parent = common.join("worktrees");
    match parent.symlink_metadata() {
        Ok(meta) if meta.is_dir() => writable(&parent),
        Ok(_) => Err(Error::invalid("unsafe worktrees directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => writable(common),
        Err(e) => Err(Error::io("inspect worktrees directory", parent, e)),
    }
}

fn retirement_parent(common: &Path) -> Result<()> {
    registration_parent(common)?;
    writable(common)?;
    if device(common)? != device(&common.join("worktrees"))? {
        return Err(Error::invalid("cannot retire a worktree across devices"));
    }
    Ok(())
}

pub(crate) fn writable(dir: &Path) -> Result<()> {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    accessat(CWD, dir, Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS)
        .map_err(|e| Error::io("write worktree directory", dir, e.into()))
}

fn empty(path: &Path) -> Result<bool> {
    let inspect = |e| Error::io("inspect worktree", path, e);
    Ok(fs::read_dir(path).map_err(inspect)?.next().transpose().map_err(inspect)?.is_none())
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

fn checkout<'a>(ctx: &Context<'_>, wt: &Registration, refresh: bool, out: &'a mut dyn Write) -> Result<Context<'a>> {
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
    Ok(Context {
        repo,
        out,
        cwd: wt.root.clone(),
        optional_locks: refresh && ctx.optional_locks,
        overrides: ctx.overrides.clone(),
        git_dir: Some(gitfile.into_os_string()),
        storage: Default::default(),
        author_env: None,
        paging: false,
    })
}

fn dirty(ctx: &Context<'_>, wt: &Registration, refresh: bool) -> Result<bool> {
    let mut output = Porcelain::default();
    let mut child = checkout(ctx, wt, refresh, &mut output)?;
    let status = crate::status::for_removal(&mut child)?;
    Ok(status != ExitStatus::Success || output.0)
}

fn populated(forced: bool) -> Error {
    if forced {
        Error::unsupported("forced removal without proof of submodule ownership")
    } else {
        Error::invalid("working trees containing submodules cannot be moved or removed")
    }
}

pub(crate) fn check_gitlinks<H: HashKind>(root: &Path, index: &fori_index::Image<H>, forced: bool) -> Result<()> {
    for slot in index.slots() {
        let entry = index.diff_entry(slot)?;
        if entry.mode == 0o160000 {
            let dot = root.join(OsStr::from_bytes(entry.path)).join(".git");
            if !dot.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                return Err(populated(forced));
            }
        }
    }
    Ok(())
}

// A hook or filter must run before the registration is reserved, since it can
// use the index itself. Without one, a status before the reservation would
// only refresh an index that is about to be removed.
fn status_runs_programs(ctx: &Context<'_>, wt: &Registration) -> Result<bool> {
    let mut output = std::io::sink();
    let child = checkout(ctx, wt, false, &mut output)?;
    let config = &child.repo.config;
    Ok(!matches!(config.boolean("core.fsmonitor", false), Ok(false))
        || !matches!(config.boolean("fori.watch", false), Ok(false))
        || config.entries().any(|(_, key, _)| key.starts_with(b"filter."))
        || crate::sequence::rebase::has_hook(&child, "post-index-change")?)
}
pub(super) fn prune(ctx: &Context<'_>, dry: bool, verbose: bool, expiry: u64) -> Result<ExitStatus> {
    let trees = super::enumerate(ctx, Some(dry || verbose), read)?;
    let mut roots = std::collections::HashMap::new();
    for wt in &trees {
        *roots.entry(&wt.root).or_insert(0usize) += 1;
    }
    let mut pending = Vec::new();
    for wt in trees.iter().filter(|wt| !wt.main) {
        if roots.get(&wt.root) != Some(&1) {
            if (dry || verbose) && linked_dir(&wt.root).as_ref().ok() != Some(&wt.dir) {
                eprintln!(
                    "Skipping worktrees/{}: duplicate entry",
                    wt.dir.file_name().unwrap_or_default().to_string_lossy()
                );
            }
            continue;
        }
        if let Some(expired) = wt.expired(expiry)? {
            if dry || verbose {
                eprintln!(
                    "Removing worktrees/{}: gitdir file points to non-existent location",
                    wt.dir.file_name().unwrap_or_default().to_string_lossy()
                );
            }
            if !dry {
                let plan = Retirement::plan(wt, pin(&wt.dir)?, ctx.repo.layout.ref_storage)?;
                pending.push(plan.prepare_prune(expired.index)?);
            }
        }
    }
    // Validate all candidates before retiring the first, then reserve one at a time.
    for prune in pending {
        prune()?;
    }
    Ok(ExitStatus::Success)
}

// A rename cannot create parents. Reject impossible targets before changing
// the link format or retiring a missing checkout at the destination.
fn move_target(ctx: &Context<'_>, source: &Path, dest: &OsStr) -> Result<(PathBuf, PathBuf)> {
    let mut label = Path::new(OsStr::from_bytes(&ctx.repo.layout.prefix)).join(dest);
    let mut target = ctx.cwd.join(dest);
    if !label.as_os_str().is_empty() && target.is_dir() {
        let leaf = source.file_name().ok_or_else(|| Error::invalid("worktree name"))?;
        target.push(leaf);
        label.push(leaf);
    }
    let failed = |reason: &str| {
        Error::invalid(format!("failed to move '{}' to '{}': {reason}", source.display(), label.display()))
    };
    // A missing final `.` must not be dropped by Path::parent or resolve_root.
    let last = label.as_os_str().as_bytes().rsplit(|&b| b == b'/').find(|s| !s.is_empty());
    if matches!(last, None | Some(b"." | b"..")) {
        return Err(failed("No such file or directory"));
    }
    let parent = target.parent().ok_or_else(|| failed("No such file or directory"))?;
    match parent.metadata() {
        Ok(meta) if meta.is_dir() => (),
        Ok(_) => return Err(failed("Not a directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(failed("No such file or directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => return Err(failed("Not a directory")),
        Err(e) => return Err(Error::io("inspect worktree parent", parent, e)),
    }
    if canonical(parent)?.starts_with(source) {
        return Err(failed("Invalid argument"));
    }
    Ok((target, label))
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, cmd: &[u8], args: &[OsString]) -> Result<ExitStatus> {
    let super::selection::Selection { paths, force, relative, reason } = match super::selection::parse(ctx, cmd, args)?
    {
        Ok(options) => options,
        Err(status) => return Ok(status),
    };
    if cmd == b"repair" {
        // Keep the very image that selected the checkout, not a later reread.
        let mut backlinks = std::collections::BTreeMap::new();
        let trees = super::enumerate(ctx, None, |path| {
            let image = RepairLink::read(path)?;
            let data = image.data().map(<[u8]>::to_vec);
            backlinks.insert(path.to_owned(), image);
            Ok(data)
        })?;
        let relative = relative.unwrap_or(ctx.repo.config.boolean("worktree.userelativepaths", false)?);
        let mut explicit = std::collections::BTreeMap::new();
        let mut inspected = std::collections::BTreeMap::new();
        let mut order = std::collections::BTreeMap::new();
        let mut by_dir = std::collections::BTreeMap::new();
        let mut roots = std::collections::BTreeMap::new();
        for wt in &trees {
            by_dir.insert(&wt.dir, wt);
            *roots.entry(&wt.root).or_insert(0usize) += 1;
        }
        let mut invalid = false;
        let base = ctx.repo.layout.worktree.as_ref().unwrap_or(&ctx.cwd);
        if paths.is_empty() && ctx.repo.layout.git_dir != ctx.repo.layout.common_dir {
            order.insert(ctx.repo.layout.git_dir.clone(), 0);
            explicit.insert(ctx.repo.layout.git_dir.clone(), canonical(ctx.root()?)?);
        }
        for arg in paths {
            let Ok(root) = base.join(arg).canonicalize() else {
                eprintln!("error: not a valid path: {}", arg.to_string_lossy());
                invalid = true;
                continue;
            };
            // The main checkout has no backlink. Still scan its linked registrations below.
            if root == ctx.repo.layout.common_dir || trees.first().is_some_and(|main| main.root == root) {
                continue;
            }
            let file = root.join(".git");
            if file.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                eprintln!("error: unable to locate repository; .git is not a file: {}", file.display());
                invalid = true;
                continue;
            }
            let image = RepairLink::read(&file)?;
            let data = image.data().unwrap_or_default();
            let Some(target) = data.strip_prefix(b"gitdir: ").filter(|s| !s.is_empty()) else {
                eprintln!("error: unable to locate repository; .git file broken: {}", file.display());
                invalid = true;
                continue;
            };
            let old = root.join(OsStr::from_bytes(target));
            let Some(id) =
                old.file_name().filter(|_| old.parent().and_then(Path::file_name) == Some(OsStr::new("worktrees")))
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
                let Some(wt) = by_dir.get(&dir) else {
                    return Err(Error::invalid("unrelated worktree gitfile"));
                };
                if (exists(&old)? || exists(&wt.root)?) && !copied_pair(&old, &wt.root, &dir, &root)? {
                    return Err(Error::invalid("unrelated worktree gitfile"));
                }
            }
            if explicit.get(&dir).is_some_and(|prior| *prior != root) {
                return Err(Error::invalid("conflicting worktree repair paths"));
            }
            if inspected.get(&dir).is_some_and(|prior| prior != &image) {
                return Err(Error::invalid("worktree link changed during repair"));
            }
            order.entry(dir.clone()).or_insert(explicit.len());
            inspected.insert(dir.clone(), image);
            explicit.insert(dir, root);
        }
        if invalid {
            return Ok(ExitStatus::Failure);
        }
        let mut format = super::add::link_format(ctx, relative)?;
        let mut changes = Vec::new();
        let mut destinations = std::collections::BTreeSet::new();
        // A main worktree move leaves linked roots in place but their
        // gitfiles still name the former common directory. Do not overwrite
        // an unrelated registration, even if the worktree id is the same.
        let known = trees.iter().filter(|wt| !wt.main).map(|wt| (&wt.dir, &wt.root));
        let missing = explicit.iter().filter(|(dir, _)| !by_dir.contains_key(*dir));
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
            let backlink = backlinks.remove(&pointer).ok_or_else(|| Error::invalid("unregistered worktree"))?;
            let back = backlink.data();
            if file.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                eprintln!("error: .git is not a file: {}", root.display());
                return Ok(ExitStatus::Failure);
            }
            let gitfile = RepairLink::read(&file)?;
            if inspected.get(dir).is_some_and(|prior| prior != &gitfile) {
                return Err(Error::invalid("worktree link changed during repair"));
            }
            let mut misplaced = None;
            let mut priority = order.get(dir).copied().unwrap_or(usize::MAX);
            let reason = if back.is_none() && selected.is_some() {
                Some(("gitdir unreadable", pointer))
            } else if selected.is_some()
                && back.is_some_and(|b| Path::new(OsStr::from_bytes(b)).is_relative() != relative)
            {
                Some(("gitdir absolute/relative path mismatch", pointer))
            } else if root != registered {
                Some(("gitdir incorrect", pointer))
            } else {
                priority = usize::MAX;
                let broken = (".git file broken", root.clone());
                if let Some(data) = gitfile.data() {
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
                        && roots.get(root) == Some(&1)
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
                if !destinations.insert(root) {
                    return Err(Error::invalid("conflicting worktree repair destinations"));
                }
                gitfile.preflight()?;
                backlink.preflight()?;
                changes.push((priority, root, dir, gitfile, backlink, reason, misplaced));
            }
        }
        // Git repairs explicit backlinks in argument order before scanning gitfiles.
        changes.sort_by_key(|change| change.0);
        for (_, root, dir, gitfile, backlink, (reason, label), misplaced) in changes {
            let repair = Repair::take(gitfile, backlink)?;
            if let Some(other) = misplaced
                && !misplaced_link::<H>(ctx, root, dir, &other)?
            {
                return Err(Error::invalid("worktree ownership changed during repair"));
            }
            if let Some(format) = format.take() {
                format.enable(ctx)?;
            }
            let (backlink, target) = super::add::links(relative, root, dir);
            repair.publish(backlink, target)?;
            eprintln!("repair: {reason}: {}", label.display());
        }
        return Ok(ExitStatus::Success);
    }
    let trees = registrations(ctx)?;
    let src = paths[0];
    let dest = paths.get(1).copied();
    let wt = super::selection::lookup(ctx, &trees, src)?;
    if matches!(cmd, b"lock" | b"unlock") {
        wt.marker(cmd == b"lock", reason, &src.to_string_lossy())?;
        return Ok(ExitStatus::Success);
    }
    if wt.main {
        return Err(Error::invalid(format!("'{}' is a main working tree", src.to_string_lossy())));
    }
    if ctx.cwd.starts_with(&wt.root) || ctx.repo.layout.common_dir.starts_with(&wt.root) {
        return Err(Error::invalid("cannot move or remove this working tree"));
    }
    if ownership::blocked(force, || exists(&wt.dir.join("locked")))? {
        let action = if dest.is_some() { "move" } else { "remove" };
        let reason = link_data(&wt.dir.join("locked"))?.unwrap_or_default();
        let detail = if reason.trim_ascii().is_empty() {
            ";".to_owned()
        } else {
            format!(", lock reason: {}", String::from_utf8_lossy(reason.trim_ascii()))
        };
        return Err(Error::invalid(format!(
            "cannot {action} a locked working tree{detail}\nuse '{action} -f -f' to override or unlock first"
        )));
    }
    let registration = pin(&wt.dir)?;
    if !exists(&wt.root)? && dest.is_none() {
        Retirement::plan(wt, registration, ctx.repo.layout.ref_storage)?.reserve(force)?.erase()?;
        return Ok(ExitStatus::Success);
    }
    if canonical(&wt.root)? != wt.root || linked_dir(&wt.root)? != wt.dir || canonical(&wt.dir)? != wt.dir {
        return Err(Error::invalid("invalid linked worktree"));
    }
    let pins = LinkedRoot::pin(wt)?;
    let forced_removal = dest.is_none() && force > 0;
    if !wt.dir.join("modules").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Err(populated(forced_removal));
    }
    // An ordinary removal checks the same index image that status will scan.
    if dest.is_some() || forced_removal {
        let base = Snapshot::<H>::read_for_lookup(&wt.dir.join("index"))?;
        check_gitlinks(&wt.root, &base.index, forced_removal)?;
    }
    if let Some(dest) = dest {
        let (target, label) = move_target(ctx, &wt.root, dest)?;
        // The outgoing link can be relative even when the current config
        // requests absolute links. Both ends must follow the new location.
        let relative = relative.unwrap_or(ctx.repo.config.boolean("worktree.userelativepaths", false)?);
        let format = super::add::link_format(ctx, relative)?;
        let mut candidate = Candidate::check(ctx, &trees, &target, force, "move", &label)?;
        let (backlink, link) = super::add::links(relative, &candidate.root, &wt.dir);
        let source = MoveSource::take(wt, registration, pins, force, &backlink)?;
        let stale = candidate.reserve()?;
        let retiring = stale.is_some();
        let target = &candidate.root;
        let expected = [b"gitdir: ".as_slice(), &link].concat();
        let verify = || {
            let from = wt.root.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?;
            let to = target.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?;
            writable(from)?;
            if retiring {
                retirement_parent(&ctx.repo.layout.common_dir)?;
            }
            // A different parent changes `..`; a changed gitfile needs .git.lock.
            if wt.root.parent() != target.parent() || link_data(&wt.root.join(".git"))?.as_deref() != Some(&expected) {
                writable(&wt.root)?;
            }
            let destination = device(to)?;
            if device(from)? != destination || device(&wt.root)? != destination {
                return Err(Error::invalid("cannot move a worktree across devices"));
            }
            let existing = candidate.verify(true)?;
            if existing.as_ref().is_some_and(|m| m.dev() != destination) {
                return Err(Error::invalid("cannot replace a mounted worktree directory"));
            }
            Ok(existing)
        };
        source.check()?;
        verify()?;
        if let Some(format) = format {
            format.enable(ctx)?;
        }
        let moved = source.relocate(target, stale, verify)?;
        moved.publish(&link).map_err(|e| {
            Error::invalid(format!(
                "could not finish worktree move from '{}' to '{}': {e}",
                wt.root.display(),
                target.display()
            ))
        })?;
    } else {
        let accessible = || {
            let parent = wt.root.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?;
            let common = &ctx.repo.layout.common_dir;
            writable(parent)?;
            writable(&wt.root)?;
            retirement_parent(common)?;
            if device(parent)? != device(&wt.root)? || device(common)? != device(&wt.dir)? {
                return Err(Error::invalid("cannot remove a mounted worktree or registration"));
            }
            Ok(())
        };
        accessible()?;
        pins.check(wt)?;
        let mut retirement = Retirement::plan(wt, registration, ctx.repo.layout.ref_storage)?;
        let contents = pins.contents(&retirement)?;
        let modified = || {
            Error::invalid(format!(
                "'{}' contains modified or untracked files, use --force to delete it",
                src.to_string_lossy()
            ))
        };
        let preflight = force == 0 && status_runs_programs(ctx, wt)?;
        if preflight {
            if dirty(ctx, wt, true)? {
                return Err(modified());
            }
            retirement.refreshed()?;
        }
        let source = retirement.reserve(force)?;
        let mut refused = false;
        // A peer can edit the checkout until this point. Check without writing another index.
        let removed = source.remove(pins, contents, !preflight, || {
            if force == 0 && dirty(ctx, wt, false)? {
                refused = !preflight;
                return Err(Error::invalid("worktree changed during removal"));
            }
            accessible()
        });
        if refused {
            // As in Git, a refusal leaves a refreshed index. The reservation is released.
            dirty(ctx, wt, true)?;
            return Err(modified());
        }
        removed?;
    }
    Ok(ExitStatus::Success)
}
