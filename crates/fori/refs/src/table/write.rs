use super::{Reftable, Settings, Snapshot, encode::Delta};
use crate::{
    Change, Expected, Follow, Peel, Phase, Target, Transaction, TransactionHook,
    name::local,
    publish::creates,
    transaction::{hook_line, log_record, notify},
};
use fori_core::{Error, FileMode, HashKind, Id, Lock, Result, TempFile};
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
};

#[must_use]
pub struct TablePrepared<'a> {
    publications: Vec<Pending>,
    settings: Settings,
    auto_compact: fn(&Path, Settings) -> Result<()>,
    hook: Option<&'a mut dyn TransactionHook>,
    lines: Vec<u8>,
}
enum Pending {
    Verify(Lock),
    Write { dir: PathBuf, list: Lock, prefix: Vec<u8>, index: u64, bytes: Vec<u8> },
}
pub(super) struct Publication {
    table: TempFile,
    path: PathBuf,
    name: String,
}
impl Publication {
    pub(super) fn publish(self, mut list: Lock, prefix: &[u8], suffix: &[&str], sync: bool) -> Result<()> {
        self.table.persist_new(&self.path)?;
        crate::published();
        list.write_all(prefix)
            .and_then(|()| writeln!(list, "{}", self.name))
            .map_err(|e| Error::io("write tables.list", list.path(), e))?;
        for name in suffix {
            writeln!(list, "{name}").map_err(|e| Error::io("write tables.list", list.path(), e))?;
        }
        if sync {
            fori_core::fsync(list.file()).map_err(|e| Error::io("sync tables.list", list.path(), e))?;
        }
        list.commit()?;
        crate::published();
        Ok(())
    }
}
impl Drop for TablePrepared<'_> {
    fn drop(&mut self) {
        self.publications.clear();
        let _ = notify(&mut self.hook, Phase::Aborted, &self.lines);
    }
}
impl TablePrepared<'_> {
    pub fn abort(self) {
        drop(self);
    }
    pub fn commit(mut self) -> Result<()> {
        let mut hook = self.hook.take();
        for pending in self.publications.drain(..) {
            match pending {
                Pending::Verify(lock) => drop(lock),
                Pending::Write { dir, list, prefix, index, bytes } => {
                    let publication = stage(&dir, index, index, &bytes, self.settings.sync)?;
                    publication.publish(list, &prefix, &[], self.settings.sync)?;
                    // Maintenance is best-effort once the new stack is visible.
                    let _ = (self.auto_compact)(&dir, self.settings);
                }
            }
        }
        let _ = notify(&mut hook, Phase::Committed, &self.lines);
        Ok(())
    }
}

pub(super) fn stage(dir: &Path, min: u64, max: u64, data: &[u8], sync: bool) -> Result<Publication> {
    let mut table = TempFile::new(dir, FileMode::Normal)?;
    let salt = crc32fast::hash(table.path().as_os_str().as_encoded_bytes());
    let name = format!("0x{min:012x}-0x{max:012x}-{salt:08x}.ref");
    let path = dir.join(&name);
    table.write_all(data).map_err(|e| Error::io("write reftable", &path, e))?;
    if sync {
        fori_core::fsync(table.file()).map_err(|e| Error::io("sync reftable", &path, e))?;
    }
    Ok(Publication { table, path, name })
}

type Chain<'a, H> = (Vec<&'a [u8]>, &'a [u8], Option<Id<H>>);

