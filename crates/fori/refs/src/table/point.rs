//! Open a manifest generation without loading its table contents.
use super::{
    Snapshot,
    decode::seek::{Cursor, Table},
};
use crate::Target;
use fori_core::{Error, HashKind, Result};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap},
    path::Path,
    sync::Arc,
};

pub(super) struct Stack<H: HashKind> {
    pub(super) meta: Snapshot<H>,
    pub(super) manifest: std::fs::Metadata,
    tables: Vec<Table>,
}

impl<H: HashKind> Stack<H> {
    pub(super) fn open(dir: &Path, cached: Option<&Arc<Self>>) -> Result<Arc<Self>> {
        let path = dir.join("tables.list");
        super::reload(|| {
            let still_listed = |stamp: &std::fs::Metadata| match path.symlink_metadata() {
                Ok(live) => Ok(crate::files::same_generation(stamp, &live)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(Error::io("inspect tables.list", &path, e)),
            };
            if let Some(previous) = cached
                && previous.meta.members.iter().all(|(path, old)| {
                    path.symlink_metadata().is_ok_and(|live| crate::files::same_generation(old, &live))
                })
            {
                #[cfg(test)]
                super::mutations::after_list_open(&path);
                // Check the manifest after its members: an unlinked member
                // still readable through a descriptor is not a live ref.
                if still_listed(&previous.manifest)? {
                    return Ok(Some(Arc::clone(previous)));
                }
            }
            let Some((list, stamp)) = super::list_generation(&path)? else { return Ok(None) };
            let mut meta = Snapshot::<H>::default();
            let mut tables = Vec::new();
            let mut previous = None;
            for name in super::list_names(&list, false)? {
                let file = dir.join(name);
                let (fd, generation) = match fori_core::open_regular(&file) {
                    Ok(opened) => opened,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if super::list_generation(&path)?.is_none_or(|(new, _)| list != new) {
                            return Ok(None);
                        }
                        return Err(Error::io("read reftable", file, e));
                    }
                    Err(e) => return Err(Error::io("read reftable", file, e)),
                };
                let mut table = Table::open::<H>(file.clone(), fd, generation.len(), None)?;
                previous = Some(table.after(previous)?);
                // Keep a few hot descriptors, with generation-checked reopens for long stacks.
                if tables.len() >= 8 {
                    table.reopen(generation.clone());
                }
                meta.members.push((file, generation));
                tables.push(table);
            }
            if !still_listed(&stamp)? {
                return Ok(None);
            }
            meta.max = previous.unwrap_or(0);
            meta.list = list;
            Ok(Some(Arc::new(Self { meta, manifest: stamp, tables })))
        })
    }

    pub(super) fn read(&self, name: &[u8]) -> Result<Option<Target<H>>> {
        let mut cursor = Cursor::<H>::default();
        for table in self.tables.iter().rev() {
            if cursor.seek(table, name, false)? {
                // A malformed remainder of the selected block cannot prove absence.
                cursor.validate_ref_tail(table)?;
                if cursor.key == name {
                    return Ok(cursor.target);
                }
            }
        }
        Ok(None)
    }

    pub(super) fn first_child(&self, prefix: &[u8], ignore: impl Fn(&[u8]) -> bool) -> Result<Option<Vec<u8>>> {
        let mut merge = Merge::<H>::new(&self.tables, prefix, false, true)?;
        while let Some(row) = merge.next()? {
            if row.target.is_some() && !ignore(&row.key) {
                return Ok(Some(row.key));
            }
        }
        Ok(None)
    }

    pub(super) fn reflog_tail_mismatch(
        &self,
        name: &[u8],
        expected: &[fori_core::Id<H>],
    ) -> Result<Option<fori_core::Id<H>>> {
        let mut prefix = name.to_vec();
        prefix.push(0);
        let mut rows = Merge::<H>::new(&self.tables, &prefix, true, false)?;
        let mut expected = expected.iter().rev().copied();
        let mut next = expected.next();
        while next.is_some()
            && let Some(row) = rows.next()?
        {
            let Some(line) = row.log else { continue };
            if crate::log::parse::<H>(&line).is_some_and(|e| e.old.is_null() && e.new.is_null()) {
                continue;
            }
            for entry in crate::Reflog::<H>::from_bytes(line).checked_entries().rev() {
                let Some(id) = next else { break };
                if entry?.new != id {
                    return Ok(Some(id));
                }
                next = expected.next();
            }
        }
        Ok(next)
    }

    pub(super) fn logs(&self, name: &[u8], first_only: bool) -> Result<BTreeSet<u64>> {
        let mut key = name.to_vec();
        key.push(0);
        let mut seen = BTreeSet::new();
        let mut live = BTreeSet::new();
        let mut cursor = Cursor::<H>::default();
        for table in self.tables.iter().rev() {
            let mut more = cursor.seek_log(table, &key, false)?;
            while more && cursor.key.starts_with(&key) {
                if seen.insert(cursor.index) && cursor.live_log {
                    live.insert(cursor.index);
                    if first_only {
                        return Ok(live);
                    }
                }
                more = cursor.advance_log(table, false)?;
            }
        }
        Ok(live)
    }
}

pub(super) struct Merged<H: HashKind> {
    pub key: Vec<u8>,
    pub index: u64,
    pub target: Option<Target<H>>,
    pub log: Option<Vec<u8>>,
}

pub(super) struct Merge<'a, H: HashKind> {
    cursors: Vec<(&'a Table, Cursor<H>)>,
    queue: BinaryHeap<(Reverse<Vec<u8>>, usize)>,
    prefix: &'a [u8],
    logs: bool,
    check: bool,
}

impl<'a, H: HashKind> Merge<'a, H> {
    pub(super) fn new(tables: &'a [Table], prefix: &'a [u8], logs: bool, check: bool) -> Result<Self> {
        let mut merge = Self { cursors: Vec::new(), queue: BinaryHeap::new(), prefix, logs, check };
        for table in tables {
            let mut row = Cursor::<H>::default();
            let found = if logs { row.seek_log(table, prefix, true)? } else { row.seek(table, prefix, false)? };
            if found && check {
                row.validate_ref_tail(table)?;
            }
            if found && row.key.starts_with(prefix) {
                if !logs {
                    row.park(table)?;
                }
                merge.queue.push((Reverse(std::mem::take(&mut row.key)), merge.cursors.len()));
                merge.cursors.push((table, row));
            }
        }
        Ok(merge)
    }

    pub(super) fn next(&mut self) -> Result<Option<Merged<H>>> {
        // Newer tables win equal keys, including tombstones.
        let Some((Reverse(key), mut i)) = self.queue.pop() else { return Ok(None) };
        let winner = &mut self.cursors[i].1;
        let result = Merged { key, index: winner.index, target: winner.target.take(), log: winner.log.take() };
        loop {
            let (table, row) = &mut self.cursors[i];
            row.key.clone_from(&result.key);
            let more = if self.logs {
                row.advance_log(table, true)?
            } else if self.check {
                row.advance_checked(table)?
            } else {
                row.advance(table)?
            };
            if more && row.key.starts_with(self.prefix) {
                if !self.logs {
                    row.park(table)?;
                }
                self.queue.push((Reverse(std::mem::take(&mut row.key)), i));
            }
            if !self.queue.peek().is_some_and(|(Reverse(key), _)| *key == result.key) {
                break;
            }
            let (_, next) = self.queue.pop().ok_or_else(|| Error::corrupt("missing reference cursor"))?;
            i = next;
        }
        Ok(Some(result))
    }
}
