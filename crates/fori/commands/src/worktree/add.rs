//! Create an independent registration and populate its index through the same
//! one-tree checkout as reset --hard. Never backdate the new worktree files.
use super::{Context, Error, ExitStatus, HashKind, RefName, RefStore, Result, fs, refs};
use crate::{branch, effects::hooks::Hook, reset, revision};
use fori_core::{FileMode, TempFile};
use fori_refs::{Change, Edit, Expected, Follow};
use fori_repo::{RefStorage, Repository};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

// Pin the identities of the new registration and gitfile across hooks and
// filters. Never remove a replacement, or recursively erase a checkout root
// that may now contain somebody else's files.
struct Pending<'a> {
    dir: &'a Path,
    registration: fs::File,
    lock: Option<fs::File>,
    link: Option<(PathBuf, fs::File)>,
    active: bool,
}

pub(super) fn pin(path: &Path) -> Result<fs::File> {
    fs::File::open(path).map_err(|e| Error::io("open worktree metadata", path, e))
}

pub(super) fn unchanged(path: &Path, file: &fs::File) -> bool {
    matches!((path.symlink_metadata(), file.metadata()), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

impl Pending<'_> {
    fn owned(&self) -> bool {
        unchanged(self.dir, &self.registration)
            && self.lock.as_ref().is_none_or(|file| unchanged(&self.dir.join("locked"), file))
            && self.link.as_ref().is_none_or(|(path, file)| unchanged(path, file))
    }

    fn finish(mut self, locked: bool) -> Result<()> {
        self.active = false;
        if !self.owned() {
            return Err(Error::invalid("worktree registration changed"));
        }
        if !locked {
            let lock = self.dir.join("locked");
            fs::remove_file(&lock).map_err(|e| Error::io("unlock worktree", lock, e))?;
        }
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.active || !self.owned() {
            return;
        }
        if let Some((path, _)) = &self.link {
            if fs::remove_file(path).is_err() {
                return;
            }
            if let Some(root) = path.parent() {
                let _ = fs::remove_dir(root);
            }
        }
        let _ = fs::remove_dir_all(self.dir);
    }
}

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

pub(super) enum RelativeLinks {
    Upgrade,
    Enable,
    Enabled,
}

// Repository format comes from the common config alone, never a command
// override. An unknown v0 extension could make a v1 repository unreadable.
pub(super) fn link_format(ctx: &Context<'_>, relative: bool) -> Result<Option<RelativeLinks>> {
    if !relative {
        return Ok(None);
    }
    let file = ctx.repo.layout.common_dir.join("config");
    if !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(Error::unsupported("relative worktrees without regular config"));
    }
    let data = fs::read(&file).map_err(|e| Error::io("read repository format", &file, e))?;
    let mut local = fori_repo::Config::default();
    local.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: Some(file) }, &data)?;
    let upgrade = local.integer("core.repositoryformatversion", 0)? == 0;
    if upgrade && local.entries().any(|(_, key, _)| key.starts_with(b"extensions.")) {
        return Err(Error::unsupported("repository format upgrade with extensions"));
    }
    Ok(Some(if upgrade {
        RelativeLinks::Upgrade
    } else if local.boolean("extensions.relativeworktrees", false)? {
        RelativeLinks::Enabled
    } else {
        RelativeLinks::Enable
    }))
}

pub(super) fn links(
    ctx: &Context<'_>,
    format: Option<RelativeLinks>,
    root: &Path,
    dir: &Path,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let link = root.join(".git");
    if let Some(format) = format {
        if matches!(format, RelativeLinks::Upgrade) {
            crate::config::set_local(ctx, b"core.repositoryformatversion", Some(b"1"))?;
        }
        if !matches!(format, RelativeLinks::Enabled) {
            crate::config::set_local(ctx, b"extensions.relativeWorktrees", Some(b"true"))?;
        }
        Ok((crate::rev_parse::relative(dir, &link), crate::rev_parse::relative(root, dir)))
    } else {
        Ok((link.as_os_str().as_bytes().to_vec(), dir.as_os_str().as_bytes().to_vec()))
    }
}

