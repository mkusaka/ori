//! Deinitialization leaves the module repository intact. Only remove files
//! inventoried through a checked directory handle, never a recursive path.
use super::{Selection, foreach, mapping, sync};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    output_error, rev_parse, revision, sparse_checkout, stage,
};
use fori_core::{Error, FileMode, Format, HashKind, Id, Lock, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_repo::Repository;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], mut quiet: bool) -> Result<ExitStatus> {
    let mut force = false;
    let mut all = false;
    let mut paths = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"-q" | b"--quiet" => quiet = true,
            b"-f" | b"--force" => force = true,
            b"--all" => all = true,
            b"--" => {
                paths.extend(iter.cloned());
                break;
            }
            a if a.starts_with(b"-") => return Err(Error::unsupported("submodule deinit option")),
            _ => paths.push(arg.clone()),
        }
    }
    if !all && paths.is_empty() {
        return Err(Error::invalid("Use '--all' if you really want to deinitialize all submodules"));
    }
    if all && !paths.is_empty() {
        eprintln!("error: pathspec and --all are incompatible");
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &paths, quiet, force),
        Format::Sha256 => execute::<Sha256>(ctx, &paths, quiet, force),
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, paths: &[OsString], quiet: bool, force: bool) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let (snapshot, _) = sparse_checkout::read_expanded::<H>(ctx)?;
    let manifest = mapping::load(ctx, &snapshot)?;
    let modules = mapping::by_path(&manifest)?;
    let mut selection = Selection::new(ctx, paths)?;
    let mut work = Vec::new();
    let mut edits = Vec::new();
    let mut messages = Vec::new();
    let mut warnings = Vec::new();
    let config_path = ctx.repo.layout.common_dir.join("config");
    let (original, _) = sync::read(&config_path)?;
    let mut config = original.clone();
    let mut new = Vec::new();
    for slot in snapshot.index.slots() {
        let entry = snapshot.index.entry(slot)?;
        if !selection.selected(entry.path)? || entry.mode != 0o160000 {
            continue;
        }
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
            if dir.join(".git").is_dir() {
                return Err(Error::unsupported("deinit requires absorption"));
            }
            let repo = Repository::discover_child(&dir, &ctx.overrides)?;
            if repo.layout.worktree.as_deref() != Some(&dir)
                || repo.layout.format != H::FORMAT
                || repo.layout.git_dir != repo.layout.common_dir
                || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&repo.layout.git_dir)
            {
                return Err(Error::invalid("unexpected submodule repository"));
            }
            let file = repo.layout.git_dir.join("config");
            let (old, _) = sync::read(&file)?;
            new.clear();
            if config::edit::rewrite(&old, request, &mut new)? == Outcome::Changed {
                edits.push((file, old, std::mem::take(&mut new)));
                unset = true;
            }
            Removal::check(&dir, repo, entry.id, force)?
        } else if dir.exists() {
            if dir.read_dir().map_err(|e| Error::io("inspect", &dir, e))?.next().is_some() {
                return Err(Error::unsupported("deinit nonempty unpopulated directory"));
            }
            let modules = mapping::directory(&ctx.repo.layout.common_dir, b"modules")?;
            let file = mapping::directory(&modules, module.name)?.join("config");
            if !file.try_exists().map_err(|e| Error::io("inspect", &file, e))? {
                return Err(Error::unsupported("deinit missing submodule config"));
            }
            let (old, _) = sync::read(&file)?;
            new.clear();
            if config::edit::rewrite(&old, request, &mut new)? != Outcome::Missing {
                return Err(Error::unsupported("deinit disconnected worktree"));
            }
            Removal::Empty
        } else {
            if !dir.parent().is_some_and(Path::is_dir) {
                return Err(Error::unsupported("deinit missing parent directory"));
            }
            Removal::Create(dir.clone())
        };
        if !unset && !matches!(action, Removal::Create(_)) {
            warnings.extend_from_slice(b"warning: Could not unset core.worktree setting in submodule '");
            warnings.extend_from_slice(entry.path);
            warnings.extend_from_slice(b"'\n");
        }
        if !quiet && !matches!(action, Removal::Create(_)) {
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
    selection.finish()?;
    // Even creating and dropping a lock changes directory timestamps. All
    // unsupported cases must be resolved before acquiring the first one.
    if config != original {
        edits.push((config_path, original, config));
    }
    let mut locks = Vec::new();
    for (path, before, after) in edits {
        let mut lock = Lock::take(&path, FileMode::Private)?;
        let (current, mode) = sync::read(&path)?;
        if current != before {
            return Err(Error::invalid("configuration changed during deinit"));
        }
        lock.write_all(&after).map_err(|e| Error::io("write", &path, e))?;
        lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", &path, e))?;
        locks.push(lock);
    }
    for action in work {
        action.apply()?;
    }
    for lock in locks {
        lock.commit()?;
    }
    std::io::stderr().write_all(&warnings).map_err(output_error)?;
    ctx.out.write_all(&messages).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

enum Removal {
    Create(PathBuf),
    Empty,
    Files { dir: File, files: Vec<(OsString, std::fs::Metadata)> },
}
impl Removal {
    fn check<H: HashKind>(path: &Path, repo: Repository, target: Id<H>, force: bool) -> Result<Self> {
        let image = stage::Snapshot::<H>::read(&repo.layout.index_file)?;
        if !force && revision::head::<H>(&repo.layout)?.id != Some(target) {
            return Err(Error::unsupported("deinit modified submodule HEAD"));
        }
        let dir = File::from(
            fs::open(path, OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
                .map_err(|e| Error::io("open", path, e.into()))?,
        );
        let mut entries = fs::Dir::read_from(&dir).map_err(|e| Error::io("inspect", path, e.into()))?;
        let mut files = Vec::new();
        let mut data = Vec::new();
        let mut cursor = image.index.cursor();
        let mut dot = None;
        while let Some(row) = entries.read() {
            let row = row.map_err(|e| Error::io("inspect", path, e.into()))?;
            let name = row.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            let mut file = regular(&dir, name)?;
            let meta = file.metadata().map_err(|e| Error::io("inspect", path, e))?;
            if name == b".git" {
                dot = Some(meta);
                continue;
            }
            let Some(entry) = cursor.get(name, 0)? else { return Err(Error::unsupported("deinit untracked files")) };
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
                    return Err(Error::unsupported("deinit modified file or conversion"));
                }
            }
            files.push((OsStr::from_bytes(name).to_owned(), meta));
        }
        if image.index.slots().count() != files.len() {
            return Err(Error::unsupported("deinit missing files"));
        }
        if !force {
            let mut sink = std::io::sink();
            let child = Context {
                repo,
                cwd: path.to_owned(),
                out: &mut sink,
                optional_locks: false,
                overrides: Vec::new(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            let objects = child.objects::<H>()?;
            let tree = revision::tree(&objects, target, &mut data)?;
            if !fori_diff::merge::staged_paths(&stage::Store(&objects), tree, &image.index)?.is_empty() {
                return Err(Error::unsupported("deinit staged changes"));
            }
        }
        files.push((OsString::from(".git"), dot.ok_or_else(|| Error::invalid("missing submodule gitfile"))?));
        Ok(Self::Files { dir, files })
    }
    fn apply(self) -> Result<()> {
        match self {
            Self::Create(path) => std::fs::create_dir(&path).map_err(|e| Error::io("create", path, e)),
            Self::Empty => Ok(()),
            Self::Files { dir, files } => {
                for (name, before) in files {
                    let now = regular(&dir, name.as_bytes())
                        .map_err(|_| Error::invalid("submodule changed during deinit"))?
                        .metadata()
                        .map_err(|e| Error::io("inspect", &name, e))?;
                    if before.dev() != now.dev()
                        || before.ino() != now.ino()
                        || before.ctime() != now.ctime()
                        || before.ctime_nsec() != now.ctime_nsec()
                        || before.len() != now.len()
                    {
                        return Err(Error::invalid("submodule changed during deinit"));
                    }
                    fs::unlinkat(&dir, &name, AtFlags::empty()).map_err(|e| Error::io("remove", &name, e.into()))?;
                }
                Ok(())
            }
        }
    }
}
fn regular(dir: &File, name: &[u8]) -> Result<File> {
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
