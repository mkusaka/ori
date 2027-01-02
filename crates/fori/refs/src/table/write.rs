mod pair;
mod publication;
use super::{Reftable, Settings, Snapshot, encode::Delta};
use crate::{
    Change, Expected, Follow, Peel, Phase, Target, Transaction, TransactionHook,
    name::local,
    publish::creates,
    transaction::{hook_line, log_record, notify},
};
use fori_core::{ClosedLock, Error, FileMode, HashKind, Id, Lock, Reason, Result, TempFile};
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

// A failed paired restore can leave the only pre-update manifest here.
// Even a single-stack append can compact away the members it names.
pub(super) fn require_clear(list: &Path) -> Result<()> {
    let path = list.with_file_name("tables.list.prev");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("inspect saved tables.list", &path, e)),
        Ok(_) => Err(Error::invalid(format!("check linked stack recovery at {} before updating", path.display()))),
    }
}

#[must_use]
pub struct TablePrepared<'a> {
    publications: Vec<Pending>,
    verified: Verification,
    bases: Option<Box<pair::Bases>>,
    settings: Settings,
    auto_compact: fn(&Path, Settings) -> super::compact::Outcome,
    hook: Option<&'a mut dyn TransactionHook>,
    lines: Vec<u8>,
}
enum Pending {
    Verify(Lock),
    Write { dir: PathBuf, list: Lock, prefix: Vec<u8>, min: u64, index: u64, bytes: Vec<u8> },
}
// A write can depend on a cached old value, even without an explicit verify edit.
// Keep the generations, not a descriptor per immutable table.
#[derive(Default)]
struct Verification {
    inputs: Vec<(PathBuf, fs::Metadata)>,
    locks: Vec<(PathBuf, fs::Metadata)>,
}

impl Verification {
    fn capture<H: HashKind>(&mut self, lock: &Lock, snapshot: &Snapshot<H>) -> Result<()> {
        let path = lock.path().with_file_name("tables.list");
        let stamp = path.symlink_metadata().map_err(|e| Error::io("inspect tables.list", &path, e))?;
        fori_core::verify_file(&path, &stamp, &snapshot.list)?;
        self.capture_generations(lock, &snapshot.members, stamp)
    }

    fn capture_point<H: HashKind>(&mut self, lock: &Lock, stack: &super::point::Stack<H>) -> Result<()> {
        // The point view already read this exact manifest under the lock.
        self.capture_generations(lock, &stack.meta.members, stack.manifest.clone())
    }

    fn capture_generations(
        &mut self,
        lock: &Lock,
        members: &[(PathBuf, fs::Metadata)],
        stamp: fs::Metadata,
    ) -> Result<()> {
        let owner = lock.file().metadata().map_err(|e| Error::io("inspect list lock", lock.path(), e))?;
        self.inputs.extend_from_slice(members);
        self.inputs.push((lock.path().with_file_name("tables.list"), stamp));
        self.locks.push((lock.path().to_owned(), owner));
        Ok(())
    }

    fn locked<H: HashKind>(list: &Lock, snapshot: &Snapshot<H>) -> Result<Self> {
        require_clear(list.path())?;
        let mut verified = Self::default();
        verified.capture(list, snapshot)?;
        verified.check()?;
        Ok(verified)
    }

    fn check(&self) -> Result<()> {
        for (path, expected) in self.inputs.iter().chain(&self.locks) {
            let current = path.symlink_metadata().map_err(|e| Error::io("inspect verified stack", path, e))?;
            if !crate::files::same_generation(expected, &current) {
                return Err(Error::invalid(format!("{} changed during reference verification", path.display())));
            }
        }
        Ok(())
    }
}

pub(super) struct Publication {
    table: TempFile,
    path: PathBuf,
    name: String,
}
use crate::publish::{adjust, check_draft};

pub(super) enum ListEdit<'a> {
    Append(Option<Publication>),
    Compact { prefix: &'a [u8], suffix: &'a [&'a str], check_inputs: &'a dyn Fn() -> Result<()> },
}

impl Publication {
    fn install(self, installed: &mut Vec<(PathBuf, fs::Metadata)>) -> Result<()> {
        let expected = self.table.file().metadata().map_err(|e| Error::io("inspect table", self.table.path(), e))?;
        let draft = self.table.path().to_owned();
        if let Err(error) = self.table.persist_new(&self.path) {
            // Only unlink fails after the link succeeded. A link collision is never ours to undo.
            if let Reason::Io { action: "unlink", path, .. } = error.reason()
                && *path == draft
            {
                installed.push((self.path, expected.clone()));
                installed.push((draft, expected));
            }
            return Err(error);
        }
        installed.push((self.path, expected));
        crate::published();
        Ok(())
    }

    pub(super) fn publish(self, list: Lock, original: &[u8], edit: ListEdit<'_>, settings: Settings) -> Result<()> {
        self.prepare(list, original, edit, settings)?.commit(original)
    }

    fn append<H: HashKind>(
        self,
        dir: &Path,
        list: Lock,
        original: &[u8],
        mut verified: Verification,
        second: Option<Publication>,
        settings: Settings,
    ) -> Result<()> {
        let boundary = if let Some(extra) = &second {
            adjust(extra.table.file(), extra.table.path(), settings.shared)?;
            Some(extra.name.clone())
        } else {
            None
        };
        verified.check()?;
        let mut installed = self.prepare(list, original, ListEdit::Append(second), settings)?;
        // The written list lock now belongs to Installed, which checks it at rename.
        verified.locks.clear();
        installed.commit_verified(original, &verified)?;
        // Publish both indices together, then replay the two geometric decisions in order.
        if let Some(boundary) = boundary {
            super::compact::before_second::<H>(dir, settings, &boundary)?;
        }
        super::compact::auto::<H>(dir, settings).result
    }

