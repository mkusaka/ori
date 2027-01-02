use crate::{
    Change, Edit, Expected, Files, Follow, LogPolicy, Phase, RefName, RefStore, Target, Transaction, TransactionHook,
    pack::{PackedGuard, Rewrite},
    transaction::{hook_line, log_record, notify},
};
use fori_core::{ClosedLock, ClosedTemp, Error, FileMode, HashKind, Id, Lock, Result, TempFile};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

// A successful lookup on a folding volume does not prove that this branch was named.
// Check the stored spelling under the loose lock, once per directory in a batch.
#[derive(Default)]
struct Spellings(BTreeMap<PathBuf, BTreeSet<OsString>>);

impl Spellings {
    fn require(&mut self, path: &Path, name: RefName<'_>) -> Result<()> {
        let heads = b"refs/heads/";
        if !name.as_bytes().get(..heads.len()).is_some_and(|p| p.eq_ignore_ascii_case(heads)) {
            return Ok(());
        }
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() => return Ok(()),
            Ok(_) => (),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(()),
            Err(e) => return Err(Error::io("inspect branch", path, e)),
        }
        for part in path.ancestors().take(depth(name, false)) {
            let Some((parent, leaf)) = part.parent().zip(part.file_name()) else {
                return Err(Error::invalid("invalid branch path"));
            };
            self.0.entry(parent.to_owned()).or_default().insert(leaf.to_owned());
        }
        Ok(())
    }

    fn check(self) -> Result<()> {
        for (parent, mut required) in self.0 {
            let err = |e| Error::io("read branch directory", &parent, e);
            for entry in fs::read_dir(&parent).map_err(err)? {
                required.remove(&entry.map_err(err)?.file_name());
                if required.is_empty() {
                    break;
                }
            }
            if let Some(leaf) = required.first() {
                return Err(Error::invalid(format!("branch spelling does not match {}", parent.join(leaf).display())));
            }
        }
        Ok(())
    }
}

struct Update {
    path: PathBuf,
    log: PathBuf,
    log_depth: usize,
    lock: Option<ClosedLock>,
    owner: fs::Metadata,
    action: Action,
    record: Option<(bool, Vec<u8>)>,
}
impl Update {
    fn check_lock(&self) -> Result<()> {
        // Branch relocation can transfer this reservation to Destination.
        if let Some(lock) = &self.lock {
            check_reservation(lock, &self.owner)?;
        }
        Ok(())
    }
}

type Reservation = (ClosedLock, fs::Metadata);

pub(crate) fn check_reservation(lock: &ClosedLock, owner: &fs::Metadata) -> Result<()> {
    check_generation(lock.path(), owner)
}

enum Action {
    Publish,
    Symlink(PathBuf, fn(bool)),
    Delete(usize),
    Alias,
    Hold,
}
// Keep a hidden reflog recoverable until the replacement has been published.
struct SavedLog {
    original: PathBuf,
    saved: PathBuf,
    restore: bool,
    stamp: fs::Metadata,
    shared: i32,
    depth: usize,
}
impl SavedLog {
    fn backup(original: &Path, saved: PathBuf, shared: i32, depth: usize) -> Result<Option<Self>> {
        let stamp = match original.symlink_metadata() {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => return Err(Error::invalid("expected a regular reflog")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io("inspect reflog", original, e)),
        };
        fs::hard_link(original, &saved).map_err(|e| Error::io("save reflog", original, e))?;
        let backup = Self { original: original.to_owned(), saved, restore: false, stamp, shared, depth };
        check_draft(&backup.saved, &backup.stamp)?;
        Ok(Some(backup))
    }

    fn hide(original: &Path, saved: PathBuf, shared: i32, depth: usize) -> Result<Option<Self>> {
        let Some(mut backup) = Self::backup(original, saved, shared, depth)? else { return Ok(None) };
        check_draft(original, &backup.stamp)?;
        fs::remove_file(original).map_err(|e| Error::io("move reflog", original, e))?;
        backup.restore = true;
        Ok(Some(backup))
    }
}
impl Drop for SavedLog {
    fn drop(&mut self) {
        let cleanup = || {
            if self.restore {
                create_in(&self.original, self.depth, true, self.shared, || {
                    check_draft(&self.saved, &self.stamp)?;
                    fs::hard_link(&self.saved, &self.original)
                        .map_err(|e| Error::io("restore reflog", &self.original, e))
                })?;
            }
            check_draft(&self.saved, &self.stamp)?;
            unlink(&self.saved)
        };
        if let Err(error) = cleanup() {
            eprintln!("warning: saved reflog at {}: {error}", self.saved.display());
        }
    }
}
#[derive(Default)]
struct Destination {
    saved: Option<SavedLog>,
    restore: Option<(Draft, usize)>,
    log: Option<(ClosedLock, PathBuf, fs::Metadata)>,
    replaced: Option<SavedLog>,
    reference: Option<Reservation>,
    // A same-name copy still needs its guard while replacing the log.
    hold: Option<Reservation>,
    retire_shadow: Option<Box<dyn FnOnce() -> Result<()>>>,
    deletion: Option<DestinationDeletion>,
    previous: Option<(PathBuf, Option<fs::Metadata>)>,
    nested: Option<Nested>,
}

// A forced rename has a second deletion transaction. Prepare both vetoes
// before removing the source, not in a second, independently visible write.
struct DestinationDeletion {
    line: Vec<u8>,
    packed: bool,
}

impl DestinationDeletion {
    fn prepare<H: HashKind>(
        dest: Edit<'_, H>,
        packed: bool,
        hook: &mut Option<&mut dyn TransactionHook>,
    ) -> Result<Self> {
        let mut line = Vec::new();
        let deletion = Edit { expected: Expected::Any, change: Change::Delete, ..dest };
        hook_line(&mut line, &deletion, dest.name.as_bytes());
        let mut prepare = || {
            notify(hook, Phase::Preparing, &line)?;
            if packed {
                notify(hook, Phase::Preparing, &line)?;
                notify(hook, Phase::Prepared, &line)?;
            } else {
                abort_deletes(hook, &line);
            }
            notify(hook, Phase::Prepared, &line).inspect_err(|_| {
                if packed {
                    abort_deletes(hook, &line);
                }
            })
        };
        prepare().inspect_err(|_| abort_deletes(hook, &line))?;
        Ok(Self { line, packed })
    }

    fn finish(&self, hook: &mut Option<&mut dyn TransactionHook>, packed: Phase, loose: Phase) {
        if self.packed {
            let _ = notify(hook, packed, &self.line);
        }
        let _ = notify(hook, loose, &self.line);
    }
}

impl Destination {
    fn check_previous(&self) -> Result<()> {
        match &self.previous {
            Some((path, Some(stamp))) => check_generation(path, stamp),
            Some((path, None)) => expect_absent(path),
            None => Ok(()),
        }
    }

    fn check_locks(&self) -> Result<()> {
        for (lock, owner) in self.reference.iter().chain(&self.hold) {
            check_reservation(lock, owner)?;
        }
        if let Some((log, _, owner)) = &self.log {
            check_reservation(log, owner)?;
        }
        if let Some(nested) = &self.nested {
            nested.check_locks()?;
        }
        Ok(())
    }

    fn rollback(&mut self, shared: i32, installed: Option<(PathBuf, fs::Metadata)>) {
        if let Some((draft, depth)) = self.restore.take()
            && let Err(e) = create_in(&draft.path, depth, false, shared, || draft.link(&draft.path))
        {
            eprintln!("warning: rollback failed: {e}; reference draft at {}", draft.file.path().display());
            draft.file.keep();
        }
        if let Some((path, stamp)) = installed {
            if let Some(prior) = &mut self.replaced {
                prior.restore = true;
            }
            if let Err(e) = check_draft(&path, &stamp).and_then(|()| unlink(&path)) {
                eprintln!("warning: rollback failed: {e}");
            }
        }
        // Restore both logs before releasing the reference locks.
        drop(self.replaced.take());
        drop(self.saved.take());
    }

    fn publish_log(&mut self) -> Result<Option<(PathBuf, fs::Metadata)>> {
        let Some((log, path, stamp)) = self.log.take() else { return Ok(None) };
        check_draft(log.path(), &stamp)?;
        if let Some(prior) = &self.replaced {
            check_draft(&prior.saved, &prior.stamp)?;
            check_draft(&path, &prior.stamp)?;
        } else {
            expect_absent(&path)?;
        }
        log.commit()?;
        crate::published();
        Ok(Some((path, stamp)))
    }

    fn publish(mut self, shared: i32) -> Result<()> {
        if let Some(nested) = self.nested.take() {
            nested.publish(shared)?;
        }
        self.check_locks().inspect_err(|_| self.rollback(shared, None))?;
        let installed = self.publish_log().inspect_err(|_| self.rollback(shared, None))?;
        let validate = || {
            if let Some((path, stamp)) = &installed {
                check_draft(path, stamp)?;
            }
            if let Some((reference, stamp)) = &self.reference {
                check_draft(reference.path(), stamp)?;
            }
            self.check_previous()
        };
        if let Err(error) = validate() {
            self.rollback(shared, installed);
            return Err(error);
        }
        if let Some((reference, _)) = self.reference.take() {
            reference.commit_or_rollback(|| {
                self.rollback(shared, installed);
                Ok(())
            })?;
            crate::published();
        }
        if let Some(saved) = &mut self.saved {
            saved.restore = false;
        }
        if let Some(retire) = self.retire_shadow.take() {
            retire().map_err(Error::after_ref_publication)?;
        }
        Ok(())
    }
}

// For m -> m/m neither destination lock fits beneath the old loose file.
// Stage outside refs, then acquire the final locks after the deletion hook.
struct Nested {
    name: Vec<u8>,
    source: PathBuf,
    source_depth: usize,
    reference: Draft,
    log: Option<Draft>,
    // Only a collapse can reserve the destination before the deletion hook.
    collapse: Option<[Reservation; 2]>,
}

struct Draft {
    path: PathBuf,
    file: ClosedTemp,
    stamp: fs::Metadata,
}

impl Draft {
    fn close(path: PathBuf, file: TempFile) -> Result<Self> {
        let stamp = file.file().metadata().map_err(|e| Error::io("inspect draft", file.path(), e))?;
        Ok(Self { path, file: file.close()?, stamp })
    }

    // Keep the checked draft available for rollback until both links succeed.
    fn link(&self, to: &Path) -> Result<()> {
        check_draft(self.file.path(), &self.stamp)?;
        fs::hard_link(self.file.path(), to).map_err(|e| Error::io("link", to, e))?;
        crate::published();
        Ok(())
    }
}

fn only_child(root: &Path, source: &Path) -> Result<()> {
    let mut dir = root.to_owned();
    while dir != source {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(Error::io("inspect reference directory", dir, e)),
        };
        let mut child = None;
        for entry in entries {
            let path = entry.map_err(|e| Error::io("inspect reference directory", &dir, e))?.path();
            if !source.starts_with(&path) {
                return Err(Error::invalid("reference has descendants"));
            }
            child = Some(path);
        }
        let Some(next) = child else { break };
        dir = next;
    }
    Ok(())
}

impl Nested {
    fn check_locks(&self) -> Result<()> {
        if let Some(guards) = &self.collapse {
            for (lock, owner) in guards {
                check_reservation(lock, owner)?;
            }
        }
        Ok(())
    }

