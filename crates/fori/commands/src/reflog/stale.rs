//! Stale-fix trusts current reference history, not unreachable reflog tips.
use crate::{Context, fsck, ranges};
use fori_core::{HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use fori_refs::{LogCut, RefName, RefStore};
use std::collections::HashSet;

pub(super) struct Check<H: HashKind> {
    store: ObjectStore<H>,
    trusted: HashSet<Id<H>>,
    bytes: Vec<u8>,
}

impl<H: HashKind> Check<H> {
    pub(super) fn new(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<Self> {
        let mut check = Self { store: ctx.objects()?, trusted: HashSet::new(), bytes: Vec::new() };
        let mut roots = Vec::new();
        ranges::ref_pages(refs, b"refs/", |page| {
            roots.extend(page.rows().map(|row| row.id));
            Ok(())
        })?;
        roots.extend(refs.resolve(RefName::new(b"HEAD")?)?.id);
        check.walk(roots, true)?;
        Ok(check)
    }

    // Only cache a candidate's closure after verifying the whole walk. A
    // shared missing subtree must invalidate every log tip that depends on it.
    fn walk(&mut self, mut todo: Vec<Id<H>>, marking: bool) -> Result<bool> {
        let mut seen = HashSet::new();
        while let Some(id) = todo.pop() {
            if self.trusted.contains(&id) || !seen.insert(id) {
                continue;
            }
            let kind = match self.store.header(&id) {
                Ok((kind, _)) => kind,
                Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                    if marking {
                        continue;
                    }
                    return Ok(false);
                }
                Err(e) => return Err(e),
            };
            if kind != ObjectKind::Blob {
                let kind = self.store.read(&id, &mut self.bytes)?;
                fsck::links(kind, &self.bytes, false, |child, _| todo.push(child))?;
            }
        }
        self.trusted.extend(seen);
        Ok(true)
    }

    fn complete(&mut self, id: Id<H>) -> Result<bool> {
        match fori_history::peel(&self.store, id, fori_history::Peel::Tags, &mut self.bytes) {
            Ok((tip, ObjectKind::Commit)) => self.walk(vec![tip], false),
            Ok(_) => Ok(false),
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub(super) fn cut(&mut self, refs: &dyn RefStore<H>, name: RefName<'_>, expiry: LogCut<H>) -> Result<LogCut<H>> {
        let mut broken = HashSet::new();
        let mut checked = HashSet::new();
        for entry in refs.reflog(name)?.checked_entries() {
            let entry = entry?;
            for id in [entry.old, entry.new] {
                if !id.is_null() && checked.insert(id) && !self.complete(id)? {
                    broken.insert(id);
                }
            }
        }
        Ok(LogCut::Stale { expiry: Box::new(expiry), broken })
    }
}