    fn prepare(self, mut list: Lock, original: &[u8], edit: ListEdit<'_>, settings: Settings) -> Result<Installed> {
        let (prefix, suffix, second, validate) = match edit {
            ListEdit::Append(second) => (original, &[][..], second, None),
            ListEdit::Compact { prefix, suffix, check_inputs } => (prefix, suffix, None, Some(check_inputs)),
        };
        let sync = settings.sync;
        adjust(self.table.file(), self.table.path(), settings.shared)?;
        adjust(list.file(), list.path(), settings.shared)?;
        list.write_all(prefix)
            .and_then(|()| writeln!(list, "{}", self.name))
            .map_err(|e| Error::io("write tables.list", list.path(), e))?;
        for name in second.iter().map(|d| d.name.as_str()).chain(suffix.iter().copied()) {
            writeln!(list, "{name}").map_err(|e| Error::io("write tables.list", list.path(), e))?;
        }
        if let Some(method) = sync {
            fori_core::fsync_with(list.file(), method).map_err(|e| Error::io("sync tables.list", list.path(), e))?;
        }
        // A failed list write or close must not strand an unlisted immutable table.
        let owner = list.file().metadata().map_err(|e| Error::io("inspect list lock", list.path(), e))?;
        let lock_path = list.path().to_owned();
        let mut installed = Installed { list: Some(list.close()?), lock_path, owner, tables: Vec::new(), pins: None };
        check_draft(&installed.lock_path, &installed.owner)?;
        for draft in std::iter::once(self).chain(second) {
            draft.install(&mut installed.tables)?;
        }
        if let Some(check_inputs) = validate {
            check_inputs()?;
        }
        Ok(installed)
    }
}

// Keep rollback responsibility until the list lock takes it over at rename.
struct Installed {
    list: Option<ClosedLock>,
    lock_path: PathBuf,
    owner: fs::Metadata,
    tables: Vec<(PathBuf, fs::Metadata)>,
    pins: Option<pair::Pins>,
}

impl Drop for Installed {
    fn drop(&mut self) {
        if self.list.is_some()
            && let Err(error) = self.rollback()
        {
            eprintln!("warning: rollback failed: {error}");
        }
    }
}

// A peer may have replaced the list. Never follow it, wait for a pipe
// writer or treat a partial list as authority to unlink.
fn inspect_list(path: &Path, inspect: impl FnOnce(&mut dyn Read, u64, &Path) -> Result<()>) -> Result<fs::Metadata> {
    let read = |e| Error::io("inspect live tables.list", path, e);
    let (file, stamp) = fori_core::open_regular(path).map_err(read)?;
    let mut input = (&file).take(stamp.len().saturating_add(1));
    inspect(&mut input, stamp.len(), path)?;
    if input.limit() != 1 || !crate::files::same_generation(&stamp, &path.symlink_metadata().map_err(read)?) {
        return Err(Error::invalid("tables.list changed during inspection"));
    }
    Ok(stamp)
}

// A peer can append more than we compacted away. Bound memory by one
// component, not by the size of either version of our own manifest.
pub(super) fn visit_list(path: &Path, mut visit: impl FnMut(&str) -> Result<()>) -> Result<fs::Metadata> {
    inspect_list(path, |input, _, list| {
        let mut reader = BufReader::new(input);
        let mut line = Vec::new();
        loop {
            line.clear();
            // A partial or implausibly long component is not authority to unlink.
            reader
                .by_ref()
                .take(4096)
                .read_until(b'\n', &mut line)
                .map_err(|e| Error::io("inspect live tables.list", list, e))?;
            if line.is_empty() {
                return Ok(());
            }
            if !line.ends_with(b"\n") {
                return Err(Error::corrupt("oversized or unterminated reftable list entry"));
            }
            // Readers tolerate blank lines, but padding is not evidence of a valid peer append.
            let name = super::list_names(&line, false)?.next().ok_or_else(|| Error::corrupt("empty table name"))?;
            visit(name)?;
        }
    })
}

impl Installed {
    fn listed(&self, path: &Path) -> Result<bool> {
        let member = path.file_name().ok_or_else(|| Error::invalid("missing table name"))?.as_encoded_bytes();
        let mut found = false;
        visit_list(&self.lock_path.with_file_name("tables.list"), |name| {
            found |= name.as_bytes().eq_ignore_ascii_case(member) || fori_core::hfs_alias(name.as_bytes(), member);
            Ok(())
        })?;
        Ok(found)
    }

    fn rollback(&self) -> Result<()> {
        for (path, expected) in &self.tables {
            // Never roll back a link already adopted by another list.
            if self.listed(path)? {
                continue;
            }
            if let Some(pins) = &self.pins {
                pins.check_lock(self)?;
            } else {
                check_draft(&self.lock_path, &self.owner)?;
            }
            if let Err(error) = check_draft(path, expected) {
                eprintln!("warning: leaving unpublished table in place: {error}");
                continue;
            }
            fs::remove_file(path).map_err(|e| Error::io("remove unpublished table", path, e))?;
        }
        Ok(())
    }

    fn check_tables(&self, original: &[u8]) -> Result<()> {
        inspect_list(&self.lock_path.with_file_name("tables.list"), |input, len, list| {
            let changed = || Error::invalid("tables.list changed during reference publication");
            if len != original.len() as u64 {
                return Err(changed());
            }
            let mut current = Vec::with_capacity(original.len());
            input.read_to_end(&mut current).map_err(|e| Error::io("inspect live tables.list", list, e))?;
            if !current.is_empty() && !current.ends_with(b"\n") {
                return Err(Error::corrupt("unterminated reftable list"));
            }
            if current != original {
                return Err(changed());
            }
            Ok(())
        })?;
        for (path, expected) in &self.tables {
            check_draft(path, expected)?;
        }
        require_clear(&self.lock_path)
    }