    fn publish(self, shared: i32) -> Result<()> {
        let name = RefName::new(&self.name)?;
        let path = &self.reference.path;
        let expand = self.collapse.is_none();
        let mut installed = None;
        let mut log_guard = None;
        let mut publish = || -> Result<()> {
            self.check_locks()?;
            let lock = |target: &Path, log| {
                if expand {
                    create_in(target, depth(name, log), log, shared, || Lock::take(target, FileMode::Normal))?
                        .close()
                        .map(Some)
                } else {
                    remove_empty_tree(target)?;
                    Ok(None)
                }
            };
            let _reference = lock(path, false)?;
            if let Some(log) = &self.log {
                log_guard = lock(&log.path, true)?;
                log.link(&log.path)?;
                installed = Some(log);
                check_draft(&log.path, &log.stamp)?;
            }
            self.reference.link(path)
        };
        if let Err(error) = publish() {
            // Release child locks first. Remove empty parents only up to the old name.
            let levels = depth(name, false).saturating_sub(self.source_depth);
            if check_path(path, name, false).is_ok() {
                prune(path, levels);
            }
            if let Err(e) =
                create_in(&self.source, self.source_depth, false, shared, || self.reference.link(&self.source))
            {
                eprintln!("warning: rollback failed: {e}; reference draft at {}", self.reference.file.path().display());
                self.reference.file.keep();
            } else {
                if let Some(log) = installed
                    && let Err(e) = check_draft(&log.path, &log.stamp).and_then(|()| unlink(&log.path))
                {
                    eprintln!("warning: rollback failed: {e}");
                }
                drop(log_guard);
                if let Some(log) = &self.log
                    && check_path(&log.path, name, true).is_ok()
                {
                    prune(&log.path, levels);
                }
            }
            return Err(error);
        }
        Ok(())
    }
}
struct PackedDelete {
    shadow: bool,
    guard: PackedGuard,
    replacement: Option<Rewrite>,
    lines: Vec<u8>,
}

// Relocation stages locks under names which may not exist yet. Drop this
// after all lock files, never pruning a pre-existing directory on abort.
#[derive(Default)]
struct NewParents(Vec<PathBuf>);
impl NewParents {
    fn remember(&mut self, path: &Path, name: RefName<'_>) -> Result<()> {
        for dir in path.ancestors().skip(1).take(prune_depth(name)) {
            if dir.try_exists().map_err(|e| Error::io("inspect relocation directory", dir, e))? {
                break;
            }
            self.0.push(dir.to_owned());
        }
        Ok(())
    }
}
impl Drop for NewParents {
    fn drop(&mut self) {
        self.0.sort_unstable();
        for dir in self.0.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}

// Git resolves a symbolic log's new ID at finish, after preceding loose writes.
// Model that order before the first publication so a read error cannot split a batch.
struct LogStep<'a, H: HashKind> {
    index: usize,
    depth: usize,
    name: Vec<u8>,
    edit: &'a Edit<'a, H>,
    old: Option<Id<H>>,
    implicit_head: bool,
}

type LogPlan<'a> = Box<dyn FnOnce(&mut [Update]) -> Result<()> + 'a>;

fn symbolic_logs<'a, H: HashKind>(
    files: Files<H>,
    mut steps: Vec<LogStep<'a, H>>,
    policy: LogPolicy,
    committer: &'a [u8],
) -> LogPlan<'a> {
    Box::new(move |updates| {
        // The files backend appends each dereferenced hop to the end of its work queue.
        steps.sort_by_key(|step| step.depth);
        let mut written = BTreeMap::<&[u8], Target<H>>::new();
        let store = files.for_display();
        for step in &steps {
            let item = &mut updates[step.index];
            if matches!(item.action, Action::Hold) {
                continue;
            }
            let publish = matches!(item.action, Action::Publish | Action::Symlink(..));
            let value = match step.edit.change {
                Change::Set(id) if publish => Target::Direct(id, crate::Peel::Unknown),
                Change::Symbolic(target) => {
                    let read = |name: RefName<'_>| match written.get(name.as_bytes()) {
                        Some(value) => Ok(Some(value.clone())),
                        None => store.read(name),
                    };
                    let resolved = read(target).and_then(|first| crate::Resolved::follow(target, first, read));
                    item.record = symbolic_log_id(resolved)?.map(|id| {
                        let line = log_record(step.old.unwrap_or_else(Id::null), id, committer, step.edit.message);
                        (creates(policy, &step.name), line)
                    });
                    if step.implicit_head {
                        // The implicit HEAD record shares the branch observation, even across a peer move.
                        updates[step.index + 1].record =
                            item.record.as_ref().map(|(_, line)| (creates(policy, b"HEAD"), line.clone()));
                    }
                    if !publish {
                        continue;
                    }
                    Target::Symbolic(target.as_bytes().to_vec())
                }
                // Deletions follow all loose writes, and rejected edits never become visible.
                _ => continue,
            };
            written.insert(&step.name, value);
        }
        Ok(())
    })
}

// A broken or cyclic target supplies no log ID. Propagate actual storage failures.
fn symbolic_log_id<H: HashKind>(resolved: Result<crate::Resolved<H>>) -> Result<Option<Id<H>>> {
    match resolved {
        Ok(resolved) => Ok(resolved.id),
        Err(e)
            if matches!(e.reason(), fori_core::Reason::Corrupt(msg)
            if matches!(msg.as_ref(), "broken loose reference" | "too many symbolic reference levels")) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[must_use = "dropping a prepared transaction aborts it"]
pub struct Prepared<'a> {
    symbolic_logs: Option<LogPlan<'a>>,
    check_new: Option<Box<dyn FnOnce() -> Result<()>>>,
    shared: i32,
    updates: Vec<Update>,
    packed: Option<Box<PackedDelete>>,
    rewrite: Option<Box<BranchRewrite>>,
    destination: Option<Box<Destination>>,
    replay: Vec<Reservation>,
    hook: Option<&'a mut dyn TransactionHook>,
    lines: Vec<u8>,
    created: NewParents,
    verification_dirs: NewParents,
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        self.updates.clear();
        if let Some(deletion) = self.destination.as_ref().and_then(|dest| dest.deletion.as_ref()) {
            deletion.finish(&mut self.hook, Phase::Aborted, Phase::Aborted);
        }
        if let Some(packed) = self.packed.take()
            && packed.replacement.is_some()
        {
            let _ = notify(&mut self.hook, Phase::Aborted, &packed.lines);
        }
        let _ = notify(&mut self.hook, Phase::Aborted, &self.lines);
    }
}

pub(crate) fn adjust(file: &fs::File, path: &Path, shared: i32) -> Result<()> {
    if shared == 0 {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = file.metadata().map_err(|e| Error::io("stat reference", path, e))?.permissions();
        let mode = if shared < 0 { shared.unsigned_abs() } else { perms.mode() | shared.unsigned_abs() };
        perms.set_mode(mode & 0o666);
        file.set_permissions(perms).map_err(|e| Error::io("set reference permissions", path, e))?;
    }
    Ok(())
}

fn depth(name: RefName<'_>, log: bool) -> usize {
    // Components above another worktree's private directory are not part of the ref.
    let name = name.split_scope().1;
    let depth = name.as_bytes().split(|b| *b == b'/').count().saturating_add(usize::from(log));
    // The repository may deliberately share its entire refs directory. A
    // link below that storage root (or anywhere in logs) is still forbidden.
    let shared_root = !log && name.as_bytes().starts_with(b"refs/");
    depth.saturating_sub(usize::from(shared_root))
}

pub(crate) fn check_path(path: &Path, name: RefName<'_>, log: bool) -> Result<()> {
    check_components(path, depth(name, log), log)
}

fn check_components(path: &Path, depth: usize, log: bool) -> Result<()> {
    for component in path.ancestors().take(depth).skip(usize::from(!log)) {
        match fs::symlink_metadata(component) {
            Ok(meta) if meta.is_symlink() => return Err(Error::invalid("symlink in reference storage path")),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect reference path", component, e)),
        }
    }
    Ok(())
}

// Retry only creation, never a transaction, an append or a hook. A peer can prune
// an empty parent between mkdir and open, or replace it before the retry.
fn create_in<T>(path: &Path, depth: usize, log: bool, shared: i32, create: impl Fn() -> Result<T>) -> Result<T> {
    create_in_below(path, depth, log, shared, None, create)
}

fn create_in_below<T>(
    path: &Path,
    depth: usize,
    log: bool,
    shared: i32,
    boundary: Option<&Path>,
    create: impl Fn() -> Result<T>,
) -> Result<T> {
    let mut retries = 3;
    loop {
        check_components(path, depth, log)?;
        match parents(path, shared, None, boundary).and_then(|()| create()) {
            Err(e) if retries > 0 && e.is_not_found() => retries -= 1,
            result => {
                let value = result?;
                check_components(path, depth, log)?;
                return Ok(value);
            }
        }
    }
}

impl crate::LockTimeout {
    pub(crate) fn take_loose(self, path: &Path, name: RefName<'_>, log: bool, shared: i32) -> Result<Lock> {
        create_in(path, depth(name, log), log, shared, || self.take(path))
    }

    /// Create missing ref subdirectories, but never recreate a retired worktree.
    pub(crate) fn take_worktree(self, root: &Path, path: &Path, name: RefName<'_>, shared: i32) -> Result<Lock> {
        use std::os::unix::fs::MetadataExt;
        if !path.starts_with(root) {
            return Err(Error::invalid("reference outside worktree storage"));
        }
        let identity = || {
            let m = root.symlink_metadata().map_err(|e| Error::io("inspect worktree reference root", root, e))?;
            if !m.is_dir() {
                return Err(Error::invalid("worktree reference root is not a directory"));
            }
            Ok((m.dev(), m.ino()))
        };
        let before = identity()?;
        let lock = create_in_below(path, depth(name, false), false, shared, Some(root), || self.take(path))?;
        if identity()? != before {
            return Err(Error::invalid("worktree reference root changed"));
        }
        Ok(lock)
    }
}

fn parents(path: &Path, shared: i32, mut rewrite: Option<&mut BranchRewrite>, boundary: Option<&Path>) -> Result<()> {
    let parent = path.parent().ok_or_else(|| Error::invalid("missing reference parent"))?;
    if shared == 0 && rewrite.is_none() && boundary.is_none() {
        return fs::create_dir_all(parent).map_err(|e| Error::io("create reference directory", parent, e));
    }
    // Only adjust directories we create, never an existing ancestor or a
    // directory created by a concurrent writer after our existence check.
    let mut missing = Vec::new();
    for dir in parent.ancestors() {
        if boundary == Some(dir)
            || dir.as_os_str().is_empty()
            || dir.try_exists().map_err(|e| Error::io("inspect reference directory", dir, e))?
        {
            break;
        }
        missing.push(dir);
    }
    for dir in missing.into_iter().rev() {
        match fs::create_dir(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) => {
                continue;
            }
            Err(e) => return Err(Error::io("create reference directory", dir, e)),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let inspect = |e| Error::io("inspect reference directory", dir, e);
            let created = dir.symlink_metadata().map_err(inspect)?;
            if let Some(pair) = &mut rewrite {
                pair.created.push((dir.to_owned(), created.dev(), created.ino()));
            }
            if shared == 0 {
                continue;
            }
            let file = fs::File::open(dir).map_err(inspect)?;
            let meta = file.metadata().map_err(inspect)?;
            if !created.is_dir() || (created.dev(), created.ino()) != (meta.dev(), meta.ino()) {
                return Err(Error::invalid("reference directory replaced"));
            }
            let mut mode = shared.unsigned_abs();
            if shared > 0 {
                mode |= meta.mode() & 0o777;
            }
            mode |= (mode & 0o444) >> 2;
            if mode & 0o060 != 0 {
                mode |= 0o2000;
            }
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|e| Error::io("set reference directory permissions", dir, e))?;
        }
    }
    Ok(())
}
pub(crate) fn check_draft(path: &Path, expected: &fs::Metadata) -> Result<()> {
    let current = path.symlink_metadata().map_err(|e| Error::io("inspect draft", path, e))?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    if stamp(&current) != stamp(expected) {
        return Err(Error::invalid(format!("{} changed during reference publication", path.display())));
    }
    Ok(())
}

