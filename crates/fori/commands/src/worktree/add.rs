//! Create an independent registration and populate its index through the same
//! one-tree checkout as reset --hard. Never backdate the new worktree files.
use super::{Context, Error, ExitStatus, HashKind, RefName, RefStore, Result, fs, refs};
use crate::{branch, reset, revision};
use fori_core::{FileMode, TempFile};
use fori_refs::{Change, Edit, Expected, Follow};
use fori_repo::{RefStorage, Repository};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn put(file: &Path, bytes: &[u8]) -> Result<()> {
    let parent = file.parent().ok_or_else(|| Error::invalid("invalid worktree metadata path"))?;
    let mut tmp = TempFile::new(parent, FileMode::Normal)?;
    tmp.write_all(bytes).map_err(|e| Error::io("write worktree metadata", file, e))?;
    tmp.persist_new(file)
}
fn mkdir(dir: &Path) -> Result<()> {
    fs::create_dir(dir).map_err(|e| Error::io("create worktree directory", dir, e))
}

fn allocate(common: &Path, basename: &OsStr) -> Result<PathBuf> {
    let parent = common.join("worktrees");
    match fs::create_dir(&parent) {
        Ok(()) => (),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists && parent.symlink_metadata().is_ok_and(|m| m.is_dir()) => {
        }
        Err(e) => return Err(Error::io("create worktrees", parent, e)),
    }
    for serial in 0..10000 {
        let mut name = basename.to_owned();
        if serial != 0 {
            name.push(serial.to_string());
        }
        let dir = parent.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Error::io("create worktree registration", dir, e)),
        }
    }
    Err(Error::invalid("too many worktrees of this name"))
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut detach, mut replace, mut checkout, mut quiet) = (false, false, true, false);
    let mut create = None;
    let mut path = None;
    let mut rev = None;
    let mut locked = false;
    let mut orphan = false;
    let mut force = false;
    let mut reason = None;
    let mut track = None;
    let mut guess = ctx.repo.config.boolean("worktree.guessremote", false)?;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--detach" | b"-d" => detach = true,
            b"--orphan" => orphan = true,
            b"--force" | b"-f" => force = true,
            b"--checkout" => checkout = true,
            b"--guess-remote" => guess = true,
            b"--no-guess-remote" => guess = false,
            b"--track" | b"--track=direct" | b"--track=inherit" | b"--no-track" => track = Some(arg.clone()),
            b"-q" | b"--quiet" => quiet = true,
            b"--no-checkout" => checkout = false,
            b"--lock" => locked = true,
            b"--reason" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                reason = Some(value.as_bytes());
            }
            b"-" if path.is_some() && rev.is_none() => rev = Some(arg.as_os_str()),
            b"-b" | b"-B" => {
                replace = arg == "-B";
                let Some(name) = args.next() else { return Ok(ExitStatus::Usage) };
                create = Some(name.as_os_str());
            }
            s if s.starts_with(b"-") => return Err(Error::unsupported("worktree add option")),
            _ if path.is_none() => path = Some(ctx.cwd.join(arg)),
            _ if rev.is_none() => rev = Some(arg.as_os_str()),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let Some(path) = path else { return Ok(ExitStatus::Usage) };
    let basename = path.file_name().ok_or_else(|| Error::invalid("invalid worktree name"))?;
    if orphan && (detach || !checkout || rev.is_some() || track.is_some()) {
        return Err(Error::invalid("incompatible options for orphan worktree"));
    }
    if detach && create.is_some() {
        return Err(Error::invalid("cannot use -b with --detach"));
    }
    if !basename.as_bytes().iter().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b)) || basename == ".git" {
        return Err(Error::unsupported("worktree name normalization"));
    }
    if reason.is_some() && !locked {
        return Err(Error::invalid("the option '--reason' requires '--lock'"));
    }
    let existing = match path.symlink_metadata() {
        Ok(meta)
            if meta.is_dir()
                && fs::read_dir(&path).map_err(|e| Error::io("inspect worktree", &path, e))?.next().is_none() =>
        {
            Some(meta)
        }
        Ok(_) => return Err(Error::invalid(format!("'{}' already exists", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io("inspect worktree", &path, e)),
    };
    for key in ["core.sparsecheckout", "worktree.userelativepaths", "extensions.worktreeconfig", "submodule.recurse"] {
        if ctx.repo.config.boolean(key, false)? {
            return Err(Error::unsupported("worktree add configuration"));
        }
    }
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"].iter().any(|k| std::env::var_os(k).is_some()) {
        return Err(Error::unsupported("worktree environment overrides"));
    }
    let store = refs::store::<H>(ctx)?;
    let previous;
    if rev == Some(OsStr::new("-")) {
        previous = crate::switch::previous(&*store)?;
        rev = Some(OsStr::from_bytes(&previous));
    }
    let mut start = rev.unwrap_or(OsStr::new("HEAD"));
    let mut branch_name = None;
    let remote;
    if !detach && create.is_none() && !orphan {
        let short = rev.unwrap_or(basename);
        let full = [b"refs/heads/".as_slice(), short.as_bytes()].concat();
        if let Ok(name) = RefName::new(&full)
            && store.resolve(name)?.id.is_some()
        {
            if !force {
                if store.resolve(RefName::new(b"HEAD")?)?.name == full && ctx.repo.layout.worktree.is_some() {
                    return Err(Error::invalid("branch is already checked out"));
                }
                super::check_branch(ctx, &*store, &full)?;
            }
            start = short;
            branch_name = Some(full);
        } else if (rev.is_some() || guess)
            && let Some(found) = crate::switch::remote_for(ctx, &*store, short.as_bytes())?
        {
            remote = found;
            start = OsStr::from_bytes(&remote);
            create = Some(short);
        } else if rev.is_none() {
            create = Some(basename);
        }
    }
    if track.is_some() && create.is_none() {
        return Err(Error::invalid("--track requires a new branch"));
    }
    if create.is_some() && start == "HEAD" && rev.is_none() && store.resolve(RefName::new(b"HEAD")?)?.id.is_none() {
        if !checkout {
            return Err(Error::unsupported("unborn worktree without checkout"));
        }
        orphan = true;
    }
    let objects = ctx.objects::<H>()?;
    let id = if orphan {
        let label = create.take().unwrap_or(basename);
        let full = [b"refs/heads/".as_slice(), label.as_bytes()].concat();
        if label == "HEAD" || label.as_bytes().starts_with(b"-") || store.resolve(RefName::new(&full)?)?.id.is_some() {
            return Err(Error::invalid("invalid or existing orphan branch"));
        }
        crate::effects::index::check_write_config(ctx)?;
        branch_name = Some(full);
        fori_core::Id::null()
    } else {
        let id = revision::resolve::<H>(ctx, start.as_bytes())?.id;
        fori_history::peel(&objects, id, fori_history::Peel::To(fori_core::ObjectKind::Commit), &mut Vec::new())?.0
    };
    if checkout && !orphan {
        let tree = revision::tree(&objects, id, &mut Vec::new())?;
        crate::checkout_index::preflight_tree(ctx, &objects, tree)?;
    }
    let committer = ctx.repo.config.committer()?;
    let policy = ctx.repo.policies()?;
    let (loose, packed, table, factor, sync) = (
        policy.loose_timeout,
        policy.packed_timeout,
        policy.table_timeout,
        policy.geometric_factor,
        policy.storage.fsync_reference,
    );
    if let Some(name) = create {
        let full = [b"refs/heads/".as_slice(), name.as_bytes()].concat();
        RefName::new(&full)?;
        let mut branch_args = Vec::new();
        if let Some(option) = track {
            branch_args.push(option);
        }
        if quiet {
            branch_args.push(OsString::from("-q"));
        }
        if replace {
            branch_args.push(OsString::from("-f"));
        }
        branch_args.push(name.to_owned());
        branch_args.push(start.to_owned());
        let status = branch::run(ctx, &branch_args)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
        branch_name = Some(full);
    }
    let common = &ctx.repo.layout.common_dir;
    let dir = allocate(common, basename)?;
    let lock = dir.join("locked");
    let reason = if locked { reason.unwrap_or(b"added with --lock") } else { b"initializing" };
    put(&lock, &[reason, b"\n"].concat())?;
    if let Some(saved) = existing {
        use std::os::unix::fs::MetadataExt;
        let current = path.symlink_metadata().map_err(|e| Error::io("inspect worktree", &path, e))?;
        if (saved.dev(), saved.ino()) != (current.dev(), current.ino())
            || fs::read_dir(&path).map_err(|e| Error::io("inspect worktree", &path, e))?.next().is_some()
        {
            return Err(Error::invalid("worktree directory changed"));
        }
    } else {
        mkdir(&path)?;
    }
    let root = path.canonicalize().map_err(|e| Error::io("resolve worktree", &path, e))?;
    mkdir(&dir.join("refs"))?;
    put(&dir.join("commondir"), b"../..\n")?;
    put(&dir.join("gitdir"), &[root.as_os_str().as_bytes(), b"/.git\n"].concat())?;
    put(&root.join(".git"), &[b"gitdir: ".as_slice(), dir.as_os_str().as_bytes(), b"\n"].concat())?;
    let child_store: Box<dyn RefStore<H>> = match ctx.repo.layout.ref_storage {
        RefStorage::Files => {
            Box::new(fori_refs::Files::new(&dir, common).with_lock_timeouts(loose, packed).with_fsync(sync))
        }
        RefStorage::Reftable => {
            mkdir(&dir.join("reftable"))?;
            put(&dir.join("reftable/tables.list"), b"")?;
            put(&dir.join("refs/heads"), b"this repository uses the reftable format\n")?;
            put(&dir.join("HEAD"), b"ref: refs/heads/.invalid\n")?;
            Box::new(
                fori_refs::Reftable::with_common_dir(&dir, common)
                    .with_lock_timeout(table)
                    .with_geometric_factor(factor)
                    .with_fsync(sync),
            )
        }
    };
    let change = match branch_name.as_deref() {
        Some(name) => Change::Symbolic(RefName::new(name)?),
        None => Change::Set(id),
    };
    let edit = Edit {
        name: RefName::new(b"HEAD")?,
        change,
        expected: Expected::Missing,
        follow: Follow::NoDeref,
        message: b"",
    };
    refs::publish_as(ctx, &*child_store, &[edit], &committer)?;
    if orphan {
        refs::publish_as(ctx, &*child_store, &[Edit { expected: Expected::Any, ..edit }], &committer)?;
    }
    let status = if checkout {
        let repo = Repository::discover(&root, &ctx.overrides)?;
        if repo.layout.git_dir != dir || repo.layout.worktree.as_ref() != Some(&root) {
            return Err(Error::invalid("new worktree registration changed"));
        }
        let mut child = Context {
            repo,
            out: ctx.out,
            cwd: root,
            optional_locks: ctx.optional_locks,
            overrides: ctx.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        if orphan {
            let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
            crate::switch::transition(&child, &objects, None, empty, crate::switch::Operation::Discard, true)?;
            crate::switch::clear_state(&child, &*child_store, &committer)?;
            ExitStatus::Success
        } else {
            let mut options = vec![OsString::from("--hard")];
            if quiet {
                options.push(OsString::from("-q"));
            }
            let status = reset::run(&mut child, &options)?;
            if status == ExitStatus::Success { crate::switch::post_checkout(&child, None, id, true)? } else { status }
        }
    } else {
        ExitStatus::Success
    };
    if !locked {
        fs::remove_file(&lock).map_err(|e| Error::io("unlock worktree", lock, e))?;
    }
    Ok(status)
}
