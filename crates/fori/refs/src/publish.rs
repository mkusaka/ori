use crate::{
    Change, Edit, Expected, Files, Follow, LogPolicy, PackedRefs, Phase, RefName, RefStore, Target, Transaction,
    TransactionHook,
    transaction::{hook_line, log_record, notify},
};
use fori_core::{ClosedLock, Error, FileMode, HashKind, Id, Lock, Result, TempFile};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

struct Update {
    path: PathBuf,
    log: PathBuf,
    lock: Option<ClosedLock>,
    action: Action,
    record: Option<(bool, Vec<u8>)>,
}
enum Action {
    Publish,
    Delete(usize),
    Hold,
}
struct PackedDelete {
    _lock: Lock,
    replacement: Option<TempFile>,
    path: PathBuf,
    lines: Vec<u8>,
}

#[must_use = "dropping a prepared transaction aborts it"]
pub struct Prepared<'a> {
    updates: Vec<Update>,
    packed: Option<PackedDelete>,
    hook: Option<&'a mut dyn TransactionHook>,
    lines: Vec<u8>,
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        self.updates.clear();
        if let Some(packed) = self.packed.take()
            && packed.replacement.is_some()
        {
            let _ = notify(&mut self.hook, Phase::Aborted, &packed.lines);
        }
        let _ = notify(&mut self.hook, Phase::Aborted, &self.lines);
    }
}

