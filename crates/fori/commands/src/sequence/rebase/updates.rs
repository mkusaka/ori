//! A todo checkpoint records the detached tip, not a branch write. The
//! branch still has to match the original value at the end of the rebase.
use super::{Journal, update};
use crate::{Context, branch::change::in_use, effects::sequence as state, ranges};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Expected, RefName, RefStore};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Decorations<H> = BTreeMap<Id<H>, Vec<Vec<u8>>>;
pub(super) fn branches<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    ids: &[Id<H>],
) -> Result<Decorations<H>> {
    let selected: BTreeSet<_> = ids.iter().copied().collect();
    let mut branches = Decorations::new();
    ranges::ref_pages(store, b"refs/heads/", |page| {
        for row in page.rows() {
            if selected.contains(&row.id) && in_use(ctx, store, row.name)?.is_none() {
                branches.entry(row.id).or_default().push(row.name.to_vec());
            }
        }
        Ok(())
    })?;
    Ok(branches)
}

pub(super) struct Updates<H: HashKind>(BTreeMap<Vec<u8>, (Id<H>, Id<H>)>);
fn name(raw: &[u8]) -> Result<RefName<'_>> {
    if !raw.starts_with(b"refs/heads/") {
        return Err(Error::invalid("expected a local branch for update-ref"));
    }
    RefName::new(raw)
}
impl<H: HashKind> Updates<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        journal: &Journal,
        saved: Option<&[u8]>,
    ) -> Result<Self> {
        let mut updates = BTreeMap::new();
        if let Some(data) = saved {
            let mut lines = data.split_inclusive(|b| *b == b'\n').map(<[u8]>::trim_ascii_end);
            while let Some(key) = lines.next() {
                name(key)?;
                let mut oid = || Id::<H>::parse(lines.next().ok_or_else(|| Error::corrupt("truncated update-refs"))?);
                let (before, after) = (oid()?, oid()?);
                if updates.insert(key.to_vec(), (before, after)).is_some() {
                    return Err(Error::corrupt("duplicate update-refs entry"));
                }
            }
        }
        for i in 0..journal.count() {
            let line = journal.line(i)?;
            let Some(key) = line.strip_prefix(b"update-ref ").or_else(|| line.strip_prefix(b"u ")) else { continue };
            if updates.contains_key(key) {
                continue;
            }
            let target = store.resolve(name(key)?)?;
            if target.name != key || in_use(ctx, store, key)?.is_some() {
                return Err(Error::invalid("cannot update a checked out or symbolic branch"));
            }
            updates.insert(key.to_vec(), (target.id.unwrap_or_else(Id::null), Id::null()));
        }
        Ok(Self(updates))
    }
    pub(super) fn save(&self, ctx: &Context<'_>) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut image = Vec::new();
        for (key, (before, after)) in &self.0 {
            for part in [key.as_slice(), before.hex().as_bytes(), after.hex().as_bytes()] {
                image.extend_from_slice(part);
                image.push(b'\n');
            }
        }
        state::state(ctx, "rebase-merge/update-refs", &image)
    }
    pub(super) fn mark(&mut self, ctx: &Context<'_>, key: &[u8], tip: Id<H>) -> Result<()> {
        let entry = self.0.get_mut(key).ok_or_else(|| Error::invalid("unknown update-ref target"))?;
        entry.1 = tip;
        self.save(ctx)
    }
    pub(super) fn finish(self, ctx: &Context<'_>, store: &dyn RefStore<H>, quiet: bool) -> Result<()> {
        let mut any = false;
        for (key, (old, new)) in self.0 {
            if new.is_null() {
                continue;
            }
            let expect = if old.is_null() { Expected::Missing } else { Expected::Id(old) };
            update(ctx, store, &key, expect, Change::Set(new), b"rewritten during rebase")?;
            if !quiet {
                if !any {
                    eprintln!("Updated the following refs with --update-refs:");
                }
                eprintln!("\t{}", String::from_utf8_lossy(&key));
            }
            any = true;
        }
        Ok(())
    }
}
