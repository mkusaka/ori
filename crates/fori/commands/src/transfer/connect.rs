//! Check fetched closures against refs captured before any objects arrive.
use crate::{Context, ranges};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_history::{Commit, History, Overrides, Peel, peel};
use fori_odb::{ObjectStore, Reader};
use fori_refs::{RefName, RefStore};
use std::collections::{BTreeSet, HashSet};

pub(super) struct Snapshot<H: HashKind> {
    pub(super) ref_tips: Vec<Id<H>>,
    commits: Vec<Id<H>>,
    trees: Vec<Id<H>>,
    other: HashSet<(Id<H>, ObjectKind)>,
}

impl<H: HashKind> Snapshot<H> {
    pub(super) fn capture(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        refs: &dyn RefStore<H>,
        local: bool,
    ) -> Result<Self> {
        let mut ids = Vec::new();
        let mut ref_tips = Vec::new();
        let mut visited = HashSet::new();
        if local {
            let mut excluded = ranges::groups::Exclusions::default();
            excluded.push(ctx, b"--exclude-hidden=fetch")?;
            let mut add = |name: &[u8], id, ordinary_ref| {
                if !excluded.excludes(name) && visited.insert(id) {
                    ids.push(id);
                    if ordinary_ref {
                        ref_tips.push(id);
                    }
                }
                Ok(())
            };
            refs.display_pages(b"refs/", &mut |page| {
                for row in page.rows() {
                    add(row.name, row.id, true)?;
                }
                Ok(())
            })?;
            if !excluded.excludes(b"HEAD")
                && let Some(id) = refs.resolve(RefName::new(b"HEAD")?)?.id
            {
                add(b"HEAD", id, false)?;
            }
            ranges::other_heads(ctx, refs, |name, id| add(name, id, false))?;
        }
        let local_count = ids.len();
        crate::rev_list::alternate_refs(ctx, store, &mut ids)?;
        let mut view = Self { ref_tips, commits: Vec::new(), trees: Vec::new(), other: HashSet::new() };
        let mut reader = store.reader();
        let mut data = Vec::new();
        for (i, id) in ids.into_iter().enumerate() {
            if i >= local_count && !visited.insert(id) {
                continue;
            }
            let kind = reader.stored_header(&id)?.0;
            let (target, kind) = if kind == ObjectKind::Tag {
                view.other.insert((id, kind));
                match peel(store, id, Peel::Tags, &mut data) {
                    Ok(target) => target,
                    // An excluded tag can dangle; its missing target is not evidence.
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
                    Err(e) => return Err(e),
                }
            } else {
                (id, kind)
            };
            match kind {
                ObjectKind::Commit => view.commits.push(target),
                ObjectKind::Tree => view.trees.push(target),
                _ => {
                    view.other.insert((target, kind));
                }
            }
        }
        Ok(view)
    }

