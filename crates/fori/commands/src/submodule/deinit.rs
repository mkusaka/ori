//! Deinitialization leaves the module repository intact. Only remove files
//! inventoried through a checked directory handle, never a recursive path.
use super::{Selection, foreach, mapping, sync};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    effects::{
        index::{Action, LockedIndex, Updates},
        submodule::Deinit,
    },
    output_error,
    prune_packed::Stamp,
    rev_parse, revision, sparse_checkout, stage,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_repo::Repository;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], quiet: bool, helper: bool) -> Result<ExitStatus> {
    let super::options::Arguments { force, all, quiet, operands: paths, .. } =
        match super::options::parse(ctx, b"deinit", args, helper, quiet, false)? {
            Ok(options) => options,
            Err(status) => return Ok(status),
        };
    if !all && paths.is_empty() {
        return Err(Error::invalid("Use '--all' if you really want to deinitialize all submodules"));
    }
    if all && !paths.is_empty() {
        eprint!("error: pathspec and --all are incompatible\n{}", super::options::DEINIT);
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &paths, quiet, force),
        Format::Sha256 => execute::<Sha256>(ctx, &paths, quiet, force),
    }
}

struct ChildGuard<H: HashKind> {
    index: crate::effects::index::Reservation,
    layout: fori_repo::Layout,
    head: fori_refs::Resolved<H>,
    config: Option<Stamp>,
}