    fn commit(&mut self, original: &[u8]) -> Result<()> {
        self.commit_with(|stack| stack.check_tables(original), |_| Ok(()))
    }

    fn commit_verified(&mut self, original: &[u8], verified: &Verification) -> Result<()> {
        self.commit_with(|stack| stack.check_tables(original).and_then(|()| verified.check()), |_| Ok(()))
    }

    fn commit_with(
        &mut self,
        validate: impl FnOnce(&Self) -> Result<()>,
        restore: impl Fn(&Self) -> Result<()>,
    ) -> Result<()> {
        let list = self.list.take().ok_or_else(|| Error::invalid("missing table list lock"))?;
        // Restore while both locks are held; clean up unadopted tables even if restoration fails.
        let rollback = || restore(self).and(self.rollback());
        publication::finish(
            validate(self),
            || check_draft(&self.lock_path, &self.owner),
            |cause| {
                if let Err(error) = rollback() {
                    eprintln!("warning: rollback failed: {error}");
                }
                cause
            },
            || list.commit_or_rollback(rollback),
        )?;
        crate::published();
        Ok(())
    }
}

struct Addition {
    stack: Installed,
    original: Vec<u8>,
    bytes: Vec<u8>,
    dir: PathBuf,
}

impl Drop for TablePrepared<'_> {
    fn drop(&mut self) {
        self.publications.clear();
        let _ = notify(&mut self.hook, Phase::Aborted, &self.lines);
    }
}
impl TablePrepared<'_> {
    pub(crate) fn discard_input(mut self) {
        self.hook = None;
    }
    pub fn abort(self) {
        drop(self);
    }
    fn finish_prepare(mut self) -> Result<Self> {
        self.bases = pair::Bases::capture(&self.publications)?;
        // Never offer a displaced cached member to the prepared hook.
        if self.hook.is_some() {
            self.check_bases()?;
            notify(&mut self.hook, Phase::Prepared, &self.lines)?;
        }
        // A caller may publish other effects as soon as prepare succeeds.
        self.check_bases()?;
        Ok(self)
    }

    fn check_bases(&self) -> Result<()> {
        for pending in &self.publications {
            if let Pending::Write { list, .. } = pending {
                require_clear(list.path())?;
            }
        }
        if let Some(bases) = &self.bases {
            bases.check(&self.publications)?;
        }
        self.verified.check()
    }

    pub fn commit(mut self) -> Result<()> {
        self.check_bases()?;
        let mut hook = self.hook.take();
        // A linked HEAD log and its shared branch must both be ready before either list moves.
        let mut additions = Vec::new();
        let mut guards = Vec::new();
        let read_only = self.publications.iter().all(|p| matches!(p, Pending::Verify(_)));
        let mut cleanup = Ok(());
        for pending in self.publications.drain(..) {
            match pending {
                // Only a transaction with no writes has already finished at guard release.
                Pending::Verify(lock) => match lock.close() {
                    Ok(guard) => guards.push(guard),
                    Err(error) if read_only => cleanup = cleanup.and(Err(error)),
                    Err(error) => return Err(error),
                },
                Pending::Write { dir, list, prefix, min, index, bytes } => {
                    let publication = stage(&dir, min, index, &bytes, self.settings.sync)?;
                    let installed = publication.prepare(list, &prefix, ListEdit::Append(None), self.settings)?;
                    additions.push(Addition { stack: installed, original: prefix, bytes, dir });
                }
            }
        }

        // Staged list drafts have their own publication checks. Only unused locks stay unchanged.
        self.verified.locks.retain(|(path, _)| guards.iter().any(|guard| guard.path() == path));
        match additions.as_mut_slice() {
            [] => self.verified.check()?,
            [one] => one.stack.commit_verified(&one.original, &self.verified)?,
            [first, second] => {
                self.verified.check()?;
                let bases = self.bases.take().ok_or_else(|| Error::invalid("missing paired list generations"))?;
                let discard =
                    pair::commit(first, second, *bases, self.settings)?.discard(&first.original).inspect_err(|error| {
                        eprintln!("warning: both reference stacks were published; do not repeat the update: {error}");
                    });
                drop(first.stack.list.take());
                // Keep both published generations intact for inspection on a failed discard.
                discard.map_err(Error::after_ref_publication)?;
            }
            _ => return Err(Error::invalid("too many reftable stacks")),
        }
        drop(guards);
        let mut late = Ok(());
        let mut finished = true;
        for addition in additions {
            let outcome = (self.auto_compact)(&addition.dir, self.settings);
            finished &= outcome.finished;
            late = late.and(outcome.result);
        }
        // Git's committed hook requires a successful backend finish, not just a visible append.
        if finished {
            let _ = notify(&mut hook, Phase::Committed, &self.lines);
        }
        late.map_err(Error::after_ref_publication).and(cleanup)
    }
}

pub(super) fn stage(
    dir: &Path,
    min: u64,
    max: u64,
    data: &[u8],
    sync: Option<fori_core::FsyncMethod>,
) -> Result<Publication> {
    stage_with(dir, min, max, sync, |write| write(data))
}

