//! A todo checkpoint records the detached tip, not a branch write. The
//! branch still has to match the original value at the end of the rebase.
use super::{Journal, update};
use crate::{Context, branch::change::in_use, effects::sequence as state, ranges};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Expected, RefName, RefStore};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Decorations<H> = BTreeMap<Id<H>, Vec<(Vec<u8>, Option<std::path::PathBuf>)>>;
pub(super) fn branches<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    ids: &[Id<H>],
    current: &[u8],
    interactive: bool,
) -> Result<Decorations<H>> {
    let selected: BTreeSet<_> = ids.iter().copied().collect();
    let mut branches = Decorations::new();
    ranges::ref_pages(store, b"refs/heads/", |page| {
        for row in page.rows() {
            if selected.contains(&row.id) && row.name != current {
                let occupied = in_use(ctx, store, row.name)?.map(|(path, _)| path);
                if interactive || occupied.is_none() {
                    branches.entry(row.id).or_default().push((row.name.to_vec(), occupied));
                }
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
/// Autosquash moves only the fold instruction. Branch checkpoints remain
/// at their original positions, after any folds that moved into the group.
pub(super) fn reorder<H: HashKind>(
    ids: &[Id<H>],
    steps: &[super::fold::Step<H>],
    mut refs: Decorations<H>,
) -> Decorations<H> {
    let mut ends = BTreeMap::new();
    let mut end = None;
    for step in steps.iter().rev() {
        let last = *end.get_or_insert(step.id);
        if step.mode == super::fold::Mode::Pick {
            ends.insert(step.id, last);
            end = None;
        }
    }
    let mut placed = Decorations::new();
    let mut current = None;
    for id in ids {
        if let Some(last) = ends.get(id) {
            current = Some(*last);
        }
        if let (Some(last), Some(names)) = (current, refs.remove(id)) {
            placed.entry(last).or_default().extend(names.into_iter().rev());
        }
    }
    for names in placed.values_mut() {
        names.reverse();
    }
    placed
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
        let mut remaining = BTreeSet::new();
        for i in journal.completed..journal.count() {
            let line = journal.line(i)?;
            let Some(key) = line.strip_prefix(b"update-ref ").or_else(|| line.strip_prefix(b"u ")) else { continue };
            remaining.insert(key);
            if updates.contains_key(key) {
                continue;
            }
            let target = store.resolve(name(key)?)?;
            if target.name != key || in_use(ctx, store, key)?.is_some() {
                return Err(Error::invalid("cannot update a checked out or symbolic branch"));
            }
            updates.insert(key.to_vec(), (target.id.unwrap_or_else(Id::null), Id::null()));
        }
        // Once a checkpoint has run its recorded value survives subsequent
        // edits. A deleted pending instruction no longer reserves the branch.
        updates.retain(|key, (_, after)| !after.is_null() || remaining.contains(key.as_slice()));
        Ok(Self(updates))
    }
    pub(super) fn edit(ctx: &Context<'_>, todo: &[u8]) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        let saved = crate::sequence::resume::read(&dir, "update-refs")?;
        if saved.is_none() && !todo.split(|&b| b == b'\n').any(|line| line.starts_with(b"update-ref ")) {
            return Ok(());
        }
        let store = crate::effects::refs::store::<H>(ctx)?;
        let (journal, _, _) =
            Journal::resume::<H>(crate::sequence::resume::read(&dir, "done")?.unwrap_or_default(), todo)?;
        let next = Self::prepare(ctx, &*store, &journal, saved.as_deref())?;
        if next.0.is_empty() { state::discard(ctx, "rebase-merge/update-refs") } else { next.save(ctx) }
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
    pub(super) fn finish(self, ctx: &Context<'_>, store: &dyn RefStore<H>, quiet: bool) -> Option<Vec<Vec<u8>>> {
        let names: Vec<_> =
            self.0.iter().filter(|(_, (_, new))| !new.is_null()).map(|(key, _)| key.as_slice()).collect();
        match crate::branch::change::in_use_rebase_batch(ctx, store, &names) {
            Ok(owners) => {
                for (name, owner) in names.iter().zip(owners) {
                    if let Some((path, _)) = owner {
                        eprintln!(
                            "error: cannot update '{}' used by worktree at '{}'",
                            String::from_utf8_lossy(name),
                            path.display()
                        );
                        return None;
                    }
                }
            }
            Err(error) => {
                eprintln!("error: cannot check branches for --update-refs: {error}");
                return None;
            }
        }
        let mut updated = Vec::new();
        let mut failed = Vec::new();
        for (key, (old, new)) in self.0 {
            if new.is_null() {
                continue;
            }
            let expect = if old.is_null() { Expected::Missing } else { Expected::Direct(old) };
            // Each ref has its own CAS. Failure must not suppress later updates.
            match update(ctx, store, &key, expect, Change::Set(new), b"rewritten during rebase") {
                Ok(()) => updated.push(key),
                Err(error) => {
                    eprintln!("error: update_ref failed for ref '{}': {error}", String::from_utf8_lossy(&key));
                    failed.push(key);
                }
            }
        }
        if failed.is_empty() {
            return Some(updated);
        }
        if !quiet {
            report(&updated, &failed);
        }
        None
    }
}

// Delay only the success listing, not the ref updates or their error checks.
pub(super) fn report(updated: &[Vec<u8>], failed: &[Vec<u8>]) {
    if updated.is_empty() && failed.is_empty() {
        return;
    }
    eprintln!("Updated the following refs with --update-refs:");
    for key in updated {
        eprintln!("\t{}", String::from_utf8_lossy(key));
    }
    if !failed.is_empty() {
        eprintln!("Failed to update the following refs with --update-refs:");
        for key in failed {
            eprintln!("\t{}", String::from_utf8_lossy(key));
        }
    }
}
