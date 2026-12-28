use super::{Reftable, Snapshot, encode::Delta};
use crate::{
    Change, Expected, Follow, Peel, Phase, Target, Transaction, TransactionHook,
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
    publication: Option<Pending>,
    auto_compact: fn(&Path) -> Result<()>,
    hook: Option<&'a mut dyn TransactionHook>,
    lines: Vec<u8>,
}
enum Pending {
    Verify(Lock),
    Write(Publication),
}
pub(super) struct Publication {
    table: TempFile,
    path: PathBuf,
    pub(super) list: Lock,
}
impl Publication {
    pub(super) fn publish(self) -> Result<()> {
        self.table.file().sync_all().map_err(|e| Error::io("sync reftable", &self.path, e))?;
        self.table.persist_new(&self.path)?;
        self.list.file().sync_all().map_err(|e| Error::io("sync tables.list", self.list.path(), e))?;
        self.list.commit()
    }
}
impl Drop for TablePrepared<'_> {
    fn drop(&mut self) {
        self.publication = None;
        let _ = notify(&mut self.hook, Phase::Aborted, &self.lines);
    }
}
impl TablePrepared<'_> {
    pub fn abort(self) {
        drop(self);
    }
    pub fn commit(mut self) -> Result<()> {
        let mut hook = self.hook.take();
        match self.publication.take() {
            Some(Pending::Verify(lock)) => drop(lock),
            Some(Pending::Write(publication)) => {
                let dir = publication.path.parent().map(Path::to_owned);
                publication.publish()?;
                // Maintenance is best-effort once the new stack is visible.
                if let Some(dir) = dir {
                    let _ = (self.auto_compact)(&dir);
                }
            }
            None => return Err(Error::invalid("missing reftable transaction")),
        }
        let _ = notify(&mut hook, Phase::Committed, &self.lines);
        Ok(())
    }
}

pub(super) fn stage(dir: &Path, mut list: Lock, prefix: &[u8], min: u64, max: u64, data: &[u8]) -> Result<Publication> {
    let mut table = TempFile::new(dir, FileMode::Normal)?;
    let salt = crc32fast::hash(table.path().as_os_str().as_encoded_bytes());
    let name = format!("0x{min:012x}-0x{max:012x}-{salt:08x}.ref");
    let path = dir.join(&name);
    table.write_all(data).map_err(|e| Error::io("write reftable", &path, e))?;
    list.write_all(prefix)
        .and_then(|()| writeln!(list, "{name}"))
        .map_err(|e| Error::io("write tables.list", dir, e))?;
    Ok(Publication { table, path, list })
}

type Chain<'a, H> = (Vec<&'a [u8]>, &'a [u8], Option<Id<H>>);

impl<H: HashKind> Snapshot<H> {
    fn follow<'s>(&'s self, mut name: &'s [u8]) -> Result<Chain<'s, H>> {
        let mut aliases = Vec::new();
        for _ in 0..5 {
            match self.refs.get(name).map(|(_, t)| t) {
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
        for edit in tx.edits {
            let original = edit.name.as_bytes();
            let (mut aliases, terminal, old) = self.follow(original)?;
            let name = if edit.follow == Follow::NoDeref {
                aliases.clear();
                original
            } else {
                terminal
            };
            if !names.insert(name) {
                return Err(Error::invalid("duplicate reference target"));
            }
            hook_line(if aliases.is_empty() { &mut lines } else { &mut redirected }, edit, name);
            let raw = self.refs.get(name).map(|(_, t)| t);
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
                Change::Delete => {
                    if let Some(entries) = self.logs.get(name) {
                        for i in entries.keys() {
                            delta.logs.insert((name.to_vec(), Reverse(*i)), None);
                        }
                    }
                    (None, None)
                }
                Change::Set(id) => (Some(Target::Direct(id, Peel::Unknown)), Some(id)),
                Change::Symbolic(dest) => {
                    (Some(Target::Symbolic(dest.as_bytes().to_vec())), self.follow(dest.as_bytes())?.2)
                }
            };
            delta.refs.insert(name.to_vec(), (index, target));
            if let Some(id) = new {
                if matches!(self.refs.get(b"HEAD".as_slice()), Some((_,Target::Symbolic(s))) if s == name)
                    && !aliases.contains(&b"HEAD".as_slice())
                {
                    aliases.push(b"HEAD");
                }
                aliases.push(name);
                for n in aliases {
                    if creates(tx.logs, n) || self.logs.get(n).is_some_and(|entries| !entries.is_empty()) {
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
            if self.refs.range(prefix.clone()..).next().is_some_and(|(n, _)| n.starts_with(&prefix))
                || delta.refs.range(prefix.clone()..).next().is_some_and(|(n, _)| n.starts_with(&prefix))
            {
                return Err(Error::invalid("reference has descendants"));
            }
            for pos in memchr::memchr_iter(b'/', name) {
                if let Some(parent) = name.get(..pos)
                    && self.refs.contains_key(parent)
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
        let list = Lock::take(&self.dir.join("tables.list"), FileMode::Normal)?;
        let snapshot = self.snapshot()?;
        let index = snapshot.max.checked_add(1).ok_or_else(|| Error::corrupt("update index overflow"))?;
        let (delta, lines) = snapshot.plan(&tx, index)?;
        let publication = if delta.refs.is_empty() && delta.logs.is_empty() {
            Some(Pending::Verify(list))
        } else {
            Some(Pending::Write(stage(&self.dir, list, &snapshot.list, index, index, &delta.encode(index, index)?)?))
        };
        let mut prepared = TablePrepared { publication, auto_compact: super::compact::auto::<H>, hook: tx.hook, lines };
        notify(&mut prepared.hook, Phase::Prepared, &prepared.lines)?;
        Ok(prepared)
    }
}