pub(super) fn stage_with(
    dir: &Path,
    min: u64,
    max: u64,
    sync: Option<fori_core::FsyncMethod>,
    write: impl FnOnce(&mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>,
) -> Result<Publication> {
    let mut table = TempFile::new(dir, FileMode::Normal)?;
    let salt = crc32fast::hash(table.path().as_os_str().as_encoded_bytes());
    let name = format!("0x{min:012x}-0x{max:012x}-{salt:08x}.ref");
    let path = dir.join(&name);
    write(&mut |bytes| table.write_all(bytes).map_err(|e| Error::io("write reftable", &path, e)))?;
    if let Some(method) = sync {
        fori_core::fsync_with(table.file(), method).map_err(|e| Error::io("sync reftable", &path, e))?;
    }
    Ok(Publication { table, path, name })
}

type Chain<H> = (Vec<Vec<u8>>, Vec<u8>, Option<Id<H>>);

#[derive(Clone, Copy)]
enum ReadStack<'a, H: HashKind> {
    Full(&'a Snapshot<H>),
    Point(&'a super::point::Stack<H>),
}
impl<H: HashKind> ReadStack<'_, H> {
    fn read(&self, name: &[u8]) -> Result<Option<Target<H>>> {
        match self {
            Self::Full(s) => Ok(s.refs.get(name).map(|(_, target)| target.clone())),
            Self::Point(s) => s.read(name),
        }
    }
    fn child(&self, prefix: &[u8], moving: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Full(s) => Ok(s
                .refs
                .range(prefix.to_vec()..)
                .map(|(n, _)| n)
                .take_while(|n| n.starts_with(prefix))
                .find(|n| Some(n.as_slice()) != moving)
                .cloned()),
            Self::Point(s) => s.first_child(prefix, |n| Some(n) == moving),
        }
    }
    fn logs(&self, name: &[u8], first_only: bool) -> Result<BTreeSet<u64>> {
        match self {
            Self::Full(s) => Ok(s
                .logs
                .get(name)
                .into_iter()
                .flat_map(|rows| rows.iter().map(|(i, _)| *i))
                .take(if first_only { 1 } else { usize::MAX })
                .collect()),
            Self::Point(s) => s.logs(name, first_only),
        }
    }
}