// A new checkout inherits worktree settings, but is never bare and must
// not inherit an explicit path pointing back at its creator's worktree.
fn inherited_config(ctx: &Context<'_>) -> Result<Option<Vec<u8>>> {
    use crate::config::{Matcher, Outcome, Request, edit};
    if !ctx.repo.config.boolean("extensions.worktreeconfig", false)? {
        return Ok(None);
    }
    let Some((config, mut bytes)) = super::per_tree_config(&ctx.repo.layout.git_dir)? else {
        return Ok(None);
    };
    for key in [b"core.bare".as_slice(), b"core.worktree"] {
        if key == b"core.bare" && !config.boolean("core.bare", false)? {
            continue;
        }
        let mut next = Vec::new();
        let request = Request::Pair { key, value: None, matcher: Matcher::Any, all: false, append: false };
        match edit::rewrite(&bytes, request, &mut next)? {
            Outcome::Changed => bytes = next,
            Outcome::Missing => (),
            Outcome::Multiple => return Err(Error::unsupported("multiple worktree config paths")),
        }
    }
    Ok(Some(bytes))
}

fn has_refs<H: HashKind>(store: &dyn RefStore<H>, prefix: &[u8]) -> Result<bool> {
    let mut page = fori_refs::RefPage::default();
    store.read_batch(fori_refs::Query::Prefix { prefix, after: None }, &mut page)?;
    Ok(page.rows().next().is_some())
}