    pub(super) fn verify(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        cut: &BTreeSet<Id<H>>,
        tips: &[Id<H>],
        deferred: Option<HashSet<(Id<H>, ObjectKind)>>,
    ) -> Result<()> {
        let _region = fori_core::trace::region("fetch", "ref_connectivity");
        let mut reader = store.reader();
        let mut data = Vec::new();
        let mut positives = Vec::new();
        for &id in tips {
            let (target, kind) = peel(store, id, Peel::Tags, &mut data)?;
            if kind == ObjectKind::Commit {
                positives.push(target);
            }
        }
        let mut overrides = Overrides::default();
        for &id in cut {
            overrides.shallow(id);
        }
        let mut trees = self.trees.clone();
        let mut seen = self.other.clone();
        if let ([base], [tip]) = (self.commits.as_slice(), positives.as_slice())
            && tips == positives
            && cut.is_empty()
            && deferred.as_ref().is_some_and(|links| links.contains(&(*base, ObjectKind::Commit)))
            && let Some(tree) = direct_boundary(&mut reader, *tip, *base, &mut data)
        {
            // An exact local-ref parent already proves the commit boundary.
            // Its tree and every incoming/deferred link still go through the same checks.
            seen.insert((*base, ObjectKind::Commit));
            trees.push(tree);
            fori_core::trace::number("fetch", "direct_ref_boundary", 1);
        } else if !self.commits.is_empty() && !positives.is_empty() {
            let graph = ranges::commit_graph(ctx, &overrides)?;
            let (_, edges) = History::with_graph(store, overrides, graph).transfer_range(&positives, &self.commits)?;
            for edge in edges {
                seen.insert((edge.id, ObjectKind::Commit));
                trees.extend(edge.tree);
            }
        }
        let boundary_trees = mark_trees(&mut reader, trees, &mut seen)?;
        let limit = usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
            .map_err(|_| Error::invalid("invalid maximum tree depth"))?;
        let mut pending = Vec::new();
        for &id in tips {
            pending.push((id, reader.stored_header(&id)?.0, 0usize));
        }
        let mut counts = [0usize; 4];
        while let Some((id, kind, depth)) = pending.pop() {
            if !seen.insert((id, kind)) {
                continue;
            }
            if kind == ObjectKind::Tree && depth > limit {
                return Err(Error::invalid("exceeded maximum allowed tree depth"));
            }
            let actual = if kind == ObjectKind::Blob {
                counts[2] += 1;
                reader.stored_header(&id)?.0
            } else {
                counts[match kind {
                    ObjectKind::Commit => 0,
                    ObjectKind::Tree => 1,
                    _ => 3,
                }] += 1;
                reader.stored_body(&id, &mut data)?
            };
            if actual != kind {
                return Err(Error::corrupt(format!("unexpected object type for {id}")));
            }
            if kind != ObjectKind::Blob {
                let depth = if kind == ObjectKind::Tree { depth.saturating_add(1) } else { 0 };
                crate::fsck::links(kind, &data, cut.contains(&id), |child, kind| pending.push((child, kind, depth)))?;
            }
        }
        // Keep the one-hop checks even for unrelated entries in the receipt.
        for (id, kind) in deferred.into_iter().flatten() {
            if !seen.contains(&(id, kind)) && reader.stored_header(&id)?.0 != kind {
                return Err(Error::corrupt(format!("unexpected object type for {id}")));
            }
        }
        fori_core::trace::number("fetch", "boundary_trees_loaded", boundary_trees);
        for (key, count) in ["walk_commits", "walk_trees", "walk_blobs", "walk_tags"].into_iter().zip(counts) {
            fori_core::trace::number("fetch", key, count);
        }
        Ok(())
    }
}

// Use only verified stored commits: tags, merges, other refs, graph hints
// and shallow cuts cannot establish this one-edge proof.
fn direct_boundary<H: HashKind>(
    reader: &mut Reader<'_, H>,
    tip: Id<H>,
    base: Id<H>,
    data: &mut Vec<u8>,
) -> Option<Id<H>> {
    if tip == base || reader.stored_body(&tip, data).ok()? != ObjectKind::Commit {
        return None;
    }
    if !Commit::<H>::parse(data).ok()?.parents().eq([base])
        || reader.stored_body(&base, data).ok()? != ObjectKind::Commit
    {
        return None;
    }
    Some(Commit::<H>::parse(data).ok()?.tree)
}

/// A missing excluded tree still marks its own ID, but proves nothing about its children.
pub(super) fn mark_trees<H: HashKind>(
    reader: &mut Reader<'_, H>,
    mut trees: Vec<Id<H>>,
    seen: &mut HashSet<(Id<H>, ObjectKind)>,
) -> Result<usize> {
    let mut data = Vec::new();
    let mut loaded = 0;
    while let Some(id) = trees.pop() {
        if !seen.insert((id, ObjectKind::Tree)) {
            continue;
        }
        match reader.stored_body(&id, &mut data) {
            Ok(ObjectKind::Tree) => (),
            Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
            Err(e) => return Err(e),
            Ok(_) => return Err(Error::corrupt("wrong type for excluded tree")),
        }
        loaded += 1;
        crate::fsck::links(ObjectKind::Tree, &data, false, |child, kind| match kind {
            ObjectKind::Tree => trees.push(child),
            ObjectKind::Blob => {
                seen.insert((child, kind));
            }
            _ => (),
        })?;
    }
    Ok(loaded)
}