struct View<'a, H: HashKind> {
    current: ReadStack<'a, H>,
    shared: ReadStack<'a, H>,
}
impl<H: HashKind> View<'_, H> {
    fn stack(&self, name: &[u8]) -> &ReadStack<'_, H> {
        if local(name) { &self.current } else { &self.shared }
    }
    fn follow(&self, name: &[u8]) -> Result<Chain<H>> {
        let mut name = name.to_vec();
        let mut aliases = Vec::new();
        for _ in 0..5 {
            match self.stack(&name).read(&name)? {
                Some(Target::Symbolic(dest)) => {
                    if dest == name {
                        return Err(crate::transaction::duplicate_via(&name, &name));
                    }
                    aliases.push(std::mem::replace(&mut name, dest));
                }
                Some(Target::Direct(id, _)) => return Ok((aliases, name, Some(id))),
                None => return Ok((aliases, name, None)),
            }
        }
        Err(Error::corrupt("too many symbolic reference levels"))
    }

    // Stack additions are reserved for update targets, not for every stack
    // consulted during resolution. A checked-out branch also logs to HEAD.
    fn stacks(&self, tx: &Transaction<'_, H>) -> Result<(bool, bool)> {
        let mut shared = false;
        let mut private = false;
        let head = self.current.read(b"HEAD")?;
        for edit in tx.edits {
            let original = edit.name.as_bytes();
            let name = if edit.follow == Follow::Dereference {
                let (aliases, terminal, old) = self.follow(original)?;
                for alias in aliases {
                    private |= local(&alias);
                    shared |= !local(&alias);
                }
                // Git locks explicit edits up front, but queues a dereferenced
                // target only when it changes. A reset to HEAD can thus write
                // the linked HEAD log while the common stack is busy.
                if terminal != original && matches!(edit.change, Change::Set(id) if Some(id) == old) {
                    continue;
                }
                terminal
            } else {
                original.to_vec()
            };
            private |= local(&name) || matches!(&head, Some(Target::Symbolic(s)) if *s == name);
            shared |= !local(&name);
        }
        Ok((shared, private))
    }

    fn plan(
        &self,
        tx: &mut Transaction<'_, H>,
        index: u64,
        settings: Settings,
        moving: Option<&[u8]>,
        mut rejected: Option<&mut Vec<crate::Rejection>>,
    ) -> Result<(Delta<H>, Vec<u8>)> {
        let mut delta = Delta::default();
        let mut rows = crate::transaction::HookRows::default();
        let mut names = BTreeSet::new();
        let mut missing = BTreeSet::new();
        let mut checked = Vec::new();
        let head = self.current.read(b"HEAD")?;
        for (slot, edit) in tx.edits.iter().enumerate() {
            let original = edit.name.as_bytes();
            let (mut aliases, terminal, old) = match self.follow(original) {
                // Deleting or reasserting a self-link needs only the immediate target.
                Err(_)
                    if edit.follow == Follow::NoDeref
                        && !matches!(edit.expected, Expected::Id(_))
                        && (edit.change == Change::Delete
                            || matches!(edit.change, Change::Symbolic(dest)
                                if dest.as_bytes() == original
                                    || matches!(self.stack(original).read(original)?, Some(Target::Symbolic(old)) if old == original))) =>
                {
                    (Vec::new(), original.to_vec(), None)
                }
                result => result?,
            };
            let name = if edit.follow == Follow::NoDeref {
                aliases.clear();
                original.to_vec()
            } else {
                terminal
            };
            if edit.change != Change::Delete {
                crate::RefName::new(&name)?;
            }
            if let Some(hook) = &tx.hook {
                hook.check_target(slot, &name)?;
            }
            if !names.insert(name.clone()) {
                if !aliases.is_empty() {
                    return Err(crate::transaction::duplicate_via(&name, original));
                }
                return Err(Error::invalid("duplicate reference target"));
            }
            rows.push(aliases.len(), edit, &name);
            let raw = self.stack(&name).read(&name)?;
            if !edit.expected.matches(raw.as_ref(), old) {
                crate::transaction::mismatch(&mut tx.hook, slot, edit, &name, old, raw.as_ref())?;
                continue;
            }
            if raw.is_none() && tx.edits.len() > 1 && moving.is_none() && rejected.is_none() {
                missing.insert(name.clone());
            }
            checked.push((slot, name, aliases, old, raw));
        }
        // All accepted missing names participate, even verification and deletion.
        // Reject in input order and remove each loser from subsequent checks.
        for (slot, name, mut aliases, old, raw) in checked {
            let name = name.as_slice();
            let raw = raw.as_ref();
            let edit = &tx.edits[slot];
            let original = edit.name.as_bytes();
            if raw.is_none() || matches!(edit.change, Change::Set(_) | Change::Symbolic(_)) {
                let stack = self.stack(name);
                let pending = missing.contains(name);
                let mut conflict = None;
                for parent in memchr::memchr_iter(b'/', name).map(|pos| &name[..pos]) {
                    if Some(parent) != moving {
                        let exists = stack.read(parent)?.is_some();
                        if exists || pending && missing.contains(parent) {
                            conflict = Some((parent.to_vec(), exists));
                            break;
                        }
                    }
                }
                if conflict.is_none() {
                    let mut prefix = name.to_vec();
                    prefix.push(b'/');
                    conflict = stack.child(&prefix, moving)?.map(|child| (child, true));
                    if conflict.is_none() && pending {
                        conflict = crate::publish::pending_child(&missing, name).map(|child| (child.to_vec(), false));
                    }
                }
                if let Some((other, exists)) = conflict {
                    if let Some(rows) = rejected.as_deref_mut()
                        && edit.follow == Follow::NoDeref
                        && matches!(edit.change, Change::Set(_))
                    {
                        rows.push(crate::Rejection::NameConflict(name.to_vec()));
                        continue;
                    }
                    let error = if exists {
                        crate::publish::conflict(name, &other, None)
                    } else {
                        crate::publish::pending_conflict(name, &other)
                    };
                    let Some(hook) = &mut tx.hook else { return Err(error) };
                    hook.reject(slot, name, "refname conflict", error)?;
                    missing.remove(name);
                    continue;
                }
            }
            let (target, new) = match edit.change {
                Change::Verify => continue,
                Change::Delete if raw.is_none() => continue,
                Change::Delete => {
                    if !matches!(raw, Some(Target::Symbolic(_))) {
                        for i in self.stack(name).logs(name, false)? {
                            delta.logs.insert((name.to_vec(), Reverse(i)), None);
                        }
                    }
                    (None, Some(Id::null()))
                }
                Change::Set(id) => {
                    let peel = match tx.hook.as_ref().and_then(|hook| hook.peeled(slot)) {
                        Some(bytes) => {
                            Peel::Peeled(Id::from_bytes(bytes).ok_or_else(|| Error::invalid("invalid peeled id"))?)
                        }
                        None => Peel::Unknown,
                    };
                    (Some(Target::Direct(id, peel)), Some(id))
                }
                Change::Symbolic(dest) => {
                    let id = if dest.as_bytes() == original { old } else { self.follow(dest.as_bytes())?.2 };
                    (Some(Target::Symbolic(dest.as_bytes().to_vec())), id)
                }
            };
            let unchanged =
                matches!((raw, &target), (Some(Target::Direct(a, _)), Some(Target::Direct(b, _))) if a == b);
            if !unchanged {
                delta.refs.insert(name.to_vec(), (index, target));
            }
            if let Some(id) = new {
                if matches!(&head, Some(Target::Symbolic(s)) if s == name)
                    && !aliases.iter().any(|alias| alias == b"HEAD")
                {
                    crate::transaction::check_implicit_head(tx.edits, name)?;
                    aliases.push(b"HEAD".to_vec());
                }
                if !unchanged && (edit.change != Change::Delete || matches!(raw, Some(Target::Symbolic(_)))) {
                    aliases.push(name.to_vec());
                }
                for n in aliases {
                    if creates(tx.logs, &n) || !self.stack(&n).logs(&n, true)?.is_empty() {
                        delta.logs.insert(
                            (n, Reverse(index)),
                            // Git refs/reftable-backend.c limits normalized messages to half a block.
                            Some(crate::transaction::limited_record(
                                old.unwrap_or_else(Id::null),
                                id,
                                tx.committer,
                                edit.message,
                                settings.block_size / 2,
                            )),
                        );
                    }
                }
            }
        }
        for (name, (_, value)) in &delta.refs {
            if value.is_none() {
                continue;
            }
            let mut prefix = name.clone();
            prefix.push(b'/');
            if let Some((child, _)) = delta
                .refs
                .range(prefix.clone()..)
                .take_while(|(n, _)| n.starts_with(&prefix))
                .find(|(n, _)| Some(n.as_slice()) != moving)
            {
                return Err(crate::publish::pending_conflict(name, child));
            }
        }
        let lines = rows.finish();
        Ok((delta, lines))
    }
}