fn expect_absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("inspect reference path", path, e)),
        Ok(_) => Err(Error::invalid(format!("path appeared during reference update: {}", path.display()))),
    }
}

fn unlink(path: &Path) -> Result<()> {
    // A directory can coexist with a packed ref of the same name. It is
    // not a loose ref and its children must survive deletion of the ref.
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("delete reference", path, e)),
    }
}
// Git keeps the first two components (refs/<namespace>) even when empty.
pub(crate) fn prune_depth(name: RefName<'_>) -> usize {
    name.split_scope().1.as_bytes().split(|b| *b == b'/').count().saturating_sub(3)
}
pub(crate) fn prune(path: &Path, depth: usize) {
    for dir in path.ancestors().skip(1).take(depth) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

fn lock_stamp(lock: &Lock) -> Result<fs::Metadata> {
    lock.file().metadata().map_err(|e| Error::io("inspect reference lock", lock.path(), e))
}

// Keep a receipt only while the corresponding reference is still guarded.
struct Appended<'a> {
    path: &'a Path,
    depth: usize,
    guard: PathBuf,
    owner: &'a fs::Metadata,
    after: fs::Metadata,
    start: u64,
    created: bool,
    separator: bool,
    bytes: &'a [u8],
}

pub(crate) fn check_generation(path: &Path, stamp: &fs::Metadata) -> Result<()> {
    let current = path.symlink_metadata().map_err(|e| Error::io("inspect reference update", path, e))?;
    if !crate::files::same_generation(&current, stamp)
        || current.mode() != stamp.mode()
        || current.nlink() != stamp.nlink()
    {
        return Err(Error::invalid(format!("{} changed during reference update", path.display())));
    }
    Ok(())
}

impl Appended<'_> {
    fn check(&self) -> Result<()> {
        check_components(self.path, self.depth, true)?;
        check_generation(&self.guard, self.owner)?;
        check_generation(self.path, &self.after)
    }

    fn undo(&self) -> Result<()> {
        self.check()?;
        let changed = || Error::invalid(format!("cannot verify appended tail of {}", self.path.display()));
        let size = self.bytes.len() + usize::from(self.separator);
        if self.created && self.start != 0
            || self.after.nlink() != 1
            || self.after.len().checked_sub(self.start) != Some(size as u64)
        {
            return Err(changed());
        }
        let err = |e| Error::io("restore reflog", self.path, e);
        let file = fs::OpenOptions::new().read(true).write(true).open(self.path).map_err(err)?;
        let mut tail = vec![0; size];
        file.read_exact_at(&mut tail, self.start).map_err(err)?;
        let bytes = if self.separator { tail.strip_prefix(b"\n").ok_or_else(changed)? } else { &tail };
        if bytes != self.bytes || !crate::files::same_generation(&file.metadata().map_err(err)?, &self.after) {
            return Err(changed());
        }
        #[cfg(test)]
        pause();
        // Never shorten a pathname or a log with a peer's suffix. The reference lock is still held.
        self.check()?;
        if self.created {
            unlink(self.path)?;
        } else {
            file.set_len(self.start).map_err(err)?;
        }
        fori_core::close(file).map_err(err)
    }
}

