//! A todo checkpoint records the detached tip, not a branch write. The
//! branch still has to match the original value at the end of the rebase.
use super::{Journal, check_checkout};
use crate::{
    Context,
    branch::change::{in_use_batch, in_use_rebase_batch},
    effects::{refs, sequence as state},
    prune_packed::Stamp,
    ranges,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Decorations<H> = BTreeMap<Id<H>, Vec<(Vec<u8>, Option<std::path::PathBuf>)>>;
pub(super) fn branches<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    ids: &[Id<H>],
    current: &[u8],
    interactive: bool,
    updates: &mut Updates<H>,
) -> Result<Decorations<H>> {
    let selected: BTreeSet<_> = ids.iter().copied().collect();
    let mut candidates = Vec::new();
    ranges::ref_pages(store, b"refs/heads/", |page| {
        for row in page.rows() {
            if selected.contains(&row.id) && row.name != current {
                candidates.push((row.id, row.name.to_vec()));
            }
        }
        Ok(())
    })?;
    let keys: Vec<_> = candidates.iter().map(|(_, key)| key.as_slice()).collect();
    let occupied = in_use_batch(ctx, store, &keys)?;
    let mut branches = Decorations::new();
    for ((id, key), owner) in candidates.into_iter().zip(occupied) {
        if owner.is_none() {
            // Autosquash can move the instruction, not its original expected tip.
            updates.entries.insert(key.clone(), (id, Id::null()));
        }
        if interactive || owner.is_none() {
            branches.entry(id).or_default().push((key, owner.map(|(path, _)| path)));
        }
    }
    Ok(branches)
}

