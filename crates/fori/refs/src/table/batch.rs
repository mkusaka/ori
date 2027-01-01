use super::{
    Reftable,
    decode::seek::{Cursor, Pins, Table},
};
use crate::{Next, Query, RefName, RefPage, RefStore, Scope, name::local};
use fori_core::{Error, HashKind, Result};
use std::{cmp::Reverse, collections::BinaryHeap, path::Path};

struct Member {
    table: Table,
    local: Option<bool>,
}
fn pin<H: HashKind>(dir: &Path, local: Option<bool>, tables: &mut Vec<Member>) -> Result<()> {
    let start = tables.len();
    let path = dir.join("tables.list");
    super::reload(|| {
        tables.truncate(start);
        let Some((list, _)) = super::list_generation(&path)? else { return Ok(None) };
        let mut pins = Pins::default();
        let mut previous = None;
        for (index, name) in super::list_names(&list, false)?.enumerate() {
            let file = dir.join(name);
            let (fd, stamp) = match fori_core::open_regular(&file) {
                Ok(opened) => opened,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if super::list_generation(&path)?.is_none_or(|(new, _)| new != list) {
                        return Ok(None);
                    }
                    return Err(Error::io("open reftable", file, e));
                }
                Err(e) => return Err(Error::io("open reftable", file, e)),
            };
            // Keep the older, usually larger tables on disk. Bound descriptors per stack.
            let overflow = (index >= 8).then_some(&mut pins);
            let table = Table::open::<H>(file, fd, stamp.len(), overflow)?;
            previous = Some(table.after(previous)?);
            tables.push(Member { table, local });
        }
        Ok(Some(()))
    })
}

impl<H: HashKind> Reftable<H> {
    fn pinned(&self) -> Result<Vec<Member>> {
        let mut tables = Vec::new();
        if let Some(shared) = &self.common {
            pin::<H>(&shared.dir, Some(false), &mut tables)?;
            pin::<H>(&self.dir, Some(true), &mut tables)?;
        } else {
            pin::<H>(&self.dir, None, &mut tables)?;
        }
        Ok(tables)
    }

    fn lookup<'a>(
        &'a self,
        tables: &'a [Member],
        display_exact: bool,
    ) -> impl FnMut(RefName<'_>) -> Result<Option<crate::Target<H>>> + 'a {
        let mut scratch = Cursor::<H>::default();
        move |name: RefName<'_>| {
            let (scope, bare) = name.split_scope();
            if name.is_pseudo() || matches!(scope, Scope::Linked(_)) {
                return self.read(name);
            }
            for member in tables.iter().rev() {
                if member.local.is_some_and(|here| here != (scope == Scope::Current)) {
                    continue;
                }
                if scratch.seek(&member.table, bare.as_bytes(), display_exact)? && scratch.key == bare.as_bytes() {
                    return Ok(crate::store::observed(name, scratch.target.take(), false));
                }
            }
            Ok(crate::store::observed(name, None, false))
        }
    }

    pub(super) fn display(&self, name: RefName<'_>) -> Result<crate::Resolved<H>> {
        let tables = self.pinned()?;
        let mut lookup = self.lookup(&tables, true);
        crate::Resolved::follow(name, lookup(name)?, lookup)
    }

    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        page.clear(query);
        self.batch_from(&self.pinned()?, query, page, |_| Ok(()))
    }

    pub(super) fn listing(&self, prefix: &[u8], consume: &mut dyn FnMut(&mut RefPage<H>) -> Result<()>) -> Result<()> {
        self.list_from(&self.pinned()?, prefix, consume)
    }

    fn list_from(
        &self,
        tables: &[Member],
        prefix: &[u8],
        consume: &mut dyn FnMut(&mut RefPage<H>) -> Result<()>,
    ) -> Result<()> {
        let query = Query::Prefix { prefix, after: None };
        RefPage::listing(prefix, consume, |page, flush| self.batch_from(tables, query, page, flush))
    }

    fn batch_from(
        &self,
        tables: &[Member],
        query: Query<'_>,
        page: &mut RefPage<H>,
        mut flush: impl FnMut(&mut RefPage<H>) -> Result<()>,
    ) -> Result<Next> {
        let mut lookup = self.lookup(tables, false);
        let (prefix, after) = match query {
            Query::Candidates(names) => return page.candidates(names, lookup),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        // Many aliases in a page can point to one branch. Only memoize pinned raw hops;
        // pseudo refs and other linked stacks are read outside this view.
        let mut hops = std::collections::HashMap::<Vec<u8>, Option<crate::Target<H>>>::new();
        let mut resolve = |name: RefName<'_>| {
            if name.is_pseudo() || matches!(name.split_scope().0, Scope::Linked(_)) {
                return lookup(name);
            }
            if let Some(target) = hops.get(name.as_bytes()) {
                return Ok(crate::store::observed(name, target.clone(), false));
            }
            let target = lookup(name)?;
            if hops.len() < 512 {
                hops.insert(name.as_bytes().to_vec(), target.clone());
            }
            Ok(target)
        };
        let start = after.map_or(prefix, |a| a.max(prefix));
        let mut rows = Vec::with_capacity(tables.len());
        let mut active = BinaryHeap::with_capacity(tables.len());
        for member in tables {
            let mut row = Cursor::<H>::default();
            if row.seek(&member.table, start, false)? && row.key.starts_with(prefix) {
                row.park(&member.table)?;
                active.push((Reverse(std::mem::take(&mut row.key)), rows.len()));
                rows.push((member, row));
            }
        }
        // Smallest key first, newest table first on ties. A tombstone wins too.
        let mut advance = Vec::new();
        while let Some(first) = active.pop() {
            let (Reverse(key), _) = &first;
            let key = key.as_slice();
            while active.peek().is_some_and(|next| next.0 == first.0)
                && let Some(next) = active.pop()
            {
                advance.push(next);
            }
            if (key.starts_with(b"refs/") || prefix.is_empty() && RefName::new(key).is_ok_and(RefName::is_root))
                && after != Some(key)
                && let Some((_, row)) = std::iter::once(&first)
                    .chain(&advance)
                    .filter_map(|(_, i)| rows.get(*i))
                    .find(|(m, _)| m.local.is_none_or(|here| here == local(key)))
                && let Some(target) = &row.target
            {
                if page.full() {
                    flush(page)?;
                }
                if RefName::new(key).is_err() {
                    page.report_broken(key);
                } else if !matches!(target,crate::Target::Symbolic(s) if RefName::new(s).is_err())
                    && page.push(key, target, &mut resolve)? == Next::More
                {
                    return Ok(Next::More);
                }
            }
            for (Reverse(key), index) in std::iter::once(first).chain(advance.drain(..)) {
                let (member, row) = rows.get_mut(index).ok_or_else(|| Error::corrupt("invalid reftable cursor"))?;
                row.key = key;
                if row.advance(&member.table)? && row.key.starts_with(prefix) {
                    row.park(&member.table)?;
                    active.push((Reverse(std::mem::take(&mut row.key)), index));
                } else {
                    *row = Cursor::default();
                }
            }
        }
        Ok(Next::Done)
    }

    /// A failed stack open yields no names for listing, never a partial
    /// stack (which could resurrect a deleted ref). Keep that policy out
    /// of normal reads, verification, and all transaction preparation.
    pub fn for_display(self) -> Result<impl RefStore<H>> {
        let tables = match self.pinned() {
            Ok(tables) => Some(tables),
            Err(e) if e.is_not_found() || matches!(e.reason(), fori_core::Reason::Corrupt(_)) => None,
            Err(e) => return Err(e),
        };
        Ok(Display { backend: self, tables })
    }
}