impl<H: HashKind> Reftable<H> {
    /// Publish an unhooked branch rewrite and its create-only backup on one stack.
    /// The caller must validate commit objects and rule out transaction hooks.
    pub fn rewrite_with_backup(
        &self,
        rewrite: crate::Edit<'_, H>,
        backup: crate::Edit<'_, H>,
        committer: &[u8],
        logs: crate::LogPolicy,
    ) -> Result<()> {
        let branch = rewrite.name.as_bytes();
        let Expected::Direct(old) = rewrite.expected else {
            return Err(Error::invalid("branch rewrite requires a direct old value"));
        };
        if self.common.is_some()
            || !branch.starts_with(b"refs/heads/")
            || backup.name.as_bytes().strip_prefix(b"refs/original/") != Some(branch)
            || rewrite.follow != Follow::NoDeref
            || !matches!(rewrite.change, Change::Delete | Change::Set(_))
            || rewrite.change == Change::Set(old)
            || backup.follow != Follow::NoDeref
            || backup.expected != Expected::Missing
            || backup.change != Change::Set(old)
        {
            return Err(Error::unsupported("invalid same-stack branch rewrite and backup"));
        }
        let mut first = Transaction { edits: &[rewrite], committer, logs, hook: None };
        let mut second = Transaction { edits: &[backup], committer, logs, hook: None };
        first.validate_table()?;
        second.validate_table()?;
        let list = self.settings.timeout.take(&self.dir.join("tables.list"))?;
        let snapshot = self.snapshot()?;
        let verified = Verification::locked(&list, &snapshot)?;
        let view = View { current: ReadStack::Full(&snapshot), shared: ReadStack::Full(&snapshot) };
        let overflow = || Error::corrupt("reftable index overflow");
        let next = snapshot.max.checked_add(1).ok_or_else(overflow)?;
        let last = next.checked_add(1).ok_or_else(overflow)?;
        // The namespaces are disjoint and both slots must be direct or absent.
        // Plan both against the locked image before writing either draft.
        let (change, _) = view.plan(&mut first, next, self.settings, None, None)?;
        let (save, _) = view.plan(&mut second, last, self.settings, None, None)?;
        let draft = |delta: Delta<H>, index| {
            let data = delta.encode(index, index, self.settings)?;
            stage(&self.dir, index, index, &data, self.settings.sync)
        };
        let rewrite = draft(change, next)?;
        let backup = draft(save, last)?;
        rewrite.append::<H>(&self.dir, list, &snapshot.list, verified, Some(backup), self.settings)
    }

    pub(super) fn cut_log(
        &self,
        name: crate::RefName<'_>,
        edit: crate::log::LogEdit<'_, H>,
        rewrite: bool,
        update: bool,
    ) -> Result<()> {
        crate::RefName::new(name.as_bytes())?;
        let backend = match name.split_scope().0 {
            crate::Scope::Current => self,
            crate::Scope::Shared => self.common.as_deref().unwrap_or(self),
            _ => return Err(Error::unsupported("cross-worktree reflog expiry")),
        };
        let list = self.settings.timeout.take(&backend.dir.join("tables.list"))?;
        let snapshot = backend.snapshot()?;
        let verified = Verification::locked(&list, &snapshot)?;
        let name = name.as_bytes();
        // Expiry may have listed the log before a final drop. Tombstones alone are not an empty-log marker.
        let Some(records) = snapshot.logs.get(name).filter(|records| !records.is_empty()) else {
            return if matches!(&edit, crate::log::LogEdit::Fixed(cut) if cut.witnessed() || matches!(cut, crate::LogCut::Entry(_)))
            {
                Err(Error::invalid("reflog disappeared before deletion"))
            } else {
                Ok(())
            };
        };
        let next = snapshot.max.checked_add(1).ok_or_else(|| Error::corrupt("reftable index overflow"))?;
        let mut delta = Delta::<H>::default();
        let visible = records.iter().filter_map(|(_, line)| {
            let entry = crate::log::parse::<H>(line)?;
            (!entry.old.is_null() || !entry.new.is_null()).then_some(line.as_slice())
        });
        let planned;
        let cut = match edit {
            crate::log::LogEdit::Fixed(ref cut) => cut.verify_witness(visible.clone(), update, || {
                Ok(snapshot.refs.get(name).map(|(_, target)| target.clone()))
            })?,
            crate::log::LogEdit::Expire(plan) => {
                let log = crate::Reflog::from_bytes(visible.clone().flatten().copied().collect());
                let Some(cut) = plan(&log)? else { return Ok(()) };
                planned = cut;
                &planned
            }
        };
        let cleanup = cut.check_locked(crate::RefName::new(name)?, visible, || {
            Ok(match snapshot.refs.get(name) {
                Some((_, Target::Direct(id, _))) => Some(*id),
                _ => None,
            })
        })?;
        let mut position = 0usize;
        let mut previous: Option<Id<H>> = None;
        for (&index, line) in records.iter() {
            let entry = crate::log::parse::<H>(line).ok_or_else(|| Error::corrupt("invalid table log"))?;
            if entry.old.is_null() && entry.new.is_null() {
                if cleanup || matches!(cut, crate::LogCut::Drop) {
                    delta.logs.insert((name.to_vec(), Reverse(index)), None);
                }
                continue;
            }
            let value = if cut.removes(position, &entry) {
                None
            } else {
                let mut copy = line.clone();
                if rewrite && let Some(id) = previous {
                    let hex = id.hex();
                    let old = copy.get_mut(..hex.as_bytes().len()).ok_or_else(|| Error::corrupt("short log line"))?;
                    old.copy_from_slice(hex.as_bytes());
                }
                previous = Some(entry.new);
                Some(copy)
            };
            position = position.saturating_add(1);
            delta.logs.insert((name.to_vec(), Reverse(index)), value);
        }
        if previous.is_none() && !matches!(cut, crate::LogCut::Drop) {
            // Null endpoints represent an existing but empty reflog in the table backend.
            let marker = log_record::<H>(Id::null(), Id::null(), b" <> 0 +0000", b"");
            delta.logs.insert((name.to_vec(), Reverse(next)), Some(marker));
        }
        if update
            && let Some(id) = previous.filter(|id| !id.is_null())
            && matches!(snapshot.refs.get(name), Some((_, Target::Direct(..))))
        {
            // A concurrent append can change which entry survives the cut.
            let peel = if let crate::LogCut::Entry(selected) = cut
                && let Some((tag, target)) = selected.peeled
                && tag == id
            {
                Peel::Peeled(target)
            } else {
                Peel::Unknown
            };
            delta.refs.insert(name.to_vec(), (next, Some(Target::Direct(id, peel))));
        }
        let data = delta.encode(next, next, self.settings)?;
        let publication = stage(&backend.dir, next, next, &data, self.settings.sync)?;
        let delete = if cleanup {
            let last = next.checked_add(1).ok_or_else(|| Error::corrupt("reftable index overflow"))?;
            let mut removal = Delta::<H>::default();
            removal.refs.insert(name.to_vec(), (last, None));
            removal.logs.insert((name.to_vec(), Reverse(next)), None);
            let data = removal.encode(last, last, self.settings)?;
            Some(stage(&backend.dir, last, last, &data, self.settings.sync)?)
        } else {
            None
        };
        publication.append::<H>(&backend.dir, list, &snapshot.list, verified, delete, self.settings)
    }