impl<H: HashKind> ChildGuard<H> {
    fn check(&self) -> Result<()> {
        self.index.check_deinit(&self.layout.index_file)?;
        if revision::head::<H>(&self.layout)? != self.head
            || Stamp::get(&self.layout.git_dir.join("config"))? != self.config
        {
            return Err(Error::invalid("submodule HEAD or config changed during deinit"));
        }
        Ok(())
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, paths: &[OsString], quiet: bool, force: bool) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let parent = super::fresh::Parent::capture(ctx)?;
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let check_parent = || {
        parent.check(&ctx.repo)?;
        if revision::head::<H>(&ctx.repo.layout)? != head {
            return Err(Error::invalid("superproject HEAD changed during deinit"));
        }
        Ok(())
    };
    let (snapshot, _) = sparse_checkout::read_expanded::<H>(ctx)?;
    let manifest = mapping::load(ctx, &snapshot)?;
    let modules = mapping::by_path(&manifest)?;
    let mut selection = Selection::new(ctx, paths)?;
    let Some(links) = selection.gitlinks(&snapshot.index, paths)? else { return Ok(ExitStatus::Failure) };
    let mut staged = std::collections::HashSet::new();
    if !force {
        stage::changes(&ctx.objects::<H>()?, head.id, &snapshot.index, false, |change| {
            if modules.contains_key(change.path) {
                staged.insert(change.path.to_vec());
            }
            Ok(())
        })?;
    }
    let mut work = Vec::new();
    let mut children = Vec::new();
    let mut edits = Vec::new();
    let mut messages = Vec::new();
    let mut warnings = Vec::new();
    let config_path = ctx.repo.layout.common_dir.join("config");
    let (original, _) = sync::read(&config_path)?;
    let mut config = original.clone();
    let mut new = Vec::new();
    for slot in links {
        let entry = snapshot.index.entry(slot)?;
        if entry.stage != 0 {
            return Err(Error::unsupported("deinit unmerged submodule"));
        }
        let Some(module) = modules.get(entry.path) else { continue };
        let dir = mapping::directory(root, entry.path)?;
        let display = rev_parse::relative(&ctx.cwd, &dir);
        let mut unset = false;
        let request =
            Request::Pair { key: b"core.worktree", value: None, matcher: Matcher::Any, all: true, append: false };
        let action = if foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_some() {
            use super::children::{Check, Child};
            // A checkout from before the path extension needs its gitdir recorded first.
            mapping::admin(&ctx.repo, module.name)?;
            let repo = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::Exclusive)?.repo;
            let migration = if repo.layout.git_dir == dir.join(".git") {
                if paths.len() != 1 || paths[0].as_bytes() != entry.path {
                    return Err(Error::unsupported("deinit requires one literal embedded path"));
                }
                Some(super::children::absorb(ctx, entry.path)?)
            } else {
                None
            };
            let child_config = Stamp::get(&repo.layout.git_dir.join("config"))?;
            let (file, old) = if let Some(plan) = &migration {
                let (target, bytes) = plan.deinit_target()?;
                (target.join("config"), bytes.to_vec())
            } else {
                let file = repo.layout.git_dir.join("config");
                let (bytes, _) = sync::read(&file)?;
                (file, bytes)
            };
            new.clear();
            if config::edit::rewrite(&old, request, &mut new)? == Outcome::Changed {
                edits.push((file, old, std::mem::take(&mut new)));
                unset = true;
            }
            let child_head = revision::head::<H>(&repo.layout)?;
            let (action, repo, image) = Removal::check(&dir, repo, entry.id, force, &display, ctx)?;
            if staged.contains(entry.path) {
                // An embedded repository must survive even when the staged gitlink vetoes removal.
                if let Some(plan) = migration {
                    plan.apply()?;
                }
                return Err(Error::invalid(format!(
                    "Submodule work tree '{}' contains local modifications; use '-f' to discard them",
                    String::from_utf8_lossy(&display)
                )));
            }
            children.push((repo, dir.clone(), image, migration, child_head, child_config));
            action
        } else if dir.exists() {
            if dir.read_dir().map_err(|e| Error::io("inspect", &dir, e))?.next().is_some() {
                return Err(Error::unsupported("deinit nonempty unpopulated directory"));
            }
            let admin = mapping::admin(&ctx.repo, module.name)?;
            let file = admin.join("config");
            if !file.try_exists().map_err(|e| Error::io("inspect", &file, e))? {
                return Err(Error::unsupported("deinit missing submodule config"));
            }
            let (old, _) = sync::read(&file)?;
            new.clear();
            if config::edit::rewrite(&old, request, &mut new)? != Outcome::Missing {
                let repo = Repository::discover_absorbed(&admin, &ctx.overrides)?;
                if repo.layout.git_dir != admin
                    || repo.layout.common_dir != admin
                    || repo.layout.format != H::FORMAT
                    || repo.config.all("core.worktree").count() != 1
                    || repo.config.get("core.worktree") != Some(&rev_parse::relative(&admin, &dir))
                    || !admin
                        .join("worktrees")
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(Error::unsupported("deinit disconnected worktree"));
                }
                edits.push((file, old, std::mem::take(&mut new)));
                unset = true;
            }
            Removal::Empty(dir.clone(), identity(&dir)?)
        } else {
            let parent = dir
                .parent()
                .filter(|path| path.is_dir())
                .ok_or_else(|| Error::unsupported("deinit missing parent directory"))?;
            Removal::Create(dir.clone(), identity(parent)?)
        };
        if !unset && !matches!(action, Removal::Create(..)) {
            warnings.extend_from_slice(b"warning: Could not unset core.worktree setting in submodule '");
            warnings.extend_from_slice(entry.path);
            warnings.extend_from_slice(b"'\n");
        }
        if !quiet && !matches!(action, Removal::Create(..)) {
            messages.extend_from_slice(b"Cleared directory '");
            messages.extend_from_slice(&display);
            messages.extend_from_slice(b"'\n");
        }
        work.push(action);
        let key = [b"submodule.".as_slice(), module.name].concat();
        new.clear();
        if config::edit::rewrite(&config, Request::Section { old: &key, new: None }, &mut new)? == Outcome::Changed {
            std::mem::swap(&mut config, &mut new);
            if !quiet {
                for s in [
                    b"Submodule '".as_slice(),
                    module.name,
                    b"' (",
                    module.url.unwrap_or(b"(null)"),
                    b") unregistered for path '",
                    &display,
                    b"'\n",
                ] {
                    messages.extend_from_slice(s);
                }
            }
        }
    }
    // Even creating and dropping a lock changes directory timestamps. All
    // unsupported cases must be resolved before acquiring the first one.
    if config != original {
        edits.push((config_path, original, config));
    }
    // A peer can stage a change without touching any of the inventoried files.
    let mut guards = std::collections::BTreeMap::new();
    for (repo, dir, image, migration, child_head, mut child_config) in children {
        let mut sink = std::io::sink();
        let mut child = super::children::context(repo, dir.clone(), &[], &mut sink);
        if let Some(plan) = migration {
            // The embedded lock cannot move with the repository. Validate before moving,
            // then reserve the very same index at the verified new location.
            crate::effects::index::check_write_config(&child)?;
            let [Removal::Files { admin, files, .. }] = work.as_mut_slice() else {
                return Err(Error::unsupported("mixed embedded deinit"));
            };
            check_parent()?;
            *admin = plan.deinit_target()?.0.to_owned();
            plan.apply()?;
            child.repo = Repository::discover_child(&dir, &ctx.overrides)?;
            if child.repo.layout.git_dir != *admin || child.repo.layout.worktree.as_ref() != Some(&dir) {
                return Err(Error::invalid("submodule changed during absorption"));
            }
            child_config = Stamp::get(&admin.join("config"))?;
            let dot = dir.join(".git");
            files.push((OsString::from(".git"), dot.symlink_metadata().map_err(|e| Error::io("inspect", &dot, e))?));
        }
        let index = LockedIndex::reserve(&child, &image)?;
        index.check_deinit(&child.repo.layout.index_file)?;
        guards.insert(dir, ChildGuard { index, layout: child.repo.layout, head: child_head, config: child_config });
    }
    let configs = Deinit::prepare(edits)?;
    // Validate the whole batch before clearing even the first sibling.
    for action in &work {
        action.verify()?;
    }
    for guard in guards.values() {
        guard.check()?;
    }
    configs.check()?;
    for action in work {
        check_parent()?;
        action.verify()?;
        if let Removal::Files { path, .. } = &action {
            guards.get(path).ok_or_else(|| Error::invalid("missing submodule reservation"))?.check()?;
        }
        action.apply(&configs)?;
    }
    configs.publish()?;
    for guard in guards.into_values() {
        guard.index.release_submodule()?;
    }
    std::io::stderr().write_all(&warnings).map_err(output_error)?;
    ctx.out.write_all(&messages).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