#[cfg(test)]
thread_local!(static PEER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
fn pause() {
    if let Some(peer) = PEER.take() {
        peer();
    }
}

#[cfg(all(test, unix))]
mod append_tests {
    use super::*;

    #[test]
    fn rollback_requires_a_private_matching_tail_on_a_literal_path() -> Result<()> {
        let root = std::env::temp_dir().join(format!("fori-append-tail-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("log");
        let peer = root.join("peer");
        let guard = root.join("ref.lock");
        let lock = Lock::take(&root.join("ref"), FileMode::Normal)?;
        let owner = lock_stamp(&lock)?;
        for (data, expected, linked, symlink) in [
            (b"old\nours\n".as_slice(), b"ours\n".as_slice(), false, false),
            (b"old\npeer\n", b"ours\n", false, false),
            (b"old\nours\npeer\n", b"ours\n", false, false),
            (b"old\nours\n", b"ours\n", true, false),
            (b"old\nours\n", b"ours\n", false, true),
        ] {
            fs::write(&path, data).unwrap();
            if linked {
                fs::hard_link(&path, &peer).unwrap();
            }
            let after = path.symlink_metadata().unwrap();
            // Reach the same log inode through a newly introduced symlink parent.
            let redirected;
            let log = if symlink {
                std::os::unix::fs::symlink(&root, &peer).unwrap();
                redirected = peer.join("log");
                &redirected
            } else {
                &path
            };
            let append = Appended {
                path: log,
                depth: 2,
                guard: guard.clone(),
                owner: &owner,
                after,
                start: 4,
                created: false,
                separator: false,
                bytes: expected,
            };
            let valid = data == b"old\nours\n" && !linked && !symlink;
            assert_eq!(append.check().is_ok(), !symlink);
            assert_eq!(append.undo().is_ok(), valid);
            assert_eq!(fs::read(&path).unwrap(), if valid { b"old\n" } else { data });
            fs::remove_file(&path).unwrap();
            if linked || symlink {
                fs::remove_file(&peer).unwrap();
            }
        }
        // A suffix arriving after the tail was read is kept too.
        fs::write(&path, b"old\nours\n").unwrap();
        let append = Appended {
            path: &path,
            depth: 2,
            guard,
            owner: &owner,
            after: path.symlink_metadata().unwrap(),
            start: 4,
            created: false,
            separator: false,
            bytes: b"ours\n",
        };
        let peer = path.clone();
        PEER.set(Some(Box::new(move || fs::write(peer, b"old\nours\npeer\n").unwrap())));
        assert!(append.undo().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old\nours\npeer\n");
        fs::remove_file(&path).unwrap();
        drop(lock);
        fs::remove_dir(root).unwrap();
        Ok(())
    }
}

fn rollback_appends(pending: &mut Vec<Appended<'_>>) {
    for append in pending.drain(..).rev() {
        if let Err(error) = append.undo() {
            eprintln!("warning: reflog rollback failed: {error}");
        }
    }
}

fn append<'a>(
    path: &'a Path,
    depth: usize,
    record: &'a (bool, Vec<u8>),
    guard: Option<(&Path, &'a fs::Metadata)>,
    shared: i32,
    pending: &mut Vec<Appended<'a>>,
) -> Result<()> {
    let (create, line) = record;
    if let Some((path, stamp)) = guard {
        check_generation(path, stamp)?;
    }
    check_components(path, depth, true)?;
    let mut created = false;
    let mut file = match fs::OpenOptions::new().read(true).append(true).open(path) {
        Ok(file) => file,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::IsADirectory) => {
            if !create {
                return Ok(());
            }
            created = true;
            // Reserve the parent before creating a visible log. A failed path
            // recheck then drops only our lock, not an empty log at a peer's path.
            let _guard = create_in(path, depth, true, shared, || Lock::take(path, FileMode::Normal))?.close()?;
            if e.kind() == io::ErrorKind::IsADirectory {
                remove_empty_tree(path)?;
            }
            fs::OpenOptions::new()
                .read(true)
                .append(true)
                .create_new(true)
                .open(path)
                .map_err(|e| Error::io("create reflog", path, e))?
        }
        Err(e) => return Err(Error::io("open reflog", path, e)),
    };
    check_components(path, depth, true)?;
    adjust(&file, path, shared)?;
    let err = |e| Error::io("check reflog tail", path, e);
    let start = file.metadata().map_err(err)?.len();
    let mut separator = false;
    if let Some(last) = start.checked_sub(1) {
        let mut byte = [0];
        file.read_exact_at(&mut byte, last).map_err(err)?;
        if byte != *b"\n" {
            file.write_all(b"\n").map_err(|e| Error::io("terminate reflog line", path, e))?;
            separator = true;
        }
    }
    // A short write followed by ENOSPC owns only the prefix actually written.
    let mut written = 0;
    let write = loop {
        if written == line.len() {
            break Ok(());
        }
        match file.write(&line[written..]) {
            Ok(0) => break Err(Error::io("append reflog", path, io::ErrorKind::WriteZero.into())),
            Ok(n) => written += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => break Err(Error::io("append reflog", path, e)),
        }
    };
    if let Some((guard, owner)) = guard
        && (written != 0 || separator || created)
    {
        let after = file.metadata().map_err(err)?;
        let bytes = &line[..written];
        pending.push(Appended { path, depth, guard: guard.to_owned(), owner, after, start, created, separator, bytes });
    }
    let close = fori_core::close(file).map_err(|e| Error::io("close reflog", path, e));
    write.and(close)
}

// Keep the original ref and its lock in place until rename succeeds.
fn publish_link(lock: &ClosedLock, path: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        let stage = lock.path().with_extension("link.lock");
        if std::os::unix::fs::symlink(target, &stage).is_ok() {
            if fs::rename(&stage, path).is_ok() {
                return true;
            }
            let _ = fs::remove_file(stage);
        }
    }
    #[cfg(not(unix))]
    let _ = (lock, path, target);
    false
}

// A missing backup followed by a direct rewrite is different from two
// independent sets: the first must remain reversible until the second commits.
struct BranchRewrite {
    old: Vec<u8>,
    new: Vec<u8>,
    source: Option<fs::Metadata>,
    common: PathBuf,
    packed: PathBuf,
    generation: Option<fs::Metadata>,
    created: Vec<(PathBuf, u64, u64)>,
}

impl Drop for BranchRewrite {
    fn drop(&mut self) {
        for (dir, dev, ino) in self.created.iter().rev() {
            if dir.symlink_metadata().is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == (*dev, *ino)) {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

impl BranchRewrite {
    fn publish(&self, backup: &Update, branch: &mut Update, shared: i32) -> Result<()> {
        let missing = || Error::invalid("missing branch rewrite guard");
        let guard = backup.lock.as_ref().ok_or_else(missing)?.path();
        let owner = &backup.owner;
        let lock = branch.lock.take().ok_or_else(missing)?;
        let path = lock.path().to_owned();
        let draft = &branch.owner;
        let check = || {
            for item in [backup, &*branch] {
                check_components(&item.path, item.log_depth - 2, false)?;
            }
            if crate::files::packed_destination(&self.common)? != self.packed {
                return Err(Error::invalid("packed reference destination changed during rewrite"));
            }
            crate::pack::unchanged(&self.packed, self.generation.as_ref())?;
            crate::pack::unchanged(&branch.path, self.source.as_ref())?;
            crate::pack::unchanged(&path, Some(draft))
        };
        check()?;
        let pin = fori_core::pin_verified_file(guard, owner, &self.old)?;
        let _branch_pin = fori_core::pin_verified_file(&path, draft, &self.new)?;
        let mut pending = Vec::new();
        let mut stage = || {
            for (item, file, stamp) in [(backup, guard, owner), (&*branch, path.as_path(), draft)] {
                let record = item.record.as_ref().ok_or_else(missing)?;
                append(&item.log, item.log_depth, record, Some((file, stamp)), shared, &mut pending)?;
            }
            pending.iter().try_for_each(Appended::check)?;
            check()?;
            crate::pack::unchanged(guard, Some(owner))?;
            // Unlike rename, link does not replace a peer or release the backup lock.
            fs::hard_link(guard, &backup.path).map_err(|e| Error::io("link", &backup.path, e))
        };
        stage().inspect_err(|_| rollback_appends(&mut pending))?;
        crate::published();
        // Linking changes ctime. Refresh the log receipt from the pinned inode,
        // never from the potentially displaced pathname.
        let linked = pin.metadata().map_err(|e| {
            pending.retain(|log| log.path == branch.log);
            rollback_appends(&mut pending);
            eprintln!("warning: cannot verify installed backup; leaving it in place");
            Error::io("inspect backup", guard, e)
        })?;
        if let Some(log) = pending.first_mut().filter(|log| log.path == backup.log) {
            log.owner = &linked;
        }
        let installed = || {
            check()?;
            if linked.nlink() != 2 {
                return Err(Error::invalid("backup link count changed during rewrite"));
            }
            fori_core::verify_file(guard, owner, &self.old)?;
            crate::pack::unchanged(guard, Some(&linked))?;
            crate::pack::unchanged(&backup.path, Some(&linked))
        };
        let validate = pending.iter().try_for_each(Appended::check).and_then(|()| installed());
        let mut undo = || {
            if pending.last().is_some_and(|log| log.path == branch.log) {
                pending.pop().ok_or_else(missing)?.undo()?;
            }
            installed()?;
            for log in &pending {
                log.undo()?;
            }
            installed()?;
            fs::remove_file(&backup.path).map_err(|e| Error::io("remove unpublished backup", &backup.path, e))
        };
        if let Err(error) = validate {
            if let Err(failure) = undo() {
                eprintln!("warning: branch rewrite rollback failed: {failure}");
            }
            return Err(error);
        }
        lock.commit_or_rollback(undo)?;
        crate::published();
        Ok(())
    }
}

impl Prepared<'_> {
    pub(crate) fn discard_input(mut self) {
        self.hook = None;
    }
    pub fn abort(self) {
        drop(self);
    }
    fn resolve_symbolic_logs(&mut self) -> Result<()> {
        if let Some(resolve) = self.symbolic_logs.take() {
            resolve(&mut self.updates)?;
        }
        Ok(())
    }
    fn check_before_publication(&mut self) -> Result<()> {
        // A hook or interactive pause may outlive any of the reservations.
        // Check even verification-only rows before the first sibling is visible.
        for item in &self.updates {
            item.check_lock()?;
        }
        for (log, owner) in &self.replay {
            check_reservation(log, owner)?;
        }
        self.resolve_symbolic_logs()?;
        if let Some(check) = self.check_new.take() {
            check()?;
        }
        if let Some(dest) = &self.destination {
            dest.check_locks()?;
            dest.check_previous()?;
            if let Some((draft, _)) = &dest.restore {
                check_draft(draft.file.path(), &draft.stamp)?;
            }
            if let Some(saved) = &dest.saved {
                check_draft(&saved.saved, &saved.stamp)?;
            }
        }
        if let Some(nested) = self.destination.as_ref().and_then(|d| d.nested.as_ref()) {
            for draft in std::iter::once(&nested.reference).chain(&nested.log) {
                check_draft(draft.file.path(), &draft.stamp)?;
            }
        }
        if let Some(packed) = &self.packed {
            packed.guard.check(packed.replacement.as_ref())?;
        }
        Ok(())
    }

    pub fn commit(mut self) -> Result<()> {
        order::after(self.check_before_publication(), || self.publish_checked())
    }

    fn publish_checked(&mut self) -> Result<()> {
        let mut hook = self.hook.take();
        let deletion = self.destination.as_mut().and_then(|dest| dest.deletion.take());
        let result = self.finish(&mut hook);
        if let Some(deletion) = deletion {
            let (packed, loose) = match &result {
                Ok(()) => (Phase::Committed, Phase::Committed),
                // Late cleanup failure leaves the new loose tip authoritative.
                Err(e) if e.is_ref_published() => (Phase::Aborted, Phase::Committed),
                Err(_) => (Phase::Aborted, Phase::Aborted),
            };
            deletion.finish(&mut hook, packed, loose);
        }
        result
    }

    fn finish(&mut self, hook: &mut Option<&mut dyn TransactionHook>) -> Result<()> {
        for (log, _) in self.replay.drain(..) {
            log.commit()?;
            crate::published();
        }
        let mut updates = self.updates.iter_mut();
        if let Some(rewrite) = &mut self.rewrite {
            let missing = || Error::invalid("missing branch rewrite update");
            rewrite.publish(updates.next().ok_or_else(missing)?, updates.next().ok_or_else(missing)?, self.shared)?;
            rewrite.created.clear();
        }
        let mut pending = Vec::new();
        for item in updates {
            if let Some(record) = &item.record {
                let guard = if matches!(item.action, Action::Hold) {
                    // An implicit HEAD row follows the published tip. It is not speculative.
                    item.check_lock()?;
                    None
                } else {
                    item.lock.as_ref().map(|lock| (lock.path(), &item.owner))
                };
                append(&item.log, item.log_depth, record, guard, self.shared, &mut pending)
                    .inspect_err(|_| rollback_appends(&mut pending))?;
                crate::published();
            }
            if matches!(item.action, Action::Publish | Action::Symlink(..)) {
                pending.iter().try_for_each(Appended::check).inspect_err(|_| rollback_appends(&mut pending))?;
                let lock = item.lock.take().ok_or_else(|| Error::invalid("missing reference lock"))?;
                let linked = if let Action::Symlink(target, notice) = &item.action {
                    check_reservation(&lock, &item.owner).inspect_err(|_| rollback_appends(&mut pending))?;
                    let linked = publish_link(&lock, &item.path, target);
                    notice(linked);
                    linked
                } else {
                    false
                };
                if !linked {
                    lock.commit_or_rollback(|| {
                        rollback_appends(&mut pending);
                        Ok(())
                    })?;
                }
                crate::published();
            }
            if !matches!(item.action, Action::Alias) {
                pending.clear();
            }
        }
        // Keep deletion logs recoverable until the packed rewrite closes and renames.
        let rewriting = self.packed.as_ref().is_some_and(|p| p.replacement.is_some());
        let mut hidden = Vec::new();
        for item in &self.updates {
            if let Action::Delete(depth) = item.action {
                item.check_lock()?;
                if self.destination.is_some() {
                    // The old log was already hidden. A new entry belongs to a peer.
                    expect_absent(&item.log)?;
                } else if rewriting {
                    if !item.log.symlink_metadata().is_ok_and(|m| m.is_dir())
                        && let Some(log) = SavedLog::hide(
                            &item.log,
                            item.log.with_added_extension("lock"),
                            self.shared,
                            item.log_depth,
                        )?
                    {
                        hidden.push((log, depth));
                        crate::published();
                    }
                    continue;
                } else {
                    unlink(&item.log)?;
                    crate::published();
                }
                prune(&item.log, depth);
            }
        }
        let packed = self.publish_packed_deletion(&mut hidden, hook);
        order::after(packed, || {
            for item in &self.updates {
                if matches!(item.action, Action::Delete(_)) {
                    // A packed transaction's committed hook can run before loose removal.
                    item.check_lock()?;
                    if let Some(dest) = &self.destination {
                        dest.check_locks()?;
                    }
                    unlink(&item.path)?;
                    crate::published();
                }
            }
            Ok(())
        })?;
        // Keep x.lock until x/y is installed or x is restored. In the reverse
        // direction x/y.lock must disappear before x can become a file.
        let mut source_guard = None;
        let source = self.destination.as_ref().and_then(|d| {
            d.restore
                .as_ref()
                .map(|(draft, _)| &draft.path)
                .or_else(|| d.nested.as_ref().filter(|n| n.collapse.is_none()).map(|n| &n.source))
        });
        for item in self.updates.drain(..) {
            if source == Some(&item.path) {
                source_guard = Some(item);
                continue;
            }
            drop(item.lock);
            if let Action::Delete(depth) = item.action {
                prune(&item.path, depth);
            }
        }
        self.packed = None;
        let _ = notify(hook, Phase::Committed, &self.lines);
        if let Some(dest) = self.destination.take() {
            dest.publish(self.shared)?;
        }
        if let Some(item) = source_guard {
            drop(item.lock);
            if let Action::Delete(depth) = item.action {
                prune(&item.path, depth);
            }
        }
        self.created.0.clear();
        Ok(())
    }

    fn publish_packed_deletion(
        &mut self,
        hidden: &mut Vec<(SavedLog, usize)>,
        hook: &mut Option<&mut dyn TransactionHook>,
    ) -> Result<()> {
        if let Some(packed) = &mut self.packed
            && let Some(file) = packed.replacement.take()
        {
            for (log, _) in hidden.iter() {
                check_draft(&log.saved, &log.stamp)?;
                expect_absent(&log.original)?;
            }
            packed.guard.install(file)?;
            for (mut log, depth) in hidden.drain(..) {
                log.restore = false;
                let path = log.original.clone();
                drop(log);
                prune(&path, depth);
            }
            let _ = notify(hook, Phase::Committed, &packed.lines);
        }
        Ok(())
    }
}

pub(crate) mod order;

pub(crate) fn creates(policy: LogPolicy, name: &[u8]) -> bool {
    match policy {
        LogPolicy::Existing => false,
        LogPolicy::Always => true,
        LogPolicy::Normal => {
            name == b"HEAD"
                || name.starts_with(b"refs/heads/")
                || name.starts_with(b"refs/remotes/")
                || name.starts_with(b"refs/notes/")
        }
    }
}

impl<H: HashKind> Files<H> {
    /// Transfer the log under both reference locks. A copy uses a verification
    /// edit for the source; it must not synthesize a HEAD log entry.
    pub fn prepare_relocation<'a>(&self, mut tx: Transaction<'a, H>, mode: crate::Relocation) -> Result<Prepared<'a>> {
        // A branch moved onto itself has one lock and one deletion transaction,
        // not two independent updates of the same name.
        let pairs = if mode == crate::Relocation::Branch
            && let [source, dest] = tx.edits
            && source.name == dest.name
        {
            RefName::new(dest.name.as_bytes())?;
            if !source.name.as_bytes().starts_with(b"refs/heads/")
                || source.follow != Follow::NoDeref
                || dest.follow != Follow::NoDeref
                || !matches!(source.change, Change::Delete | Change::Verify)
                || !matches!(dest.change, Change::Set(id) if !id.is_null() && source.expected == Expected::Id(id) && dest.expected == source.expected)
                || source.message != dest.message
            {
                return Err(Error::invalid("invalid branch relocation"));
            }
            let (pairs, _) = tx.edits.as_chunks::<2>();
            tx.edits = std::slice::from_ref(source);
            tx.validate()?;
            pairs
        } else {
            tx.relocations(mode)?
        };
        if mode == crate::Relocation::Branch
            && let [[source, dest]] = pairs
            && source.change == Change::Delete
            && (dest
                .name
                .as_bytes()
                .strip_prefix(source.name.as_bytes())
                .is_some_and(|suffix| suffix.starts_with(b"/"))
                || source
                    .name
                    .as_bytes()
                    .strip_prefix(dest.name.as_bytes())
                    .is_some_and(|suffix| suffix.starts_with(b"/")))
        {
            tx.edits = std::slice::from_ref(source);
            return self.prepare_nested(tx, source, dest);
        }
        let mut created = NewParents::default();
        for [_, dest] in pairs {
            for log in [false, true] {
                let path = self.path(dest.name, log)?;
                check_path(&path, dest.name, log)?;
                created.remember(&path, dest.name)?;
            }
        }
        let committer = tx.committer;
        if mode == crate::Relocation::Transaction {
            let mut prepared = self.prepare(tx)?;
            prepared.created = created;
            // Relocations replace ordinary destination records with the transferred logs below.
            prepared.resolve_symbolic_logs()?;
            let mut destinations = BTreeSet::new();
            for [source, dest] in pairs {
                let src = self.path(source.name, true)?;
                let dst = self.path(dest.name, true)?;
                let id = match dest.change {
                    Change::Set(id) => id,
                    _ => Id::null(),
                };
                if let Some(log) =
                    self.transfer_log(&src, &dst, dest.name, false, &log_record(id, id, committer, dest.message))?
                {
                    prepared.replay.push(log);
                }
                destinations.insert(dst);
            }
            for item in &mut prepared.updates {
                if destinations.contains(&item.log) {
                    item.record = None;
                }
            }
            return Ok(prepared);
        }
        let &[[source, dest]] = pairs else { return Err(Error::invalid("expected one branch")) };
        let Change::Set(id) = dest.change else { return Err(Error::invalid("expected direct branch")) };
        let create = creates(tx.logs, dest.name.as_bytes());
        let src = self.path(source.name, true)?;
        let dst = self.path(dest.name, true)?;
        check_path(&src, source.name, true)?;
        check_path(&dst, dest.name, true)?;
        let rename = source.change == Change::Delete;
        let mut same = source.name == dest.name;
        let (source_lock, saved) = if rename
            && !same
            && (dest.expected == source.expected
                || dest.expected == Expected::Direct(id)
                || dest.expected == Expected::Missing && !self.path(source.name, false)?.exists())
        {
            // Test the actual lock names, not a guessed case or Unicode normalization.
            // A shared lock must publish with the destination spelling.
            let target = self.path(dest.name, false)?;
            let lock = self.loose_timeout.take_loose(&target, dest.name, false, self.shared)?;
            let source_path = self.path(source.name, false)?;
            check_path(&source_path, source.name, false)?;
            let mut other = source_path.into_os_string();
            other.push(".lock");
            let held = lock.file().metadata().map_err(|e| Error::io("stat", lock.path(), e))?;
            if fs::symlink_metadata(&other)
                .is_ok_and(|m| m.nlink() == 1 && (m.dev(), m.ino()) == (held.dev(), held.ino()))
            {
                match (dest.expected, self.read(dest.name)?) {
                    (Expected::Missing, None) => (),
                    (Expected::Id(expected) | Expected::Direct(expected), Some(Target::Direct(actual, _)))
                        if expected == actual && actual == id => {}
                    _ => return Err(Error::invalid("reference has unexpected old value")),
                }
                same = true;
                tx.edits = &tx.edits[..1];
                let saved = SavedLog::hide(
                    &src,
                    self.common.join("logs/refs/.tmp-renamed-log"),
                    self.shared,
                    depth(source.name, true),
                )?;
                (Some(lock), saved)
            } else {
                drop(lock);
                self.hide_log(source.name, &src)?
            }
        } else if rename {
            self.hide_log(source.name, &src)?
        } else {
            (None, None)
        };
        // The destination write is not itself a transaction. Its deletion, if any, is separate.
        let mut prepared =
            self.prepare_inner(tx, usize::from(rename), None, (same && rename).then_some(id), source_lock)?;
        prepared.created = created;
        if !matches!(self.read(source.name)?, Some(Target::Direct(old, _)) if old == id) {
            return Err(Error::invalid("cannot move symbolic branch"));
        }
        let mut destination = Destination { saved, ..Destination::default() };
        if rename {
            destination.restore = Some((self.branch_draft(source.name, id)?, depth(source.name, false)));
        }
        for item in &mut prepared.updates {
            if item.log == src && same && rename || item.log == dst && matches!(item.action, Action::Publish) {
                let lock = item.lock.take().ok_or_else(|| Error::invalid("missing destination lock"))?;
                destination.reference = Some((lock, item.owner.clone()));
                if matches!(item.action, Action::Publish) {
                    item.action = Action::Hold;
                }
            } else if item.log == dst {
                destination.hold = item.lock.take().map(|lock| (lock, item.owner.clone()));
            }
            if same && !rename && item.log != dst {
                if let Some((_, line)) = &mut item.record {
                    *line = log_record(id, id, committer, dest.message);
                }
            } else if item.log == dst || same && item.log == src || !rename {
                item.record = None;
            }
        }
        if let Some((log, stamp)) = self.transfer_log(
            destination.saved.as_ref().map_or(&src, |s| &s.saved),
            &dst,
            dest.name,
            create,
            &log_record(id, id, committer, dest.message),
        )? {
            destination.replaced = SavedLog::backup(
                &dst,
                self.common.join("logs/refs/.tmp-replaced-log"),
                self.shared,
                depth(dest.name, true),
            )?;
            destination.log = Some((log, dst, stamp));
        }
        if let Some(packed) = prepared.packed.as_ref().filter(|p| p.shadow) {
            let expected = packed
                .guard
                .after_install(packed.replacement.as_ref())
                .ok_or_else(|| Error::invalid("missing packed destination"))?;
            let (_, stamp) =
                destination.reference.as_ref().ok_or_else(|| Error::invalid("missing destination lock"))?;
            let installed = stamp.clone();
            let path = packed.guard.path.clone();
            let files = self.clone();
            let name = dest.name.as_bytes().to_vec();
            destination.retire_shadow = Some(Box::new(move || files.retire_shadow(name, &installed, &path, &expected)));
        }
        let destination = prepared.destination.insert(Box::new(destination));
        if rename && !same {
            // A hook can write through the loose lock, even after source deletion.
            let path = self.path(dest.name, false)?;
            if dest.expected == Expected::Missing {
                destination.previous = Some((path, None));
                return Ok(prepared);
            }
            let stamp = match path.symlink_metadata() {
                Ok(stamp) => Some(stamp),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(Error::io("inspect branch destination", &path, e)),
            };
            destination.previous = Some((path, stamp));
            let current = self.read(dest.name)?;
            let direct = match current {
                Some(Target::Direct(id, _)) => Some(id),
                _ => None,
            };
            if !dest.expected.matches(current.as_ref(), direct) {
                return Err(Error::invalid("destination changed during rename hook"));
            }
            if current.is_some() && prepared.hook.is_some() {
                destination.deletion =
                    Some(DestinationDeletion::prepare(dest, destination.retire_shadow.is_some(), &mut prepared.hook)?);
                if !matches!(self.read(source.name)?, Some(Target::Direct(old, _)) if old == id) {
                    return Err(Error::invalid("source changed during rename hook"));
                }
            }
        }
        Ok(prepared)
    }

    // Never remove the old packed destination before the loose rename succeeds:
    // rollback must still find the old tip. Reacquire in loose-then-packed order
    // after the deletion hooks, and refuse to clean up a peer's generation.
    fn retire_shadow(
        &self,
        name: Vec<u8>,
        installed: &fs::Metadata,
        path: &Path,
        expected: &fs::Metadata,
    ) -> Result<()> {
        let dest = RefName::new(&name)?;
        let loose = self.path(dest, false)?;
        check_path(&loose, dest, false)?;
        let (lock, owner) = self.loose_timeout.take(&loose)?.close_empty_sealed()?;
        let generation = loose.symlink_metadata().map_err(|e| Error::io("inspect installed branch", &loose, e))?;
        check_draft(&loose, installed)?;
        check_draft(path, expected)?;
        let packed = self.stage_deletes(&[name], &mut None, None)?;
        if packed.guard.path != path {
            return Err(Error::invalid("packed reference destination changed"));
        }
        check_draft(path, expected)?;
        check_reservation(&lock, &owner)?;
        check_generation(&loose, &generation)?;
        if let Some(file) = packed.replacement {
            packed.guard.install(file)?;
        }
        Ok(())
    }

    // Hide the log before the preparing hook, but never before excluding expiry and appends.
    fn hide_log(&self, name: RefName<'_>, src: &Path) -> Result<(Option<Lock>, Option<SavedLog>)> {
        let path = self.path(name, false)?;
        check_path(&path, name, false)?;
        let lock = self.loose_timeout.take_loose(&path, name, false, self.shared)?;
        let saved =
            SavedLog::hide(src, self.common.join("logs/refs/.tmp-renamed-log"), self.shared, depth(name, true))?;
        Ok((Some(lock), saved))
    }

    fn branch_draft(&self, name: RefName<'_>, id: Id<H>) -> Result<Draft> {
        let mut reference = TempFile::new(&self.common, FileMode::Normal)?;
        adjust(reference.file(), reference.path(), self.shared)?;
        writeln!(reference, "{}", id.hex().as_str()).map_err(|e| Error::io("write reference", reference.path(), e))?;
        if let Some(method) = self.sync {
            fori_core::fsync_with(reference.file(), method)
                .map_err(|e| Error::io("sync reference", reference.path(), e))?;
        }
        Draft::close(self.path(name, false)?, reference)
    }

    fn prepare_nested<'a>(
        &self,
        tx: Transaction<'a, H>,
        source: &Edit<'_, H>,
        dest: &Edit<'_, H>,
    ) -> Result<Prepared<'a>> {
        let Change::Set(id) = dest.change else { return Err(Error::invalid("expected direct branch")) };
        if dest.expected != Expected::Missing || self.read(dest.name)?.is_some() {
            return Err(Error::invalid("reference has unexpected old value"));
        }
        let src = self.path(source.name, true)?;
        check_path(&src, source.name, true)?;
        let original = self.path(source.name, false)?;
        check_path(&original, source.name, false)?;
        let collapse = if source.name.as_bytes().len() > dest.name.as_bytes().len() {
            let reference = self.path(dest.name, false)?;
            let log = self.path(dest.name, true)?;
            check_path(&log, dest.name, true)?;
            let guard = [
                self.loose_timeout.take_loose(&reference, dest.name, false, self.shared)?.close_empty_sealed()?,
                self.loose_timeout.take_loose(&log, dest.name, true, self.shared)?.close_empty_sealed()?,
            ];
            let prefix = [dest.name.as_bytes(), b"/"].concat();
            let mut children = std::collections::BTreeMap::new();
            self.overlay(&prefix, false, &mut children, &mut BTreeSet::new())?;
            if let Some(child) = children.keys().find(|name| name.as_slice() != source.name.as_bytes()) {
                return Err(conflict(dest.name.as_bytes(), child, None));
            }
            let mut packed = self.packed_view()?;
            let mut first = packed.first::<H>(&prefix, None)?;
            if first.as_ref().is_some_and(|(name, _, _)| name == source.name.as_bytes()) {
                first = packed.first::<H>(&prefix, Some(source.name.as_bytes()))?;
            }
            if let Some((child, _, _)) = first {
                return Err(conflict(dest.name.as_bytes(), &child, None));
            }
            if self.read(dest.name)?.is_some() {
                return Err(Error::invalid("reference has unexpected old value"));
            }
            only_child(&reference, &original)?;
            only_child(&log, &src)?;
            Some(guard)
        } else {
            None
        };
        let (source_lock, saved) = self.hide_log(source.name, &src)?;
        let create = creates(tx.logs, dest.name.as_bytes());
        let line = log_record(id, id, tx.committer, dest.message);
        let mut prepared = self.prepare_inner(tx, 1, None, None, source_lock)?;
        if !matches!(self.read(source.name)?, Some(Target::Direct(old, _)) if old == id) {
            return Err(Error::invalid("cannot move symbolic branch"));
        }
        let reference = self.branch_draft(dest.name, id)?;
        let log = if saved.is_some() || create {
            let mut file = TempFile::new(&self.common, FileMode::Normal)?;
            adjust(file.file(), file.path(), self.shared)?;
            if let Some(old) = &saved {
                let mut input = fs::File::open(&old.saved).map_err(|e| Error::io("read reflog", &old.saved, e))?;
                io::copy(&mut input, &mut file).map_err(|e| Error::io("copy reflog", file.path(), e))?;
            }
            file.write_all(&line).map_err(|e| Error::io("write reflog", file.path(), e))?;
            Some(Draft::close(self.path(dest.name, true)?, file)?)
        } else {
            None
        };
        let nested = Nested {
            name: dest.name.as_bytes().to_vec(),
            source: original,
            source_depth: depth(source.name, false),
            reference,
            log,
            collapse,
        };
        prepared.destination = Some(Box::new(Destination { saved, nested: Some(nested), ..Destination::default() }));
        Ok(prepared)
    }

    fn transfer_log(
        &self,
        src: &Path,
        dst: &Path,
        name: RefName<'_>,
        create: bool,
        record: &[u8],
    ) -> Result<Option<Reservation>> {
        let input = match fs::File::open(src) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("read reflog", src, e)),
        };
        if input.is_some() || create {
            let mut log = self.loose_timeout.take_loose(dst, name, true, self.shared)?;
            adjust(log.file(), dst, self.shared)?;
            if let Some(mut input) = input {
                io::copy(&mut input, &mut log).map_err(|e| Error::io("copy reflog", dst, e))?;
            }
            log.write_all(record).map_err(|e| Error::io("write reflog", dst, e))?;
            return Ok(Some(log.close_sealed()?));
        }
        Ok(None)
    }

    fn empty_prepared<'a>(&self) -> Prepared<'a> {
        Prepared {
            symbolic_logs: None,
            check_new: None,
            shared: self.shared,
            updates: Vec::new(),
            packed: None,
            rewrite: None,
            destination: None,
            replay: Vec::new(),
            created: NewParents::default(),
            verification_dirs: NewParents::default(),
            hook: None,
            lines: Vec::new(),
        }
    }

    pub fn prepare_log<'a>(
        &self,
        mut tx: Transaction<'a, H>,
        name: RefName<'_>,
        old: Id<H>,
        new: Id<H>,
        message: &[u8],
    ) -> Result<Prepared<'a>> {
        tx.begin_log(name, message)?;
        let mut prepared = self.empty_prepared();
        prepared.hook = tx.hook;
        let path = self.path(name, false)?;
        let log = self.path(name, true)?;
        check_path(&path, name, false)?;
        check_path(&log, name, true)?;
        prepared.created.remember(&path, name)?;
        let (lock, owner) = self.loose_timeout.take_loose(&path, name, false, self.shared)?.close_empty_sealed()?;
        prepared.updates.push(Update {
            path,
            log,
            log_depth: depth(name, true),
            lock: Some(lock),
            owner,
            action: Action::Hold,
            record: Some((true, log_record(old, new, tx.committer, message))),
        });
        notify(&mut prepared.hook, Phase::Prepared, &[])?;
        Ok(prepared)
    }

    pub fn prepare<'a>(&self, tx: Transaction<'a, H>) -> Result<Prepared<'a>> {
        let count = tx.edits.len();
        self.prepare_inner(tx, count, None, None, None)
    }

    fn branch_rewrite(&self, edits: &[Edit<'_, H>]) -> Result<Option<Box<BranchRewrite>>> {
        if let [backup, branch] = edits
            && let (Expected::Direct(old), Change::Set(new)) = (branch.expected, branch.change)
            && old != new
            && branch.name.as_bytes().starts_with(b"refs/heads/")
            && backup.name.as_bytes().strip_prefix(b"refs/original/") == Some(branch.name.as_bytes())
            && backup.follow == Follow::NoDeref
            && backup.expected == Expected::Missing
            && backup.change == Change::Set(old)
        {
            let path = self.path(branch.name, false)?;
            check_path(&path, branch.name, false)?;
            let packed = crate::files::packed_destination(&self.common)?;
            return Ok(Some(Box::new(BranchRewrite {
                old: format!("{}\n", old.hex().as_str()).into_bytes(),
                new: format!("{}\n", new.hex().as_str()).into_bytes(),
                source: crate::pack::generation(&path)?,
                common: self.common.clone(),
                generation: crate::pack::generation(&packed)?,
                packed,
                created: Vec::new(),
            })));
        }
        Ok(None)
    }

    pub(crate) fn prepare_inner<'a>(
        &self,
        mut tx: Transaction<'a, H>,
        hook_count: usize,
        mut rejected: Option<&mut Vec<crate::Rejection>>,
        recreate: Option<Id<H>>,
        mut source_lock: Option<Lock>,
    ) -> Result<Prepared<'a>> {
        tx.validate_names(|name| self.writable(name))?;
        if hook_count == 0 && !tx.edits.is_empty() {
            tx.hook = None;
        }
        let mut lines = Vec::new();
        for edit in tx.edits.iter().take(hook_count) {
            hook_line(&mut lines, edit, edit.name.as_bytes());
        }
        if let Err(e) = notify(&mut tx.hook, Phase::Preparing, &lines) {
            let _ = notify(&mut tx.hook, Phase::Aborted, &lines);
            return Err(e);
        }
        let mut prepared = self.empty_prepared();
        if rejected.is_none() && hook_count == 2 {
            prepared.rewrite = self.branch_rewrite(tx.edits)?;
        }
        let mut names = BTreeSet::new();
        let mut deletes = Vec::new();
        let mut delete_lines = Vec::new();
        let mut spellings = Spellings::default();
        let head = RefName::new(b"HEAD")?;
        let head_target = self.read(head)?;
        let mut rows = crate::transaction::HookRows::default();
        let mut pending_sets = Vec::new();
        let mut missing = BTreeSet::new();
        let mut future = BTreeSet::new();
        if tx.edits.len() > 1 {
            future.extend(tx.edits.iter().map(|edit| edit.name.as_bytes()));
        }
        let mut candidates = Vec::new();
        let mut destinations = Vec::new();
        let mut blocked = BTreeMap::new();
        let symbolic = tx.edits.iter().any(|edit| matches!(edit.change, Change::Symbolic(_)));
        // Partial batches must release rejected probes during acquisition. An
        // ordinary atomic batch has no such dependency on early comparisons.
        let defer_expected = tx.edits.len() > 1
            && tx.edits.iter().any(|edit| edit.change != Change::Verify)
            && hook_count == tx.edits.len()
            && rejected.is_none()
            && recreate.is_none()
            && source_lock.is_none()
            && prepared.rewrite.is_none()
            && tx.hook.as_ref().is_none_or(|hook| !hook.allows_rejections());
        let mut observed = Vec::new();
        let mut steps = Vec::new();
        'edits: for (slot, edit) in tx.edits.iter().enumerate() {
            future.remove(edit.name.as_bytes());
            let mut current = edit.name.as_bytes().to_vec();
            let created = prepared.created.0.len();
            let mut chain = Vec::new();
            let (mut lock, raw) = loop {
                if chain.len() >= 5 {
                    return Err(Error::invalid("symbolic reference depth"));
                }
                let name = if edit.change == Change::Delete {
                    RefName::for_deletion(&current)?
                } else {
                    RefName::new(&current)?
                };
                if !self.writable(name) {
                    return Err(Error::invalid("invalid symbolic reference destination"));
                }
                let path = self.path(name, false)?;
                let mut acquire = || {
                    check_path(&path, name, false)?;
                    check_path(&self.path(name, true)?, name, true)?;
                    if !names.insert(current.clone()) {
                        if !chain.is_empty() {
                            return Err(crate::transaction::duplicate_via(&current, edit.name.as_bytes()));
                        }
                        return Err(Error::invalid("duplicate reference target"));
                    }
                    if slot == 0
                        && let Some(pair) = &mut prepared.rewrite
                    {
                        // Track only directories we actually created, including the backup namespace.
                        parents(&path, self.shared, Some(pair), None)?;
                        if creates(tx.logs, name.as_bytes()) {
                            parents(&self.path(name, true)?, self.shared, Some(pair), None)?;
                        }
                    } else {
                        prepared.created.remember(&path, name)?;
                    }
                    source_lock
                        .take()
                        .map_or_else(|| self.loose_timeout.take_loose(&path, name, false, self.shared), Ok)
                };
                let lock = match acquire() {
                    Ok(lock) => lock,
                    Err(error) => {
                        if let Some(conflict) = self.ancestor_conflict(edit.name, name, &error) {
                            let Some(hook) = &mut tx.hook else { return Err(conflict) };
                            let (reason, error) = if matches!(edit.expected, Expected::Id(_) | Expected::Symbolic(_)) {
                                ("reference does not exist", unresolved(edit.name, name, ""))
                            } else {
                                ("refname conflict", conflict)
                            };
                            hook.reject(slot, &current, reason, error)
                                .inspect_err(|_| abort_deletes(&mut tx.hook, &delete_lines))?;
                            names.remove(&current);
                            rows.push(chain.len(), edit, &current);
                            continue 'edits;
                        }
                        if let fori_core::Reason::Locked(path) = error.reason()
                            && let Ok(meta) = path.symlink_metadata()
                            && prepared.updates.iter().filter_map(|u| u.lock.as_ref()).any(|held| {
                                held.path()
                                    .as_os_str()
                                    .as_encoded_bytes()
                                    .eq_ignore_ascii_case(path.as_os_str().as_encoded_bytes())
                                    && held
                                        .path()
                                        .symlink_metadata()
                                        .is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
                            })
                        {
                            if slot < hook_count {
                                rows.push(chain.len(), edit, &current);
                            }
                            if let Some(rows) = rejected.as_deref_mut()
                                && edit.follow == Follow::NoDeref
                                && matches!(edit.change, Change::Set(_))
                            {
                                rows.push(crate::Rejection::NameConflict(current));
                                continue 'edits;
                            }
                            let Some(hook) = &mut tx.hook else { return Err(error) };
                            hook.reject(
                                slot,
                                &current,
                                "reference conflict due to case-insensitive filesystem",
                                error,
                            )?;
                            continue 'edits;
                        }
                        // A rejected fetch row remains part of every hook payload.
                        // Never retry prepare, or release any earlier successful lock.
                        if let Some(locked) = rejected.as_deref_mut()
                            && edit.follow == Follow::NoDeref
                            && matches!(edit.change, Change::Set(_))
                            && let fori_core::Reason::Locked(path) = error.reason()
                        {
                            locked.push(crate::Rejection::Locked(path.clone()));
                            rows.push(chain.len(), edit, &current);
                            continue 'edits;
                        }
                        return Err(error);
                    }
                };
                if edit.change == Change::Delete {
                    spellings.require(&path, name)?;
                    spellings.require(&self.path(name, true)?, name)?;
                }
                let raw = self.read(name).map_err(|error| {
                    if matches!(error.reason(), fori_core::Reason::Corrupt(msg) if msg == "broken loose reference") {
                        return unresolved(edit.name, name, ": reference broken");
                    }
                    error
                })?;
                if edit.follow == Follow::Dereference
                    && let Some(Target::Symbolic(next)) = raw
                {
                    let (held, owner) = lock.close_empty_sealed()?;
                    chain.push((current, owner, held));
                    current = next;
                    continue;
                }
                break (lock, raw);
            };
            let name = RefName::for_deletion(&current)?;
            if let Some(hook) = &tx.hook {
                hook.check_target(slot, &current)?;
            }
            let old = match &raw {
                Some(Target::Direct(id, _)) => Some(*id),
                Some(Target::Symbolic(_)) if edit.change == Change::Delete && edit.expected == Expected::Any => None,
                Some(Target::Symbolic(_))
                    if matches!(edit.change, Change::Symbolic(_)) && edit.expected == Expected::Any =>
                {
                    symbolic_log_id(self.resolve(name))?
                }
                Some(Target::Symbolic(_)) => self.resolve(name)?.id,
                None => None,
            };
            // Preparation rejections remain in every subsequent hook phase.
            if slot < hook_count {
                rows.push(chain.len(), edit, &current);
            }
            if defer_expected {
                if edit.expected != Expected::Any {
                    observed.push((slot, edit, current.clone(), old, raw.clone(), delete_lines.len()));
                }
            } else if !edit.expected.matches(raw.as_ref(), old) {
                if edit.expected == Expected::Missing && old.is_none() && matches!(raw, Some(Target::Symbolic(_))) {
                    return Err(crate::transaction::locked_mismatch(edit, &current, old, raw.as_ref()));
                }
                let dirs = prepared.created.0.split_off(created);
                crate::transaction::mismatch(&mut tx.hook, slot, edit, &current, old, raw.as_ref())
                    .inspect_err(|_| abort_deletes(&mut tx.hook, &delete_lines))?;
                names.remove(&current);
                // A rejected probe leaves its directories on abort. Only retire them
                // on commit if they obstruct an earlier, still locked destination.
                drop(lock);
                drop(chain);
                if let Some(parent) = memchr::memchr_iter(b'/', &current)
                    .map(|pos| &current[..pos])
                    .find(|parent| missing.contains(*parent))
                {
                    let path = self.path(RefName::new(parent)?, false)?;
                    if dirs.contains(&path) || blocked.contains_key(&path) {
                        blocked.entry(path).or_insert_with(Vec::new).extend(dirs);
                    }
                }
                continue 'edits;
            }
            let path = self.path(name, false)?;
            // Absence is a namespace condition even for verify and delete. Check
            // it before staging a deletion or writing a destination draft.
            let deferred = raw.is_none() && rejected.is_none();
            // A branch relocation's destination follows the hook rows. Like
            // Git's files_copy_or_rename_ref, install it even for an equal packed tip.
            let unchanged = slot < hook_count
                && matches!((&raw, edit.change), (Some(Target::Direct(old, _)), Change::Set(new)) if *old == new);
            if raw.is_none()
                || !unchanged && matches!(edit.change, Change::Set(_) | Change::Symbolic(_))
                || recreate.is_some()
            {
                let conflict = self.check_conflicts(edit.name, name, &names, &missing, &future, deferred)?;
                if let Some(error) = conflict {
                    names.remove(&current);
                    if let Some(rows) = rejected.as_deref_mut()
                        && edit.follow == Follow::NoDeref
                        && matches!(edit.change, Change::Set(_))
                    {
                        rows.push(crate::Rejection::NameConflict(current));
                        continue 'edits;
                    }
                    let Some(hook) = &mut tx.hook else { return Err(error) };
                    hook.reject(slot, &current, "refname conflict", error)
                        .inspect_err(|_| abort_deletes(&mut tx.hook, &delete_lines))?;
                    continue 'edits;
                }
            }
            let mut write_id = recreate;
            let (action, new) = match edit.change {
                // Split log-only updates carry the null new OID even on verification.
                Change::Verify => (Action::Hold, Some(Id::null())),
                Change::Delete => {
                    if current.starts_with(b"refs/") {
                        // Packed hook input is fixed at acquisition, even if the later
                        // namespace pass rejects this deletion. Never stage its write.
                        hook_line(
                            &mut delete_lines,
                            &Edit { name, expected: Expected::Any, follow: Follow::NoDeref, ..*edit },
                            &current,
                        );
                        deletes.push((prepared.updates.len() + chain.len(), current.clone()));
                    }
                    (Action::Delete(prune_depth(name)), Some(Id::null()))
                }
                Change::Set(id) if unchanged => (Action::Hold, Some(id)),
                Change::Set(id) => {
                    write_id = Some(id);
                    (Action::Publish, Some(id))
                }
                Change::Symbolic(target) => {
                    lock.write_all(&[b"ref: ".as_slice(), target.as_bytes(), b"\n"].concat())
                        .map_err(|e| Error::io("write symbolic reference", &path, e))?;
                    let action = match self.symlink_notice {
                        Some(notice) => Action::Symlink(crate::files::os(target.as_bytes())?.into(), notice),
                        None => Action::Publish,
                    };
                    (action, None)
                }
            };
            if let Some(id) = write_id {
                writeln!(lock, "{}", id.hex().as_str()).map_err(|e| Error::io("write reference", &path, e))?;
                if let Some(method) = self.sync {
                    fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync reference", &path, e))?;
                }
            }
            if matches!(action, Action::Publish | Action::Symlink(..)) || recreate.is_some() {
                adjust(lock.file(), &path, self.shared)?;
            }
            let record = |n: &[u8]| {
                new.map(|id| {
                    let msg = if edit.change == Change::Verify { b"".as_slice() } else { edit.message };
                    (creates(tx.logs, n), log_record(old.unwrap_or_else(Id::null), id, tx.committer, msg))
                })
            };
            let via_head = chain.iter().any(|(n, ..)| n == b"HEAD");
            let hops = chain.len();
            let is_link = matches!(edit.change, Change::Symbolic(_));
            for (hop, (n, owner, held)) in chain.into_iter().enumerate() {
                let alias = RefName::for_deletion(&n)?;
                prepared.updates.push(Update {
                    path: self.path(alias, false)?,
                    log: self.path(alias, true)?,
                    log_depth: depth(alias, true),
                    lock: Some(held),
                    owner,
                    action: Action::Alias,
                    record: record(&n),
                });
                if is_link {
                    steps.push(LogStep {
                        index: prepared.updates.len() - 1,
                        depth: hop,
                        name: n,
                        edit,
                        old,
                        implicit_head: false,
                    });
                }
            }
            let index = prepared.updates.len();
            let publish = matches!(action, Action::Publish | Action::Symlink(..));
            let (lock, owner) = if slot == 0 && prepared.rewrite.is_some() {
                // BranchRewrite pins and links this inode, intentionally changing its ctime.
                let owner = lock_stamp(&lock)?;
                (lock.close()?, owner)
            } else if publish || recreate.is_some() {
                lock.close_sealed()?
            } else {
                lock.close_empty_sealed()?
            };
            prepared.updates.push(Update {
                path,
                log: self.path(name, true)?,
                log_depth: depth(name, true),
                owner,
                lock: Some(lock),
                record: if publish { record(&current) } else { None },
                action,
            });
            let implicit_head =
                slot < hook_count && !via_head && matches!(&head_target, Some(Target::Symbolic(s)) if s == &current);
            if implicit_head {
                crate::transaction::check_implicit_head(tx.edits, &current)?;
                let path = self.path(head, false)?;
                check_path(&self.path(head, true)?, head, true)?;
                let (held, owner) = self.loose_timeout.take(&path)?.close_empty_sealed()?;
                if self.read(head)? != head_target {
                    return Err(Error::invalid("HEAD changed during update"));
                }
                prepared.updates.push(Update {
                    path,
                    log: self.path(head, true)?,
                    log_depth: depth(head, true),
                    lock: Some(held),
                    owner,
                    action: Action::Hold,
                    record: record(b"HEAD"),
                });
            }
            if matches!(edit.change, Change::Verify | Change::Delete) && raw.is_none() {
                prepared.verification_dirs.0.extend(prepared.created.0.drain(created..));
            }
            if deferred {
                if tx.edits.len() > 1 {
                    missing.insert(current.clone());
                }
                candidates.push((slot, current.clone(), index - hops..prepared.updates.len(), publish));
            }
            if symbolic && publish {
                steps.push(LogStep { index, depth: hops, name: current, edit, old, implicit_head });
            }
            if tx.edits.len() > 1
                && edit.follow == Follow::NoDeref
                && matches!(edit.change, Change::Set(_))
                && matches!(prepared.updates[index].action, Action::Publish)
            {
                pending_sets.push((index..prepared.updates.len(), edit.name));
            }
        }
        // Check packed names once after all loose locks.
        // A later child lock also occupies its parent's destination.
        let mut packed = (!candidates.is_empty()).then(|| self.packed_view()).transpose()?;
        for (slot, name, range, publish) in candidates {
            let view = packed.as_mut().ok_or_else(|| Error::invalid("missing packed reference view"))?;
            let conflict = packed_conflict::<H>(view, &name)?
                .or_else(|| pending_child(&missing, &name).map(|child| pending_conflict(&name, child)));
            let Some(error) = conflict else {
                if publish {
                    destinations.push(name);
                }
                continue;
            };
            missing.remove(&name);
            let Some(hook) = &mut tx.hook else { return Err(error) };
            hook.reject(slot, &name, "refname conflict", error)
                .inspect_err(|_| abort_deletes(&mut tx.hook, &delete_lines))?;
            for update in &mut prepared.updates[range] {
                update.action = Action::Hold;
                update.record = None;
            }
        }
        drop(packed);
        if symbolic {
            prepared.symbolic_logs = Some(symbolic_logs(self.clone(), steps, tx.logs, tx.committer));
        }
        spellings.check()?;
        // A later child lock can turn an earlier destination into a directory
        // even when the two byte prefixes differ on a folding filesystem.
        for (range, name) in pending_sets {
            if matches!(prepared.updates[range.start].action, Action::Publish)
                && !blocked.contains_key(&prepared.updates[range.start].path)
                && prepared.updates[range.start].path.is_dir()
            {
                let Some(rows) = rejected.as_deref_mut() else {
                    let target = String::from_utf8_lossy(name.as_bytes());
                    return Err(Error::invalid(format!(
                        "cannot lock ref '{target}': directory exists; cannot create '{target}'"
                    )));
                };
                for item in &mut prepared.updates[range] {
                    item.action = Action::Hold;
                    item.record = None;
                }
                rows.push(crate::Rejection::NameConflict(name.as_bytes().to_vec()));
            }
        }
        if prepared.rewrite.is_some()
            && !matches!(&prepared.updates[..], [a, b, ..] if matches!(a.action, Action::Publish) && matches!(b.action, Action::Publish))
        {
            return Err(Error::invalid("incomplete branch rewrite"));
        }
        if !destinations.is_empty() && prepared.rewrite.is_none() && hook_count == tx.edits.len() {
            let files = self.clone();
            let mut cleanup = Vec::new();
            for bytes in &destinations {
                if blocked.is_empty() {
                    break;
                }
                if let Some(dirs) = blocked.remove(&self.path(RefName::new(bytes)?, false)?) {
                    for dir in dirs {
                        let meta = dir.symlink_metadata().map_err(|e| Error::io("inspect probe directory", &dir, e))?;
                        cleanup.push((dir, meta));
                    }
                }
            }
            prepared.check_new = Some(Box::new(move || {
                for (dir, stamp) in &cleanup {
                    check_draft(dir, stamp)?;
                }
                drop(NewParents(cleanup.into_iter().map(|(dir, _)| dir).collect()));
                files.check_new_destinations(&destinations)
            }));
        }
        prepared.lines = rows.finish();
        let deletes: Vec<_> = deletes
            .into_iter()
            .filter_map(|(i, name)| matches!(prepared.updates[i].action, Action::Delete(_)).then_some(name))
            .collect();
        let packed_guard = (!deletes.is_empty()).then(|| self.lock_packed()).transpose()?;
        for (slot, edit, name, old, raw, delete_prefix) in observed {
            if !edit.expected.matches(raw.as_ref(), old) {
                let raw = raw.as_ref();
                if !(edit.expected == Expected::Missing && old.is_none() && matches!(raw, Some(Target::Symbolic(_)))) {
                    let rejection = crate::transaction::mismatch(&mut tx.hook, slot, edit, &name, old, raw);
                    abort_deletes(&mut tx.hook, &delete_lines[..delete_prefix]);
                    rejection?;
                }
                return Err(crate::transaction::locked_mismatch(edit, &name, old, raw));
            }
        }
        if let Some(guard) = packed_guard {
            let mut payload = tx.hook.as_mut().map(|hook| (&mut **hook as &mut dyn TransactionHook, delete_lines));
            let shadow = match tx.edits {
                [_, dest] if hook_count == 1 && matches!(dest.change, Change::Set(_)) => Some(dest.name),
                _ => None,
            };
            prepared.packed = Some(Box::new(self.stage_locked_deletes(guard, &deletes, &mut payload, shadow)?));
        } else {
            abort_deletes(&mut tx.hook, &delete_lines);
        }
        prepared.hook = tx.hook;
        notify(&mut prepared.hook, Phase::Prepared, &prepared.lines)?;
        Ok(prepared)
    }

    // A peer can install a child beneath a locked absent parent, then pack it
    // and prune the directory. Check both stores before publishing any sibling.
    fn check_new_destinations(&self, names: &[Vec<u8>]) -> Result<()> {
        for bytes in names {
            let name = RefName::new(bytes)?;
            let path = self.path(name, false)?;
            check_path(&path, name, false)?;
            match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("check new reference", path, e)),
                Ok(_) => return Err(Error::invalid("new reference destination changed during transaction")),
            }
        }
        let mut packed = self.packed_view()?;
        for bytes in names {
            if packed.lookup::<H>(RefName::new(bytes)?)?.is_some() {
                return Err(Error::invalid("new reference destination changed during transaction"));
            }
            if let Some(error) = packed_conflict::<H>(&mut packed, bytes)? {
                return Err(error);
            }
        }
        Ok(())
    }

    fn ancestor_conflict(&self, requested: RefName<'_>, name: RefName<'_>, error: &Error) -> Option<Error> {
        if matches!(error.reason(), fori_core::Reason::Io {source, ..} if matches!(source.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory))
        {
            let bytes = name.as_bytes();
            for i in memchr::memchr_iter(b'/', bytes) {
                if let Some(parent) = bytes.get(..i).and_then(|p| RefName::new(p).ok())
                    && matches!(self.read(parent), Ok(Some(_)))
                {
                    let loose = self.path(parent, false).is_ok_and(|p| p.is_file());
                    return Some(conflict(bytes, parent.as_bytes(), loose.then_some(requested)));
                }
            }
        }
        None
    }

    // A proven collision or nonempty directory can reject one destination.
    // Inspection and removal errors still abort the transaction.
    fn check_conflicts(
        &self,
        requested: RefName<'_>,
        name: RefName<'_>,
        names: &BTreeSet<Vec<u8>>,
        missing: &BTreeSet<Vec<u8>>,
        future: &BTreeSet<&[u8]>,
        deferred: bool,
    ) -> Result<Option<Error>> {
        let bytes = name.as_bytes();
        let path = self.path(name, false)?;
        let blocked = match remove_empty_tree(&path) {
            Ok(()) => false,
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "reference has descendants") => {
                true
            }
            Err(e) => return Err(e),
        };
        if blocked {
            // The directory may contain only our locks. Git checks all requested
            // ancestors first, then actual descendants, then pending descendants.
            for pos in memchr::memchr_iter(b'/', bytes) {
                let parent = &bytes[..pos];
                if names.contains(parent) || future.contains(parent) {
                    return Ok(Some(locked_pending(requested, bytes, parent)));
                }
            }
            let mut prefix = bytes.to_vec();
            prefix.push(b'/');
            let mut loose = BTreeMap::new();
            self.overlay(&prefix, false, &mut loose, &mut BTreeSet::new())?;
            let first = self.packed_view()?.first::<H>(&prefix, None)?.map(|(key, _, _)| key);
            if let Some(child) = first.as_deref().into_iter().chain(loose.keys().next().map(Vec::as_slice)).min() {
                return Ok(Some(conflict(bytes, child, Some(requested))));
            }
            let prior = pending_child(names, bytes);
            if let Some(child) = prior.into_iter().chain(pending_child(future, bytes)).min() {
                return Ok(Some(locked_pending(requested, bytes, child)));
            }
            let requested = String::from_utf8_lossy(requested.as_bytes());
            let target = String::from_utf8_lossy(bytes);
            let display = std::env::current_dir().ok().and_then(|cwd| path.strip_prefix(cwd).ok()).unwrap_or(&path);
            return Ok(Some(Error::invalid(format!(
                "cannot lock ref '{requested}': there is a non-empty directory '{}' blocking reference '{target}'",
                display.display()
            ))));
        }
        if !deferred && let Some(error) = packed_conflict::<H>(&mut self.packed_view()?, bytes)? {
            return Ok(Some(error));
        }
        for i in memchr::memchr_iter(b'/', bytes) {
            let parent = &bytes[..i];
            if names.contains(parent) && !missing.contains(parent) {
                return Ok(Some(pending_conflict(parent, bytes)));
            }
        }
        Ok(None)
    }
}