    fn pending(
        &self,
        list: Lock,
        snapshot: &Snapshot<H>,
        index: u64,
        delta: &Delta<H>,
        settings: Settings,
    ) -> Result<Pending> {
        if delta.refs.is_empty() && delta.logs.is_empty() {
            return Ok(Pending::Verify(list));
        }
        Ok(Pending::Write {
            dir: self.dir.clone(),
            list,
            prefix: snapshot.list.clone(),
            min: index,
            index,
            bytes: delta.encode(index, index, settings)?,
        })
    }

    /// Unlike ordinary updates, a rename occupies two consecutive indices,
    /// and the destination inherits log records at their original indices.
    pub fn prepare_relocation<'a>(
        &self,
        mut tx: Transaction<'a, H>,
        mode: crate::Relocation,
    ) -> Result<TablePrepared<'a>> {
        let pairs = tx.relocations(mode)?;
        // A backend stack addition is not a reference-transaction hook event.
        if mode == crate::Relocation::Branch {
            tx.hook = None;
        }
        let mut input = Vec::new();
        for edit in tx.edits {
            hook_line(&mut input, edit, edit.name.as_bytes());
        }
        if let Err(e) = notify(&mut tx.hook, Phase::Preparing, &input) {
            let _ = notify(&mut tx.hook, Phase::Aborted, &input);
            return Err(e);
        }
        let backend = self.common.as_deref().unwrap_or(self);
        let list = self.settings.timeout.take(&backend.dir.join("tables.list"))?;
        let snapshot = backend.snapshot()?;
        let overflow = || Error::corrupt("update index overflow");
        let min = snapshot.max.checked_add(1).ok_or_else(overflow)?;
        let view = View { current: ReadStack::Full(&snapshot), shared: ReadStack::Full(&snapshot) };
        let moving = match pairs {
            [[source, _]] if mode == crate::Relocation::Branch && source.change == Change::Delete => {
                Some(source.name.as_bytes())
            }
            _ => None,
        };
        let (mut delta, lines) = view.plan(&mut tx, min, self.settings, moving, None)?;
        // Branch relocation only logs the source deletion to HEAD. Installing
        // the destination (including an unborn checked-out branch) is not a HEAD update.
        if mode == crate::Relocation::Branch
            && !matches!(snapshot.refs.get(b"HEAD".as_slice()), Some((_, Target::Symbolic(head))) if moving == Some(head))
        {
            delta.logs.remove(&(b"HEAD".to_vec(), Reverse(min)));
        }
        let mut max = min;
        let mut next = min;
        for [source, dest] in pairs {
            let old = source.name.as_bytes();
            let new = dest.name.as_bytes();
            let rename = source.change == Change::Delete;
            if mode == crate::Relocation::Transaction {
                delta.logs.remove(&(new.to_vec(), Reverse(min)));
                let Some(records) = snapshot.logs.get(old).filter(|r| !r.is_empty()) else { continue };
                for (_, record) in records.iter() {
                    let entry = crate::log::parse::<H>(record).ok_or_else(|| Error::corrupt("invalid log"))?;
                    if entry.old.is_null() && entry.new.is_null() {
                        continue;
                    }
                    delta.logs.insert((new.to_vec(), Reverse(next)), Some(record.clone()));
                    next = next.checked_add(1).ok_or_else(overflow)?;
                }
                max = next;
                if let Change::Set(id) = dest.change {
                    let record = crate::transaction::limited_record(
                        id,
                        id,
                        tx.committer,
                        dest.message,
                        self.settings.block_size / 2,
                    );
                    delta.logs.insert((new.to_vec(), Reverse(next)), Some(record));
                }
                next = next.checked_add(1).ok_or_else(overflow)?;
                continue;
            }
            let Change::Set(id) = dest.change else { return Err(Error::invalid("expected direct branch")) };
            max = min.checked_add(u64::from(rename)).ok_or_else(overflow)?;
            let Some((_, target @ Target::Direct(_, _))) = snapshot.refs.get(old) else {
                return Err(Error::invalid("cannot move symbolic branch"));
            };
            delta.refs.insert(new.to_vec(), (max, Some(target.clone())));
            let line = |a, b| {
                crate::transaction::limited_record(a, b, tx.committer, dest.message, self.settings.block_size / 2)
            };
            if rename {
                delta.logs.insert((new.to_vec(), Reverse(min)), Some(line(id, Id::null())));
            }
            delta.logs.insert((new.to_vec(), Reverse(max)), Some(line(Id::null(), id)));
            if let Some(log) = snapshot.logs.get(old) {
                for (&index, record) in log.iter() {
                    delta.logs.insert((new.to_vec(), Reverse(index)), Some(record.clone()));
                }
            }
        }
        let mut verified = Verification::default();
        verified.capture(&list, &snapshot)?;
        let pending = Pending::Write {
            dir: backend.dir.clone(),
            list,
            prefix: snapshot.list.clone(),
            min,
            index: max,
            bytes: delta.encode(min, max, self.settings)?,
        };
        TablePrepared {
            publications: vec![pending],
            verified,
            bases: None,
            settings: self.settings,
            auto_compact: super::compact::auto::<H>,
            hook: tx.hook,
            lines,
        }
        .finish_prepare()
    }

    pub fn prepare_log<'a>(
        &self,
        mut tx: Transaction<'a, H>,
        name: crate::RefName<'_>,
        old: Id<H>,
        new: Id<H>,
        message: &[u8],
    ) -> Result<TablePrepared<'a>> {
        let backend = match name.split_scope().0 {
            crate::Scope::Current => self,
            crate::Scope::Shared => self.common.as_deref().unwrap_or(self),
            _ => return Err(Error::unsupported("cross-worktree reflog write")),
        };
        tx.begin_log(name, message)?;
        let mut prepared = TablePrepared {
            publications: Vec::new(),
            verified: Verification::default(),
            bases: None,
            settings: self.settings,
            auto_compact: super::compact::auto::<H>,
            hook: tx.hook,
            lines: Vec::new(),
        };
        let list = self.settings.timeout.take(&backend.dir.join("tables.list"))?;
        let stack = backend.point_view(true)?;
        let snapshot = &stack.meta;
        let index = snapshot.max.checked_add(1).ok_or_else(|| Error::corrupt("reftable index overflow"))?;
        let line = crate::transaction::limited_record(old, new, tx.committer, message, self.settings.block_size / 2);
        let mut delta = Delta::<H>::default();
        delta.logs.insert((name.as_bytes().to_vec(), Reverse(index)), Some(line));
        prepared.verified.capture_point(&list, &stack)?;
        prepared.publications.push(backend.pending(list, snapshot, index, &delta, self.settings)?);
        prepared.finish_prepare()
    }

    pub fn prepare<'a>(&self, tx: Transaction<'a, H>) -> Result<TablePrepared<'a>> {
        self.prepare_inner(tx, None)
    }

    pub(super) fn prepare_inner<'a>(
        &self,
        mut tx: Transaction<'a, H>,
        rejected: Option<&mut Vec<crate::Rejection>>,
    ) -> Result<TablePrepared<'a>> {
        tx.validate_table()?;
        let mut input = Vec::new();
        for edit in tx.edits {
            hook_line(&mut input, edit, edit.name.as_bytes());
        }
        if let Err(e) = notify(&mut tx.hook, Phase::Preparing, &input) {
            let _ = notify(&mut tx.hook, Phase::Aborted, &input);
            return Err(e);
        }
        // An empty streamed transaction still brackets the hook phases but
        // has no stack addition to reserve while it waits for commit.
        if tx.edits.is_empty() {
            return TablePrepared {
                publications: Vec::new(),
                verified: Verification::default(),
                bases: None,
                settings: self.settings,
                auto_compact: super::compact::auto::<H>,
                hook: tx.hook,
                lines: input,
            }
            .finish_prepare();
        }
        let shared = self.common.as_deref().unwrap_or(self);
        let linked = self.common.is_some();
        let (need_shared, need_private) = if linked {
            View {
                current: ReadStack::Point(self.point_view(true)?.as_ref()),
                shared: ReadStack::Point(shared.point_view(true)?.as_ref()),
            }
            .stacks(&tx)?
        } else {
            (true, false)
        };
        // A linked HEAD update in Git locks the worktree before following
        // its symref. Taking the common stack first can deadlock that writer.
        let current_lock =
            need_private.then(|| self.settings.timeout.take(&self.dir.join("tables.list"))).transpose()?;
        let list = need_shared.then(|| self.settings.timeout.take(&shared.dir.join("tables.list"))).transpose()?;
        let shared_stack = shared.point_view(true)?;
        let current_stack = linked.then(|| self.point_view(true)).transpose()?;
        let current_stack = current_stack.as_ref().unwrap_or(&shared_stack);
        let view = View { current: ReadStack::Point(current_stack), shared: ReadStack::Point(&shared_stack) };
        let snapshot = &shared_stack.meta;
        let current = &current_stack.meta;
        if linked && view.stacks(&tx)? != (need_shared, need_private) {
            return Err(Error::invalid("reference target changed during update"));
        }
        let overflow = || Error::corrupt("update index overflow");
        let index = if need_shared { snapshot.max } else { current.max }.checked_add(1).ok_or_else(overflow)?;
        let (mut delta, lines) = view.plan(&mut tx, index, self.settings, None, rejected)?;
        let mut publications = Vec::new();
        let mut verified = Verification::default();
        if let Some(lock) = current_lock {
            let local_index = current.max.checked_add(1).ok_or_else(overflow)?;
            let mut private = Delta::<H>::default();
            for (name, (_, target)) in delta.refs.extract_if(.., |name, _| local(name)) {
                private.refs.insert(name, (local_index, target));
            }
            for ((name, rev), line) in delta.logs.extract_if(.., |(name, _), _| local(name)) {
                let key = if line.is_some() { Reverse(local_index) } else { rev };
                private.logs.insert((name, key), line);
            }
            verified.capture_point(&lock, current_stack)?;
            publications.push(self.pending(lock, current, local_index, &private, self.settings)?);
        }
        if let Some(list) = list {
            verified.capture_point(&list, &shared_stack)?;
            publications.push(shared.pending(list, snapshot, index, &delta, self.settings)?);
        } else if !delta.refs.is_empty() || !delta.logs.is_empty() {
            return Err(Error::invalid("unlocked shared reference update"));
        }
        if tx.edits.first().is_some_and(|edit| !local(edit.name.as_bytes())) {
            publications.reverse();
        }
        TablePrepared {
            bases: None,
            publications,
            verified,
            settings: self.settings,
            auto_compact: super::compact::auto::<H>,
            hook: tx.hook,
            lines,
        }
        .finish_prepare()
    }
}