enum Removal {
    Create(PathBuf, (u64, u64)),
    Empty(PathBuf, (u64, u64)),
    Files { path: PathBuf, admin: PathBuf, dir: File, files: Vec<(OsString, std::fs::Metadata)> },
}
impl Removal {
    fn check<H: HashKind>(
        path: &Path,
        repo: Repository,
        target: Id<H>,
        force: bool,
        display: &[u8],
        parent: &Context<'_>,
    ) -> Result<(Self, Repository, stage::Snapshot<H>)> {
        let hints = parent.repo.config.boolean("advice.rmhints", true)?;
        let modified = || {
            eprintln!("error: the following file has local modifications:\n    {}", String::from_utf8_lossy(display));
            if hints {
                eprintln!("(use --cached to keep the file, or -f to force removal)");
            }
            Error::invalid(format!(
                "Submodule work tree '{}' contains local modifications; use '-f' to discard them",
                String::from_utf8_lossy(display)
            ))
        };
        let image = stage::Snapshot::<H>::read(&repo.layout.index_file)?;
        if !force && revision::head::<H>(&repo.layout)?.id != Some(target) {
            return Err(modified());
        }
        let dir = File::from(
            fs::open(path, OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
                .map_err(|e| Error::io("open", path, e.into()))?,
        );
        let mut entries = fs::Dir::read_from(&dir).map_err(|e| Error::io("inspect", path, e.into()))?;
        let mut files = Vec::new();
        let mut data = Vec::new();
        let mut cursor = image.index.cursor();
        let mut untracked = false;
        let mut updates = Updates::for_image(&image);
        let embedded = repo.layout.git_dir == path.join(".git");
        let mut dot = None;
        while let Some(row) = entries.read() {
            let row = row.map_err(|e| Error::io("inspect", path, e.into()))?;
            let name = row.file_name().to_bytes();
            if matches!(name, b"." | b"..") || embedded && name == b".git" {
                continue;
            }
            let mut file = regular(&dir, name)?;
            let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
            if name == b".git" {
                dot = Some(meta);
                continue;
            }
            let Some(entry) = cursor.get(name, 0)? else {
                if force {
                    if name.ends_with(b".lock") || meta.nlink() != 1 {
                        return Err(Error::unsupported("deinit busy or shared file"));
                    }
                    files.push((OsStr::from_bytes(name).to_owned(), meta));
                }
                untracked = true;
                continue;
            };
            if !matches!(entry.mode, 0o100644 | 0o100755) || entry.flags.intent_to_add || entry.flags.skip_worktree {
                return Err(Error::unsupported("deinit special index entry"));
            }
            if !force {
                data.clear();
                const LIMIT: u64 = 64 * 1024 * 1024;
                if (&mut file).take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read", path, e))? as u64
                    > LIMIT
                    || hash_object::<H>(ObjectKind::Blob, &data)? != entry.id
                    || (meta.mode() & 0o100 != 0) != (entry.mode == 0o100755)
                {
                    return Err(modified());
                }
                let stat = fori_index::StatData::from(&meta);
                if !entry.stat.matches(&stat, repo.policies()?.stat) {
                    updates.push(name, Action::Refresh(stat));
                }
            }
            files.push((OsStr::from_bytes(name).to_owned(), meta));
        }
        if !force && image.index.slots().count() != files.len() {
            return Err(Error::unsupported("deinit missing files"));
        }
        let mut sink = std::io::sink();
        let mut child = super::children::context(repo, path.to_owned(), &[], &mut sink);
        if !force {
            if untracked {
                // The dirtiness check refreshes clean tracked paths even when loose files veto removal.
                child.optional_locks = parent.optional_locks;
                if !updates.is_empty()
                    && let Some(index) = LockedIndex::optional(&child, image)
                {
                    index.check(&child, updates)?.publish_sparse(&child, None, || Ok(Vec::new()))?;
                }
                return Err(modified());
            }
            let objects = child.objects::<H>()?;
            let tree = revision::tree(&objects, target, &mut data)?;
            if !fori_diff::merge::staged_paths(&stage::Store(&objects), tree, &image.index)?.is_empty() {
                return Err(modified());
            }
        }
        if !embedded {
            files.push((OsString::from(".git"), dot.ok_or_else(|| Error::invalid("missing submodule gitfile"))?));
        }
        let admin = child.repo.layout.git_dir.clone();
        Ok((Self::Files { path: path.to_owned(), admin, dir, files }, child.repo, image))
    }
    fn verify(&self) -> Result<()> {
        let changed = || Error::invalid("submodule directory changed during deinit");
        match self {
            Self::Create(path, expected) => {
                let parent = path.parent().ok_or_else(changed)?;
                if identity(parent)? != *expected
                    || !path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(changed());
                }
                crate::worktree::writable(parent)?;
            }
            Self::Empty(path, expected) => {
                if identity(path)? != *expected
                    || path.read_dir().map_err(|e| Error::io("inspect", path, e))?.next().is_some()
                {
                    return Err(changed());
                }
            }
            Self::Files { path, admin, dir, files } => {
                if !crate::effects::registration::unchanged(path, dir)
                    || Repository::resolve_child_git_dir(path)?.as_ref() != Some(admin)
                {
                    return Err(changed());
                }
                crate::worktree::writable(path)?;
                check_count(path, dir, files.len())?;
                for (name, meta) in files {
                    Deinit::check_entry(dir, name, meta)?;
                }
            }
        }
        Ok(())
    }