struct View<'a, H: HashKind> {
    current: &'a Snapshot<H>,
    shared: &'a Snapshot<H>,
}
impl<H: HashKind> View<'_, H> {
    fn stack(&self, name: &[u8]) -> &Snapshot<H> {
        if local(name) { self.current } else { self.shared }
    }
    fn follow<'s>(&'s self, mut name: &'s [u8]) -> Result<Chain<'s, H>> {
        let mut aliases = Vec::new();
        for _ in 0..5 {
            match self.stack(name).refs.get(name).map(|(_, t)| t) {
                Some(Target::Symbolic(dest)) => {
                    aliases.push(name);
                    name = dest;
                }
                Some(Target::Direct(id, _)) => return Ok((aliases, name, Some(*id))),
                None => return Ok((aliases, name, None)),
            }
        }
        Err(Error::corrupt("too many symbolic reference levels"))
    }

    fn plan(&self, tx: &Transaction<'_, H>, index: u64) -> Result<(Delta<H>, Vec<u8>)> {
        let mut delta = Delta::default();
        let mut lines = Vec::new();
        let mut redirected = Vec::new();
        let mut names = BTreeSet::new();
        for (slot, edit) in tx.edits.iter().enumerate() {
            let original = edit.name.as_bytes();
            let (mut aliases, terminal, old) = self.follow(original)?;
            let name = if edit.follow == Follow::NoDeref {
                aliases.clear();
                original
            } else {
                terminal
            };
            if let Some(hook) = &tx.hook {
                hook.check_target(slot, name)?;
            }
            if !names.insert(name) {
                return Err(Error::invalid("duplicate reference target"));
            }
            hook_line(if aliases.is_empty() { &mut lines } else { &mut redirected }, edit, name);
            let raw = self.stack(name).refs.get(name).map(|(_, t)| t);
            let valid = match edit.expected {
                Expected::Any => true,
                Expected::Missing => raw.is_none(),
                Expected::Id(id) => Some(id) == old,
                Expected::Symbolic(dest) => matches!(raw, Some(Target::Symbolic(s)) if s == dest.as_bytes()),
            };
            if !valid {
                return Err(Error::invalid("unexpected old reference"));
            }
            let (target, new) = match edit.change {
                Change::Verify => continue,
                Change::Delete if raw.is_none() => continue,
                Change::Delete => {
                    if !matches!(raw, Some(Target::Symbolic(_)))
                        && let Some(entries) = self.stack(name).logs.get(name)
                    {
                        for i in entries.keys() {
                            delta.logs.insert((name.to_vec(), Reverse(*i)), None);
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
                    (Some(Target::Symbolic(dest.as_bytes().to_vec())), self.follow(dest.as_bytes())?.2)
                }
            };
            let unchanged =
                matches!((raw, &target), (Some(Target::Direct(a, _)), Some(Target::Direct(b, _))) if a == b);
            if !unchanged {
                delta.refs.insert(name.to_vec(), (index, target));
            }
            if let Some(id) = new {
                if matches!(self.current.refs.get(b"HEAD".as_slice()), Some((_,Target::Symbolic(s))) if s == name)
                    && !aliases.contains(&b"HEAD".as_slice())
                {
                    aliases.push(b"HEAD");
                }
                if !unchanged && (edit.change != Change::Delete || matches!(raw, Some(Target::Symbolic(_)))) {
                    aliases.push(name);
                }
                for n in aliases {
                    if creates(tx.logs, n) || self.stack(n).logs.get(n).is_some_and(|entries| !entries.is_empty()) {
                        delta.logs.insert(
                            (n.to_vec(), Reverse(index)),
                            Some(log_record(old.unwrap_or_else(Id::null), id, tx.committer, edit.message)),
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
            if self.stack(name).refs.range(prefix.clone()..).next().is_some_and(|(n, _)| n.starts_with(&prefix))
                || delta.refs.range(prefix.clone()..).next().is_some_and(|(n, _)| n.starts_with(&prefix))
            {
                return Err(Error::invalid("reference has descendants"));
            }
            for pos in memchr::memchr_iter(b'/', name) {
                if let Some(parent) = name.get(..pos)
                    && self.stack(name).refs.contains_key(parent)
                {
                    return Err(Error::invalid("conflicting reference ancestor"));
                }
            }
        }
        lines.extend_from_slice(&redirected);
        Ok((delta, lines))
    }
}

impl<H: HashKind> Reftable<H> {
    fn pending(&self, list: Lock, snapshot: &Snapshot<H>, index: u64, delta: &Delta<H>) -> Result<Pending> {
        if delta.refs.is_empty() && delta.logs.is_empty() {
            return Ok(Pending::Verify(list));
        }
        Ok(Pending::Write {
            dir: self.dir.clone(),
            list,
            prefix: snapshot.list.clone(),
            index,
            bytes: delta.encode(index, index)?,
        })
    }

    pub fn prepare<'a>(&self, mut tx: Transaction<'a, H>) -> Result<TablePrepared<'a>> {
        tx.validate()?;
        let mut input = Vec::new();
        for edit in tx.edits {
            hook_line(&mut input, edit, edit.name.as_bytes());
        }
        if let Err(e) = notify(&mut tx.hook, Phase::Preparing, &input) {
            let _ = notify(&mut tx.hook, Phase::Aborted, &input);
            return Err(e);
        }
        let shared = self.common.as_deref().unwrap_or(self);
        let list = self.settings.timeout.take(&shared.dir.join("tables.list"))?;
        let current_lock =
            self.common.as_ref().map(|_| self.settings.timeout.take(&self.dir.join("tables.list"))).transpose()?;
        let snapshot = shared.snapshot()?;
        let current = if current_lock.is_some() { self.snapshot()? } else { snapshot.clone() };
        let overflow = || Error::corrupt("update index overflow");
        let index = snapshot.max.checked_add(1).ok_or_else(overflow)?;
        let view = View { current: &current, shared: &snapshot };
        let (mut delta, lines) = view.plan(&tx, index)?;
        let mut publications = Vec::new();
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
            publications.push(self.pending(lock, &current, local_index, &private)?);
        }
        publications.push(shared.pending(list, &snapshot, index, &delta)?);
        if tx.edits.first().is_some_and(|edit| !local(edit.name.as_bytes())) {
            publications.reverse();
        }
        let mut prepared = TablePrepared {
            publications,
            settings: self.settings,
            auto_compact: super::compact::auto::<H>,
            hook: tx.hook,
            lines,
        };
        notify(&mut prepared.hook, Phase::Prepared, &prepared.lines)?;
        Ok(prepared)
    }
}