fn abort_deletes(hook: &mut Option<&mut dyn TransactionHook>, lines: &[u8]) {
    if !lines.is_empty() {
        let _ = notify(hook, Phase::Aborted, lines);
    }
}

fn unresolved(requested: RefName<'_>, target: RefName<'_>, suffix: &str) -> Error {
    let requested = String::from_utf8_lossy(requested.as_bytes());
    let target = String::from_utf8_lossy(target.as_bytes());
    Error::invalid(format!("cannot lock ref '{requested}': unable to resolve reference '{target}'{suffix}"))
}

fn packed_conflict<H: HashKind>(packed: &mut crate::packed::View, bytes: &[u8]) -> Result<Option<Error>> {
    let mut prefix = bytes.to_vec();
    prefix.push(b'/');
    if let Some((child, _, _)) = packed.first::<H>(&prefix, None)? {
        return Ok(Some(conflict(bytes, &child, None)));
    }
    for pos in memchr::memchr_iter(b'/', bytes) {
        let parent = &bytes[..pos];
        if packed.lookup::<H>(RefName::for_deletion(parent)?)?.is_some() {
            return Ok(Some(conflict(bytes, parent, None)));
        }
    }
    Ok(None)
}

fn locked_pending(requested: RefName<'_>, name: &[u8], child: &[u8]) -> Error {
    let requested = String::from_utf8_lossy(requested.as_bytes());
    Error::invalid(format!("cannot lock ref '{requested}': {}", pending_conflict(name, child)))
}