fn orphan_hint(ctx: &Context<'_>, branch: Option<&OsStr>, path: &std::path::Path) -> Result<()> {
    if !ctx.repo.config.boolean("advice.worktreeaddorphan", true)? {
        return Ok(());
    }
    let path = path.strip_prefix(&ctx.cwd).unwrap_or(path);
    let flag = branch.map(|b| format!(" -b {}", b.to_string_lossy())).unwrap_or_default();
    eprintln!("hint: If you meant to create a worktree containing a new unborn branch");
    eprintln!("hint: (branch with no commits) for this repository, you can do so");
    eprintln!(
        "hint: using the --orphan flag:\nhint:\nhint:     git worktree add --orphan{flag} {}\nhint:",
        path.display()
    );
    if ctx.repo.config.get("advice.worktreeaddorphan").is_none() {
        eprintln!("hint: Disable this message with \"git config set --global advice.worktreeAddOrphan false\"");
    }
    Ok(())
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut detach, mut replace, mut checkout, mut quiet) = (false, false, true, false);
    let mut create = None;
    let mut path = None;
    let mut rev = None;
    let mut locked = false;
    let mut orphan = false;
    let mut force = 0u8;
    let mut reason = None;
    let mut track = None;
    let mut guess = ctx.repo.config.boolean("worktree.guessremote", false)?;
    let mut relative = ctx.repo.config.boolean("worktree.userelativepaths", false)?;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--detach" | b"-d" => detach = true,
            b"--orphan" => orphan = true,
            b"--relative-paths" => relative = true,
            b"--no-relative-paths" => relative = false,
            b"--force" | b"-f" => force = force.saturating_add(1),
            b"-ff" => force = 2,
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
                if create.is_some() && replace != (arg == "-B") {
                    return Err(Error::invalid("options '-b', '-B', and '--detach' cannot be used together"));
                }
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
    if detach && create.is_some() {
        return Err(Error::invalid("options '-b', '-B', and '--detach' cannot be used together"));
    }
    if orphan {
        for (active, flag) in [(detach, "--detach"), (track.is_some(), "--track"), (!checkout, "--no-checkout")] {
            if active {
                return Err(Error::invalid(format!("options '--orphan' and '{flag}' cannot be used together")));
            }
        }
        if rev.is_some() {
            return Err(Error::invalid("option '--orphan' and commit-ish cannot be used together"));
        }
    }
    if !basename.as_bytes().iter().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b)) || basename == ".git" {
        return Err(Error::unsupported("worktree name normalization"));
    }
    if reason.is_some() && !locked {
        return Err(Error::invalid("the option '--reason' requires '--lock'"));
    }
    let relative = link_format(ctx, relative)?;
    let inherited = inherited_config(ctx)?;
    for key in ["core.sparsecheckout", "submodule.recurse"] {
        if ctx.repo.config.boolean(key, false)? {
            return Err(Error::unsupported("worktree add configuration"));
        }
    }
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"].iter().any(|k| std::env::var_os(k).is_some()) {
        return Err(Error::unsupported("worktree environment overrides"));
    }
    let parent = path.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?;
    let trees = super::registrations(ctx)?;
    let candidate = super::manage::Candidate::check(ctx, &trees, &path, force, "add")?;
    let store = refs::store::<H>(ctx)?;
    let previous;
    if rev == Some(OsStr::new("-")) {
        previous = crate::switch::previous(&*store)?;
        rev = Some(OsStr::from_bytes(&previous));
    }
    let mut start = rev.unwrap_or(OsStr::new("HEAD"));
    let mut branch_name = None;
    let explicit_branch = create;
    let remote;
    if !detach && create.is_none() && !orphan {
        let short = rev.unwrap_or(basename);
        let full = [b"refs/heads/".as_slice(), short.as_bytes()].concat();
        if let Ok(name) = RefName::new(&full)
            && store.resolve(name)?.id.is_some()
        {
            if force == 0
                && let Err(e) = super::check_branch(ctx, &*store, &full, true)
            {
                if !quiet && matches!(e.reason(), fori_core::Reason::Invalid(_)) {
                    eprintln!("Preparing worktree (checking out '{}')", short.to_string_lossy());
                }
                return Err(e);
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
    if !orphan && start == "HEAD" && store.resolve(RefName::new(b"HEAD")?)?.id.is_none() {
        let local = has_refs(&*store, b"refs/heads/")?;
        if local && !quiet {
            eprintln!("warning: HEAD points to an invalid (or orphaned) reference.\n");
        }
        let check_remote = !local && !detach && rev.is_none() && explicit_branch.is_none() && guess;
        let fetched = check_remote && has_refs(&*store, b"refs/remotes/")?;
        if check_remote
            && !fetched
            && force == 0
            && ctx
                .repo
                .config
                .entries()
                .any(|(_, key, _)| key.starts_with(b"remote.") && (key.ends_with(b".url") || key.ends_with(b".fetch")))
        {
            return Err(Error::invalid(
                "No local or remote refs exist despite at least one remote\npresent, stopping; use 'add -f' to override or fetch a remote first",
            ));
        }
        if local || fetched || detach || rev.is_some() {
            if !quiet && rev.is_none() {
                orphan_hint(ctx, explicit_branch, &path)?;
            }
            return Err(Error::invalid("invalid reference: HEAD"));
        }
        if !quiet {
            eprintln!("No possible source branch, inferring '--orphan'");
        }
        if track.is_some() {
            return Err(Error::invalid("options '--orphan' and '--track' cannot be used together"));
        }
        if !checkout {
            return Err(Error::invalid("options '--orphan' and '--no-checkout' cannot be used together"));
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
        let id = revision::resolve::<H>(ctx, start.as_bytes())
            .map_err(|e| match e.reason() {
                fori_core::Reason::Invalid(reason) if reason == "Needed a single revision" => {
                    Error::invalid(format!("invalid reference: {}", start.to_string_lossy()))
                }
                _ => e,
            })?
            .id;
        fori_history::peel(&objects, id, fori_history::Peel::To(fori_core::ObjectKind::Commit), &mut Vec::new())?.0
    };
    if checkout && !orphan {
        let tree = revision::tree(&objects, id, &mut Vec::new())?;
        crate::checkout_index::preflight_tree(ctx, &objects, tree)?;
    }
    let committer = ctx.repo.config.reflog_ident()?;
    let policy = ctx.repo.policies()?;
    let (loose, packed, table, factor, sync) = (
        policy.loose_timeout,
        policy.packed_timeout,
        policy.table_timeout,
        policy.geometric_factor,
        policy.storage.fsync_reference.then_some(policy.storage.fsync_method),
    );
    if !quiet {
        let short = |id: fori_core::Id<H>| -> Result<String> {
            let hex = id.hex();
            let n = revision::minimum(&ctx.repo.config, &objects)?;
            Ok(String::from_utf8_lossy(revision::abbreviated(&objects, id, &hex, n)?).into_owned())
        };
        if let Some(name) = create {
            let full = [b"refs/heads/".as_slice(), name.as_bytes()].concat();
            if replace && let Some(old) = store.resolve(RefName::new(&full)?)?.id {
                eprintln!("Preparing worktree (resetting branch '{}'; was at {})", name.to_string_lossy(), short(old)?);
            } else {
                eprintln!("Preparing worktree (new branch '{}')", name.to_string_lossy());
            }
        } else if let Some(name) = branch_name.as_deref().and_then(|s| s.strip_prefix(b"refs/heads/")) {
            let action = if orphan { "new branch" } else { "checking out" };
            eprintln!("Preparing worktree ({action} '{}')", String::from_utf8_lossy(name));
        } else {
            eprintln!("Preparing worktree (detached HEAD {})", short(id)?);
        }
    }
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
    let existing = candidate.clear()?;
    let dir = allocate(common, basename)?;
    let mut pending = Pending { dir: &dir, registration: pin(&dir)?, lock: None, link: None, active: true };
    let lock = dir.join("locked");
    let reason = if locked { reason.unwrap_or(b"added with --lock") } else { b"initializing" };
    put(&lock, &[reason, b"\n"].concat())?;
    pending.lock = Some(pin(&lock)?);
    if let Some(saved) = existing {
        let current = path.symlink_metadata().map_err(|e| Error::io("inspect worktree", &path, e))?;
        if (saved.dev(), saved.ino()) != (current.dev(), current.ino())
            || fs::read_dir(&path).map_err(|e| Error::io("inspect worktree", &path, e))?.next().is_some()
        {
            return Err(Error::invalid("worktree directory changed"));
        }
    } else {
        fs::create_dir_all(parent).map_err(|e| Error::io("create worktree parent", parent, e))?;
        mkdir(&path)?;
    }
    let root = path.canonicalize().map_err(|e| Error::io("resolve worktree", &path, e))?;
    mkdir(&dir.join("refs"))?;
    put(&dir.join("commondir"), b"../..\n")?;
    let link = root.join(".git");
    let (backlink, target) = links(ctx, relative, &root, &dir)?;
    put(&dir.join("gitdir"), &[backlink.as_slice(), b"\n"].concat())?;
    put(&link, &[b"gitdir: ".as_slice(), &target, b"\n"].concat())?;
    pending.link = Some((link.clone(), pin(&link)?));
    let child_store: Box<dyn RefStore<H>> = match ctx.repo.layout.ref_storage {
        RefStorage::Files => {
            Box::new(fori_refs::Files::new(&dir, common).with_lock_timeouts(loose, packed).with_fsync_method(sync))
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
                    .with_fsync_method(sync),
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
    if let Some(bytes) = inherited {
        put(&dir.join("config.worktree"), &bytes)?;
    }
    if checkout {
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
            crate::switch::transition(
                &child,
                &objects,
                None,
                empty,
                (crate::switch::Operation::Discard, crate::switch::Ignored::Overwrite),
                true,
            )?;
            crate::switch::clear_state(&child, &*child_store, &committer)?;
        } else {
            let mut options = vec![OsString::from("--hard")];
            if quiet {
                options.push(OsString::from("-q"));
            }
            let status = reset::run(&mut child, &options)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            // Post-checkout failure must retain the finished registration.
            pending.finish(locked)?;
            let old = fori_core::Id::<H>::null().hex();
            let (_, code) = child.hook_status(Hook::WorktreeCheckout(old.as_str(), id.hex().as_str()))?;
            return Ok(if code == 0 { ExitStatus::Success } else { ExitStatus::Code(code) });
        }
    }
    pending.finish(locked)?;
    Ok(ExitStatus::Success)
}