fn check_path(path: &Path, name: RefName<'_>, log: bool) -> Result<()> {
    let depth = name.as_bytes().split(|b| *b == b'/').count().saturating_add(usize::from(log));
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

fn parents(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or_else(|| Error::invalid("missing reference parent"))?;
    fs::create_dir_all(parent).map_err(|e| Error::io("create reference directory", parent, e))
}
fn unlink(path: &Path) -> Result<()> {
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
fn append(path: &Path, create: bool, line: &[u8]) -> Result<()> {
    if create {
        parents(path)?;
    }
    let open = || fs::OpenOptions::new().append(true).create(create).open(path);
    let mut file = match open() {
        Ok(f) => f,
        Err(e) if !create && matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::IsADirectory) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::IsADirectory => {
            remove_empty_tree(path)?;
            open().map_err(|e| Error::io("create reflog", path, e))?
        }
        Err(e) => return Err(Error::io("open reflog", path, e)),
    };
    file.write_all(line).map_err(|e| Error::io("append reflog", path, e))?;
    fori_core::close(file).map_err(|e| Error::io("close reflog", path, e))
}

impl Prepared<'_> {
    pub fn abort(self) {
        drop(self);
    }
    pub fn commit(mut self) -> Result<()> {
        let mut hook = self.hook.take();
        for item in &mut self.updates {
            if let Some((create, line)) = &item.record {
                append(&item.log, *create, line)?;
                crate::published();
            }
            if matches!(item.action, Action::Publish) {
                item.lock.take().ok_or_else(|| Error::invalid("missing reference lock"))?.commit()?;
                crate::published();
            }
        }
        for item in &self.updates {
            if let Action::Delete(depth) = item.action {
                unlink(&item.log)?;
                crate::published();
                prune(&item.log, depth);
            }
        }
        if let Some(packed) = &mut self.packed
            && let Some(file) = packed.replacement.take()
        {
            file.persist(&packed.path)?;
            crate::published();
            let _ = notify(&mut hook, Phase::Committed, &packed.lines);
        }
        for item in &self.updates {
            if matches!(item.action, Action::Delete(_)) {
                unlink(&item.path)?;
                crate::published();
            }
        }
        self.packed = None;
        for item in self.updates.drain(..) {
            drop(item.lock);
            if let Action::Delete(depth) = item.action {
                prune(&item.path, depth);
            }
        }
        let _ = notify(&mut hook, Phase::Committed, &self.lines);
        Ok(())
    }
}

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
    pub fn prepare<'a>(&self, mut tx: Transaction<'a, H>) -> Result<Prepared<'a>> {
        tx.validate()?;
        let mut lines = Vec::new();
        for edit in tx.edits {
            hook_line(&mut lines, edit, edit.name.as_bytes());
        }
        if let Err(e) = notify(&mut tx.hook, Phase::Preparing, &lines) {
            let _ = notify(&mut tx.hook, Phase::Aborted, &lines);
            return Err(e);
        }
        let mut prepared = Prepared { updates: Vec::new(), packed: None, hook: None, lines: Vec::new() };
        let mut names = BTreeSet::new();
        let mut deletes = Vec::new();
        let head = RefName::new(b"HEAD")?;
        let head_target = self.read(head)?;
        let mut redirected = Vec::new();
        for (slot, edit) in tx.edits.iter().enumerate() {
            let mut current = edit.name.as_bytes().to_vec();
            let mut chain = Vec::new();
            let (mut lock, raw) = loop {
                if chain.len() >= 5 {
                    return Err(Error::invalid("symbolic reference depth"));
                }
                let name = RefName::new(&current)?;
                if !(name.is_root() || current.starts_with(b"refs/")) {
                    return Err(Error::invalid("invalid symbolic reference destination"));
                }
                check_path(&self.path(name, false)?, name, false)?;
                check_path(&self.path(name, true)?, name, true)?;
                if !names.insert(current.clone()) {
                    return Err(Error::invalid("duplicate reference target"));
                }
                let path = self.path(name, false)?;
                parents(&path)?;
                let lock = self.loose_timeout.take(&path)?;
                let raw = self.read(name)?;
                if edit.follow == Follow::Dereference
                    && let Some(Target::Symbolic(next)) = raw
                {
                    chain.push((current, lock.close()?));
                    current = next;
                    continue;
                }
                break (lock, raw);
            };
            let name = RefName::new(&current)?;
            if let Some(hook) = &tx.hook {
                hook.check_target(slot, &current)?;
            }
            let old = match &raw {
                Some(Target::Direct(id, _)) => Some(*id),
                Some(Target::Symbolic(_)) => self.resolve(name)?.id,
                None => None,
            };
            let valid = match edit.expected {
                Expected::Any => true,
                Expected::Missing => raw.is_none(),
                Expected::Id(id) => old == Some(id),
                Expected::Symbolic(dest) => matches!(&raw, Some(Target::Symbolic(s)) if s == dest.as_bytes()),
            };
            if !valid {
                return Err(Error::invalid("reference has unexpected old value"));
            }
            let path = self.path(name, false)?;
            let (action, new) = match edit.change {
                // Split log-only updates carry the null new OID even on verification.
                Change::Verify => (Action::Hold, Some(Id::null())),
                Change::Delete => {
                    if !name.is_root() {
                        deletes.push(current.clone());
                    }
                    (Action::Delete(prune_depth(name)), Some(Id::null()))
                }
                Change::Set(id) if matches!(raw, Some(Target::Direct(prev, _)) if prev == id) => {
                    (Action::Hold, Some(id))
                }
                Change::Set(id) => {
                    writeln!(lock, "{}", id.hex().as_str()).map_err(|e| Error::io("write reference", &path, e))?;
                    if self.sync {
                        fori_core::fsync(lock.file()).map_err(|e| Error::io("sync reference", &path, e))?;
                    }
                    (Action::Publish, Some(id))
                }
                Change::Symbolic(target) => {
                    lock.write_all(b"ref: ")
                        .and_then(|()| lock.write_all(target.as_bytes()))
                        .and_then(|()| lock.write_all(b"\n"))
                        .map_err(|e| Error::io("write symbolic reference", &path, e))?;
                    (Action::Publish, self.resolve(target)?.id)
                }
            };
            if matches!(action, Action::Publish) {
                self.check_conflicts(name, &names)?;
            }
            let record = |n: &[u8]| {
                new.map(|id| {
                    let msg = if edit.change == Change::Verify { b"".as_slice() } else { edit.message };
                    (creates(tx.logs, n), log_record(old.unwrap_or_else(Id::null), id, tx.committer, msg))
                })
            };
            if chain.is_empty() {
                hook_line(&mut prepared.lines, edit, &current);
            } else {
                hook_line(&mut redirected, edit, &current);
            }
            let via_head = chain.iter().any(|(n, _)| n == b"HEAD");
            for (n, held) in chain {
                let alias = RefName::new(&n)?;
                prepared.updates.push(Update {
                    path: self.path(alias, false)?,
                    log: self.path(alias, true)?,
                    lock: Some(held),
                    action: Action::Hold,
                    record: record(&n),
                });
            }
            prepared.updates.push(Update {
                path,
                log: self.path(name, true)?,
                lock: Some(lock.close()?),
                record: if matches!(action, Action::Publish) { record(&current) } else { None },
                action,
            });
            if !via_head && matches!(&head_target, Some(Target::Symbolic(s)) if s == &current) {
                let path = self.path(head, false)?;
                check_path(&self.path(head, true)?, head, true)?;
                let held = self.loose_timeout.take(&path)?.close()?;
                if self.read(head)? != head_target {
                    return Err(Error::invalid("HEAD changed during update"));
                }
                prepared.updates.push(Update {
                    path,
                    log: self.path(head, true)?,
                    lock: Some(held),
                    action: Action::Hold,
                    record: record(b"HEAD"),
                });
            }
        }
        prepared.lines.extend_from_slice(&redirected);
        if !deletes.is_empty() {
            prepared.packed = Some(self.stage_deletes(&deletes, &mut tx.hook)?);
        }
        prepared.hook = tx.hook;
        notify(&mut prepared.hook, Phase::Prepared, &prepared.lines)?;
        Ok(prepared)
    }

    fn check_conflicts(&self, name: RefName<'_>, names: &BTreeSet<Vec<u8>>) -> Result<()> {
        let bytes = name.as_bytes();
        let mut prefix = bytes.to_vec();
        prefix.push(b'/');
        let data = self.packed()?;
        let packed = PackedRefs::<H>::parse(&data)?;
        if packed.scan(&prefix).next().is_some() || names.iter().any(|n| n.starts_with(&prefix)) {
            return Err(Error::invalid("reference has descendants"));
        }
        for i in memchr::memchr_iter(b'/', bytes) {
            if let Some(parent) = bytes.get(..i)
                && (names.contains(parent) || packed.get(RefName::new(parent)?).is_some())
            {
                return Err(Error::invalid("reference has a conflicting ancestor"));
            }
        }
        remove_empty_tree(&self.path(name, false)?)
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
    fn stage_deletes(&self, deletes: &[Vec<u8>], hook: &mut Option<&mut dyn TransactionHook>) -> Result<PackedDelete> {
        let path = self.common.join("packed-refs");
        let lock = self.packed_timeout.take(&path)?;
        let bytes = self.packed()?;
        let packed = PackedRefs::<H>::parse(&bytes)?;
        let mut lines = Vec::new();
        let mut needed = false;
        for n in deletes {
            let name = RefName::new(n)?;
            needed |= packed.get(name).is_some();
            hook_line(
                &mut lines,
                &Edit::<H> {
                    name,
                    expected: Expected::Any,
                    change: Change::Delete,
                    follow: Follow::NoDeref,
                    message: b"",
                },
                n,
            );
        }
        let replacement = if needed {
            if let Err(err) = notify(hook, Phase::Preparing, &lines) {
                let _ = notify(hook, Phase::Aborted, &lines);
                return Err(err);
            }
            let deletes: BTreeSet<&[u8]> = deletes.iter().map(Vec::as_slice).collect();
            let mut tmp = TempFile::new(&self.common, FileMode::Normal)?;
            let mut skip = false;
            for line in bytes.split_inclusive(|b| *b == b'\n') {
                if !line.starts_with(b"^") {
                    skip = line
                        .trim_ascii_end()
                        .splitn(2, |b| *b == b' ')
                        .nth(1)
                        .is_some_and(|name| deletes.contains(name));
                }
                if !skip {
                    tmp.write_all(line).map_err(|e| Error::io("rewrite packed references", &path, e))?;
                }
            }
            if self.sync {
                fori_core::fsync(tmp.file()).map_err(|e| Error::io("sync packed references", &path, e))?;
            }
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
        Ok(PackedDelete { _lock: lock, replacement, path, lines })
    }
}