pub(crate) fn pending_child<'a, T: Ord + std::borrow::Borrow<[u8]>>(
    names: &'a BTreeSet<T>,
    name: &[u8],
) -> Option<&'a [u8]> {
    if names.is_empty() {
        return None;
    }
    let mut prefix = name.to_vec();
    prefix.push(b'/');
    let first =
        names.range::<[u8], _>((std::ops::Bound::Included(prefix.as_slice()), std::ops::Bound::Unbounded)).next()?;
    let key = first.borrow();
    key.starts_with(&prefix).then_some(key)
}

pub(crate) fn pending_conflict(parent: &[u8], child: &[u8]) -> Error {
    Error::invalid(format!(
        "cannot process '{}' and '{}' at the same time",
        String::from_utf8_lossy(parent),
        String::from_utf8_lossy(child)
    ))
}

pub(crate) fn conflict(name: &[u8], existing: &[u8], requested: Option<RefName<'_>>) -> Error {
    let name = String::from_utf8_lossy(name);
    let existing = String::from_utf8_lossy(existing);
    let reason = format!("'{existing}' exists; cannot create '{name}'");
    if let Some(requested) = requested {
        Error::invalid(format!("cannot lock ref '{}': {reason}", String::from_utf8_lossy(requested.as_bytes())))
    } else {
        Error::invalid(reason)
    }
}

