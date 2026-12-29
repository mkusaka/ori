use super::{
    Reftable,
    decode::seek::{Cursor, Table},
};
use crate::{Next, Query, RefName, RefPage, RefStore, Scope, name::local};
use fori_core::{Error, HashKind, Result};
use std::{fs, path::Path};

struct Member {
    table: Table,
    local: Option<bool>,
}
fn pin<H: HashKind>(dir: &Path, local: Option<bool>, tables: &mut Vec<Member>) -> Result<()> {
    let start = tables.len();
    let path = dir.join("tables.list");
    super::reload(|| {
        tables.truncate(start);
        let list = fs::read(&path).map_err(|e| Error::io("read tables.list", &path, e))?;
        for line in list.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
            let name = std::str::from_utf8(line).map_err(|_| Error::corrupt("invalid table name"))?;
            if !name.ends_with(".ref") || name.contains(['/', '\\', ':', '\0']) {
                return Err(Error::corrupt("invalid table name"));
            }
            let file = dir.join(name);
            let fd = match fs::File::open(&file) {
                Ok(fd) => fd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && fs::read(&path).is_ok_and(|new| new != list) => {
                    return Ok(None);
                }
                Err(e) => return Err(Error::io("open reftable", file, e)),
            };
            tables.push(Member { table: Table::open::<H>(file, fd)?, local });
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

    fn lookup<'a>(&'a self, tables: &'a [Member]) -> impl FnMut(RefName<'_>) -> Result<Option<crate::Target<H>>> + 'a {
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
                if scratch.seek(&member.table, bare.as_bytes())? && scratch.key == bare.as_bytes() {
                    return Ok(crate::store::observed(name, scratch.target.take(), false));
                }
            }
            Ok(crate::store::observed(name, None, false))
        }
    }

    pub(super) fn display(&self, name: RefName<'_>) -> Result<crate::Resolved<H>> {
        let tables = self.pinned()?;
        let mut lookup = self.lookup(&tables);
        crate::Resolved::follow(name, lookup(name)?, lookup)
    }

    pub(super) fn batch(&self, query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        page.clear(query);
        self.batch_from(&self.pinned()?, query, page)
    }

    fn batch_from(&self, tables: &[Member], query: Query<'_>, page: &mut RefPage<H>) -> Result<Next> {
        let mut lookup = self.lookup(tables);
        let (prefix, after) = match query {
            Query::Candidates(names) => return page.candidates(names, lookup),
            Query::Prefix { prefix, after } => (prefix, after),
        };
        let start = after.map_or(prefix, |a| a.max(prefix));
        let mut active = Vec::new();
        for member in tables {
            let mut row = Cursor::<H>::default();
            if row.seek(&member.table, start)? {
                active.push((member, row));
            }
        }
        // The most recent record wins, even when it is a tombstone.
        let mut advance = Vec::with_capacity(active.len());
        while let Some((_, first)) = active.iter().min_by(|a, b| a.1.key.cmp(&b.1.key)) {
            if !first.key.starts_with(prefix) {
                break;
            }
            let key = first.key.as_slice();
            if (key.starts_with(b"refs/") || prefix.is_empty() && RefName::new(key).is_ok_and(RefName::is_root))
                && after != Some(key)
                && let Some((_, row)) =
                    active.iter().rev().find(|(m, r)| r.key == key && m.local.is_none_or(|here| here == local(key)))
                && let Some(target) = &row.target
            {
                if RefName::new(key).is_err() {
                    page.report_broken(key);
                } else if !matches!(target,crate::Target::Symbolic(s) if RefName::new(s).is_err())
                    && page.push(key, target, &mut lookup)? == Next::More
                {
                    return Ok(Next::More);
                }
            }
            advance.clear();
            advance.extend(active.iter().map(|(_, row)| row.key == key));
            for ((member, row), &consume) in active.iter_mut().zip(&advance) {
                if consume && !row.advance(&member.table)? {
                    row.key.clear();
                }
            }
            active.retain(|(_, row)| !row.key.is_empty());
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
        self.backend.batch_from(self.tables.as_deref().unwrap_or_default(), query, page)
    }

    fn read(&self, name: RefName<'_>) -> Result<Option<crate::Target<H>>> {
        self.backend.lookup(self.tables.as_deref().unwrap_or_default())(name)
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