struct Display<H: HashKind> {
    backend: Reftable<H>,
    tables: Option<Vec<Member>>,
}

impl<H: HashKind> RefStore<H> for Display<H> {
    fn read_batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        page.clear(query);
        self.backend.batch_from(self.tables.as_deref().unwrap_or_default(), query, page, |_| Ok(()))
    }

    fn display_pages(&self, prefix: &[u8], consume: &mut dyn FnMut(&mut RefPage<H>) -> Result<()>) -> Result<()> {
        self.backend.list_from(self.tables.as_deref().unwrap_or_default(), prefix, consume)
    }

    fn read(&self, name: RefName<'_>) -> Result<Option<crate::Target<H>>> {
        self.backend.lookup(self.tables.as_deref().unwrap_or_default(), true)(name)
    }

    fn reflog(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        if self.tables.is_none() {
            return Ok(crate::Reflog::from_bytes(Vec::new()));
        }
        match self.backend.reflog(name) {
            Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_)) => Ok(crate::Reflog::from_bytes(Vec::new())),
            result => result,
        }
    }

    fn reflog_for_edit(&self, name: RefName<'_>) -> Result<crate::Reflog<H>> {
        self.backend.reflog_for_edit(name)
    }

    fn reflog_names(&self) -> Result<Vec<Vec<u8>>> {
        if self.tables.is_none() {
            return Ok(Vec::new());
        }
        self.backend.reflog_names()
    }

    fn reflog_exists(&self, name: RefName<'_>) -> Result<bool> {
        if self.tables.is_none() {
            return Ok(false);
        }
        match self.backend.reflog_exists(name) {
            Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_)) => Ok(false),
            result => result,
        }
    }

    fn prepare<'a>(&self, _: crate::Transaction<'a, H>) -> Result<crate::PreparedUpdate<'a>> {
        Err(Error::invalid("cannot publish through a display view"))
    }
    fn prune_log(&self, _: RefName<'_>, _: crate::LogCut<H>, _: bool) -> Result<()> {
        Err(Error::invalid("cannot prune through a display view"))
    }
    fn prune_log_update(&self, name: RefName<'_>, cut: crate::LogCut<H>, rewrite: bool) -> Result<()> {
        self.prune_log(name, cut, rewrite)
    }
}