fn remove_empty_tree(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        let mut dirs = vec![path.to_owned()];
        let mut pos = 0;
        while let Some(dir) = dirs.get(pos).cloned() {
            let err = |e| Error::io("inspect reference directory", &dir, e);
            for child in fs::read_dir(&dir).map_err(err)? {
                let child = child.map_err(err)?;
                if !child.file_type().map_err(err)?.is_dir() {
                    return Err(Error::invalid("reference has descendants"));
                }
                dirs.push(child.path());
            }
            pos += 1;
        }
        for dir in dirs.iter().rev() {
            fs::remove_dir(dir).map_err(|e| Error::io("remove empty reference directory", dir, e))?;
        }
    }
    Ok(())
}

impl<H: HashKind> Files<H> {
    // Caller holds both the loose ref and log locks. Never expose a stale
    // packed stash when removing its last loose value.
    pub(crate) fn remove_last_stash(&self, reference: &Path, log: &Path, guards: [Reservation; 2]) -> Result<()> {
        let mut packed = self.stage_deletes(&[b"refs/stash".to_vec()], &mut None, None)?;
        for (lock, stamp) in &guards {
            check_reservation(lock, stamp)?;
        }
        if let Some(file) = packed.replacement.take() {
            packed.guard.install(file)?;
        } else {
            packed.guard.check(None)?;
        }
        let [(ref_lock, ref_owner), (log_lock, log_owner)] = guards;
        check_reservation(&ref_lock, &ref_owner)?;
        unlink(reference)?;
        crate::published();
        check_reservation(&log_lock, &log_owner)?;
        unlink(log)?;
        crate::published();
        Ok(())
    }