pub(super) struct Updates<H: HashKind> {
    entries: BTreeMap<Vec<u8>, (Id<H>, Id<H>)>,
    stamp: Option<Stamp>,
}
const FILE: &str = "rebase-merge/update-refs";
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
    pub(super) fn new() -> Self {
        Self { entries: BTreeMap::new(), stamp: None }
    }
    pub(super) fn load(ctx: &Context<'_>) -> Result<Self> {
        let path = ctx.repo.layout.git_dir.join(FILE);
        let mut updates = Self::new();
        if let Some(stamp) = Stamp::get(&path)? {
            let (data, meta) = crate::bounded::Budget::new(64 * 1024 * 1024).regular_file(&path)?;
            if Stamp::from_metadata(&meta) != stamp || !stamp.matches(&path) {
                return Err(Error::invalid("update-refs changed during read"));
            }
            updates.stamp = Some(stamp);
            let mut lines = data.split_inclusive(|b| *b == b'\n').map(<[u8]>::trim_ascii_end);
            while let Some(key) = lines.next() {
                name(key)?;
                let mut oid = || Id::<H>::parse(lines.next().ok_or_else(|| Error::corrupt("truncated update-refs"))?);
                let (before, after) = (oid()?, oid()?);
                if updates.entries.insert(key.to_vec(), (before, after)).is_some() {
                    return Err(Error::corrupt("duplicate update-refs entry"));
                }
            }
        }
        Ok(updates)
    }
    pub(super) fn check(&self, ctx: &Context<'_>) -> Result<()> {
        if Stamp::get(&ctx.repo.layout.git_dir.join(FILE))? != self.stamp {
            return Err(Error::invalid("update-refs changed during rebase"));
        }
        Ok(())
    }
    pub(super) fn resume(
        ctx: &Context<'_>,
        journal: &Journal,
        objects: &fori_odb::ObjectStore<H>,
        labels: &super::topology::Labels<H>,
        onto: Id<H>,
    ) -> Result<Self> {
        let updates = Self::load(ctx)?;
        // Continuing a torn journal must not adopt a peer's current tip as the old value.
        let mut marked = BTreeMap::new();
        let mut pending = BTreeSet::new();
        for i in 0..journal.count() {
            let (verb, key) = super::edit::word(journal.line(i)?);
            if matches!(verb, b"update-ref" | b"u") {
                let (_, after) =
                    updates.entries.get(key).ok_or_else(|| Error::corrupt("missing update-ref reservation"))?;
                if i < journal.completed {
                    if after.is_null() {
                        return Err(Error::corrupt("incomplete update-ref checkpoint"));
                    }
                    marked.insert(key, (i, *after));
                } else {
                    pending.insert(key);
                }
            }
        }
        // An explicit edit releases deleted reservations. A lost done write does not.
        if updates.entries.iter().any(|(key, (_, after))| after.is_null() && !pending.contains(key.as_slice())) {
            return Err(Error::corrupt("missing pending update-ref command"));
        }
        if updates.entries.iter().any(|(key, (_, after))| !after.is_null() && !marked.contains_key(key.as_slice())) {
            return Err(Error::corrupt("unexpected update-ref checkpoint"));
        }
        let checkpoints: BTreeMap<_, _> = marked.into_values().collect();
        labels.check_updates(ctx, journal, onto, &checkpoints)?;
        let mut checked = BTreeSet::new();
        for tip in checkpoints.values() {
            if checked.insert(*tip) && objects.header(tip)?.0 != fori_core::ObjectKind::Commit {
                return Err(Error::invalid("update-ref checkpoint is not a commit"));
            }
        }
        Ok(updates)
    }
    pub(super) fn prepare(
        &mut self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        journal: &Journal,
        previous: &[u8],
    ) -> Result<()> {
        self.check(ctx)?;
        let mut remaining = BTreeSet::new();
        for i in journal.completed..journal.count() {
            let (verb, key) = super::edit::word(journal.line(i)?);
            if matches!(verb, b"update-ref" | b"u") {
                remaining.insert(key);
            }
        }
        // An unchanged instruction with a lost reservation is not a newly added target.
        for line in previous.split(|&b| b == b'\n') {
            let (verb, key) = super::edit::word(line.trim_ascii_end());
            if matches!(verb, b"update-ref" | b"u") && remaining.contains(key) && !self.entries.contains_key(key) {
                return Err(Error::corrupt("missing update-ref reservation"));
            }
        }
        let added: Vec<_> = remaining.iter().copied().filter(|key| !self.entries.contains_key(*key)).collect();
        let occupied = in_use_batch(ctx, store, &added)?;
        for (key, owner) in added.into_iter().zip(occupied) {
            let target = store.resolve(name(key)?)?;
            if target.name != key || owner.is_some() {
                return Err(Error::invalid("cannot update a checked out or symbolic branch"));
            }
            self.entries.insert(key.to_vec(), (target.id.unwrap_or_else(Id::null), Id::null()));
        }
        // Once a checkpoint has run its recorded value survives subsequent
        // edits. A deleted pending instruction no longer reserves the branch.
        self.entries.retain(|key, (_, after)| !after.is_null() || remaining.contains(key.as_slice()));
        Ok(())
    }
    pub(super) fn edit(mut self, ctx: &Context<'_>, previous: &[u8], todo: &[u8]) -> Result<()> {
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        if self.stamp.is_none()
            && !todo.split(|&b| b == b'\n').any(|line| matches!(super::edit::word(line).0, b"update-ref" | b"u"))
        {
            return self.check(ctx);
        }
        let store = crate::effects::refs::store::<H>(ctx)?;
        let (journal, _, _) =
            Journal::resume::<H>(crate::sequence::resume::read(&dir, "done")?.unwrap_or_default(), todo)?;
        self.prepare(ctx, &*store, &journal, previous)?;
        self.save(ctx)
    }
    pub(super) fn save(&mut self, ctx: &Context<'_>) -> Result<()> {
        if self.entries.is_empty() && self.stamp.is_none() {
            return self.check(ctx);
        }
        let mut image = Vec::new();
        for (key, (before, after)) in &self.entries {
            for part in [key.as_slice(), before.hex().as_bytes(), after.hex().as_bytes()] {
                image.extend_from_slice(part);
                image.push(b'\n');
            }
        }
        self.stamp =
            state::update_rebase_refs(ctx, (!image.is_empty()).then_some(image.as_slice()), || self.check(ctx))?;
        Ok(())
    }
    pub(super) fn mark(&mut self, ctx: &Context<'_>, key: &[u8], tip: Id<H>) -> Result<()> {
        let entry = self.entries.get_mut(key).ok_or_else(|| Error::invalid("unknown update-ref target"))?;
        entry.1 = tip;
        self.save(ctx)
    }
    fn check_tip(&self, store: &dyn RefStore<H>, key: &[u8]) -> Result<()> {
        let (_, expected) = self.entries[key];
        if !matches!(store.read(name(key)?)?, Some(fori_refs::Target::Direct(id, _)) if id == expected) {
            return Err(Error::invalid(format!(
                "{} changed after rebase updated it to {expected}; inspect the refs and do not retry",
                String::from_utf8_lossy(key)
            )));
        }
        Ok(())
    }
    // Later transactions (including label cleanup) can displace an earlier successful update.
    pub(super) fn check_published(&self, store: &dyn RefStore<H>, updated: &[Vec<u8>]) -> Result<()> {
        for key in updated {
            self.check_tip(store, key)?;
        }
        Ok(())
    }
    pub(super) fn finish(
        &self,
        ctx: &Context<'_>,
        store: &dyn RefStore<H>,
        checkout: (&[u8], Id<H>),
        quiet: bool,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let check = || {
            self.check(ctx)?;
            check_checkout(store, checkout.0, checkout.1)
        };
        check()?;
        let keys: Vec<_> =
            self.entries.iter().filter(|(_, (_, new))| !new.is_null()).map(|(key, _)| key.as_slice()).collect();
        let occupied = in_use_rebase_batch(ctx, store, &keys)?;
        let mut updated = Vec::new();
        let mut failed = Vec::new();
        for (key, owner) in keys.into_iter().zip(occupied) {
            let (old, new) = self.entries[key];
            let edit = Edit {
                name: name(key)?,
                expected: if old.is_null() { Expected::Missing } else { Expected::Direct(old) },
                change: Change::Set(new),
                follow: Follow::NoDeref,
                message: b"rewritten during rebase",
            };
            // Each transaction can run its own hooks. Never reuse the discovery snapshot under lock.
            let result = if owner.is_some() {
                Err(Error::invalid("branch is in use"))
            } else {
                refs::publish_with(ctx, store, &[edit], false, || {
                    check()?;
                    if in_use_rebase_batch(ctx, store, &[key])?.iter().any(Option::is_some) {
                        return Err(Error::invalid("branch became occupied during rebase"));
                    }
                    Ok(())
                })
            };
            let published = result.is_ok();
            match result {
                Ok(()) => updated.push(key.to_vec()),
                Err(error) => {
                    eprintln!("error: update_ref failed for ref '{}': {error}", String::from_utf8_lossy(key));
                    failed.push(key.to_vec());
                }
            }
            check().inspect_err(|_| {
                if published {
                    eprintln!(
                        "warning: {} was updated to {new} (previously {old}); do not retry",
                        String::from_utf8_lossy(key)
                    );
                }
            })?;
            if published {
                self.check_tip(store, key)?;
            }
        }
        self.check_published(store, &updated)?;
        if failed.is_empty() {
            return Ok(Some(updated));
        }
        if !quiet {
            report(&updated, &failed);
        }
        Ok(None)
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