    fn apply(self, configs: &Deinit) -> Result<()> {
        match self {
            Self::Create(path, _) => configs.create(path),
            Self::Empty(..) => Ok(()),
            Self::Files { path, admin, dir, files } => configs.clear(&path, &admin, dir, files),
        }
    }
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let meta = path.symlink_metadata().map_err(|e| Error::io("inspect", path, e))?;
    if !meta.is_dir() {
        return Err(Error::invalid("expected submodule directory"));
    }
    Ok((meta.dev(), meta.ino()))
}

pub(crate) fn check_count(path: &Path, dir: &File, expected: usize) -> Result<()> {
    let inspect = |e: rustix::io::Errno| Error::io("inspect", path, e.into());
    let mut count = 0;
    for entry in fs::Dir::read_from(dir).map_err(inspect)? {
        if !matches!(entry.map_err(inspect)?.file_name().to_bytes(), b"." | b"..") {
            count += 1;
        }
    }
    if count != expected {
        return Err(Error::invalid("submodule contents changed during deinit"));
    }
    Ok(())
}

pub(crate) fn regular(dir: &File, name: &[u8]) -> Result<File> {
    let info = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| Error::io("inspect", OsStr::from_bytes(name), e.into()))?;
    if fs::FileType::from_raw_mode(info.st_mode) != fs::FileType::RegularFile {
        return Err(Error::unsupported("deinit nonregular or nested path"));
    }
    let fd =
        fs::openat(dir, name, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())
            .map_err(|e| Error::io("open", OsStr::from_bytes(name), e.into()))?;
    Ok(File::from(fd))
}