    fn stage_deletes(
        &self,
        deletes: &[Vec<u8>],
        payload: &mut Option<(&mut dyn TransactionHook, Vec<u8>)>,
        destination: Option<RefName<'_>>,
    ) -> Result<PackedDelete> {
        self.stage_locked_deletes(self.lock_packed()?, deletes, payload, destination)
    }

    fn stage_locked_deletes(
        &self,
        guard: PackedGuard,
        deletes: &[Vec<u8>],
        payload: &mut Option<(&mut dyn TransactionHook, Vec<u8>)>,
        destination: Option<RefName<'_>>,
    ) -> Result<PackedDelete> {
        let (mut hook, lines) = payload.take().unzip();
        let hook = &mut hook;
        let lines = lines.unwrap_or_default();
        let path = guard.path.clone();
        let mut packed = crate::packed::View::open(&path, &self.common)?;
        let mut needed = false;
        for n in deletes {
            needed |= packed.lookup::<H>(RefName::for_deletion(n)?)?.is_some();
        }
        let shadow = destination.map(|name| packed.lookup::<H>(name)).transpose()?.flatten().is_some();
        let replacement = if needed {
            let bytes = packed.read_all::<H>()?;
            if let Err(err) = notify(hook, Phase::Preparing, &lines) {
                let _ = notify(hook, Phase::Aborted, &lines);
                return Err(err);
            }
            let deletes: BTreeSet<&[u8]> = deletes.iter().map(Vec::as_slice).collect();
            let mut tmp = TempFile::create(path.with_added_extension("new"), FileMode::Normal)?;
            adjust(tmp.file(), &path, self.shared)?;
            let mut out = io::BufWriter::new(&mut tmp);
            out.write_all(crate::pack::HEADER).map_err(|e| Error::io("write packed header", &path, e))?;
            let mut skip = false;
            for line in bytes.split_inclusive(|b| *b == b'\n') {
                if line.starts_with(b"#") {
                    continue;
                }
                if !line.starts_with(b"^") {
                    skip = line
                        .trim_ascii_end()
                        .splitn(2, |b| *b == b' ')
                        .nth(1)
                        .is_some_and(|name| deletes.contains(name));
                }
                if !skip {
                    out.write_all(line).map_err(|e| Error::io("rewrite packed references", &path, e))?;
                }
            }
            out.flush().map_err(|e| Error::io("flush packed references", &path, e))?;
            drop(out);
            if let Some(method) = self.sync {
                fori_core::fsync_with(tmp.file(), method).map_err(|e| Error::io("sync packed references", &path, e))?;
            }
            let tmp = Rewrite::new(tmp)?;
            if let Err(err) = notify(hook, Phase::Prepared, &lines) {
                drop(tmp);
                let _ = notify(hook, Phase::Aborted, &lines);
                return Err(err);
            }
            Some(tmp)
        } else {
            let _ = notify(hook, Phase::Aborted, &lines);
            None
        };
        Ok(PackedDelete { guard, replacement, lines, shadow })
    }
}
