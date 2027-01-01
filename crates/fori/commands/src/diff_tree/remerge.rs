use super::{Change, LogDiff, Output, queue};
use crate::{Context, merge, pretty, revision, stage};
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::{
    ReadTrees,
    merge::{Merged, Plan},
};
use fori_history::Commit;
use fori_odb::ObjectStore;

struct Trees<'a, H: HashKind>(&'a Plan<H>, &'a ObjectStore<H>);

impl<H: HashKind> ReadTrees<H> for Trees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if let Some(data) = self.0.trees.get(&id) {
            out.clear();
            out.extend_from_slice(data);
            Ok(())
        } else {
            stage::Store(self.1).read_tree(id, out)
        }
    }
}

pub(super) struct Reconstruction<H: HashKind> {
    merged: Merged<H>,
    left: Vec<u8>,
    right: Vec<u8>,
}

impl LogDiff {
    pub(crate) fn remerge<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        commit: &Commit<'_, H>,
        overrides: Option<&fori_history::Overrides<H>>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        self.remerge_from(ctx, store, minimum, (commit.tree, commit.parents()), overrides, out)
    }

    pub(crate) fn remerge_follow<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        source: (Id<H>, impl Iterator<Item = Id<H>>),
        overrides: Option<&fori_history::Overrides<H>>,
        (path, out): (&[u8], &mut Vec<u8>),
    ) -> Result<bool> {
        use std::os::unix::ffi::OsStrExt;
        let path = fori_repo::Pathspec::parse_with(
            b"",
            &[std::ffi::OsStr::from_bytes(path).into()],
            fori_repo::PathspecDefaults { literal: Some(true), ..Default::default() },
        )?;
        let saved = std::mem::replace(&mut self.paths, path);
        let result = self.remerge_from(ctx, store, minimum, source, overrides, out);
        self.paths = saved;
        result
    }

    pub(super) fn remerge_from<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        (tree, mut parents): (Id<H>, impl Iterator<Item = Id<H>>),
        overrides: Option<&fori_history::Overrides<H>>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let (Some(a), Some(b), None) = (parents.next(), parents.next(), parents.next()) else {
            return Err(Error::unsupported("octopus remerge"));
        };
        let plan = self.reconstruct(ctx, store, [a, b], overrides)?;
        let mut output = self.output(store, minimum, out);
        output.queue_remerge((&ctx.repo, &ctx.overrides), plan, tree)?;
        output.flush()?;
        Ok(output.render.selected)
    }

    pub(super) fn reconstruct<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        [a, b]: [Id<H>; 2],
        overrides: Option<&fori_history::Overrides<H>>,
    ) -> Result<Reconstruction<H>> {
        if (self.opts.harder || self.opts.break_rewrites || self.opts.reverse)
            && self.opts.drivers.as_ref().is_some_and(|d| d.has_program())
        {
            return Err(Error::unsupported("remerge with transformed sources"));
        }
        // Conflict markers use the repository abbreviation, not the patch's --abbrev.
        let minimum = revision::minimum(&ctx.repo.config, store)?;
        let label = |id: Id<H>| -> Result<Vec<u8>> {
            let mut raw = Vec::new();
            // Markers show the logical abbreviation but the replacement subject.
            let source = overrides.map_or(Ok(id), |map| map.resolve(id))?;
            store.read(&source, &mut raw)?;
            let mut name = revision::abbreviated(store, id, &id.hex(), minimum)?.to_vec();
            name.extend_from_slice(b" (");
            pretty::commit_subject(Commit::<H>::parse(&raw)?.message(), &mut name);
            name.push(b')');
            Ok(name)
        };
        let (left, right) = (label(a)?, label(b)?);
        let mut settings = merge::settings(&ctx.repo.config)?;
        settings.labels = [b"", &left, &right];
        let (merged, _) = merge::integrate(ctx, store, merge::Input::Heads([a, b], true), &settings)?;
        Ok(Reconstruction { merged, left, right })
    }
}

impl<H: HashKind> Output<'_, '_, H> {
    pub(super) fn queue_remerge(
        &mut self,
        (repo, config): super::WorktreeAttrs<'_>,
        Reconstruction { merged, left, right }: Reconstruction<H>,
        tree: Id<H>,
    ) -> Result<()> {
        let snapshot;
        let store = self.store;
        let mut attributes = if self.paths.needs_attributes() {
            if self.paths.has_object_mode() {
                return Err(Error::unsupported("remerge diff attributes with object modes"));
            }
            snapshot = crate::ls_files::snapshot::<H>(repo)?;
            Some(crate::check_attr::PathAttributes::new(repo, config, &snapshot.index, |id, buf| {
                store.read(id, buf).map(drop)
            })?)
        } else {
            None
        };
        let mut plan = merged.plan;
        // Even when quick mode skips the tree walk, conflict notifications can select a heading.
        if self.begin_comparison() {
            let trees = Trees(&plan, self.store);
            let opts = self.opts;
            let emit = |c: Change<'_, H>| {
                if !self.accept_tree_pair() {
                    return Ok(());
                }
                let resolved = attributes
                    .as_mut()
                    .map(|attrs| super::AttrWalk::TwoTrees.resolve(attrs, self.paths, c.path))
                    .transpose()?
                    .flatten();
                if !self.matches_entry(&c, resolved.as_ref())? {
                    return Ok(());
                }
                if c.before == c.after {
                    if let Some(item) = c.before {
                        self.queue.copy_source(c.path, item);
                    }
                } else {
                    self.queue.add(c, opts.reverse);
                }
                Ok(())
            };
            if opts.recursive {
                opts.walk(&trees, Some(merged.root), Some(tree), emit)?;
                let source = if opts.reverse { tree } else { merged.root };
                self.queue.unchanged(
                    &trees,
                    Some(source),
                    |path| {
                        let resolved = attributes
                            .as_mut()
                            .map(|attrs| super::AttrWalk::TwoTrees.resolve(attrs, self.paths, path))
                            .transpose()?
                            .flatten();
                        self.paths.matches(path, resolved.as_ref())
                    },
                    opts,
                )?;
            } else {
                super::top_level(&trees, Some(merged.root), Some(tree), opts.top_sources(), emit)?;
            }
            // Empty selections can bypass queue cleanup in flush.
            if !self.queue.pairs.is_empty() {
                for (id, data) in std::mem::take(&mut plan.blobs) {
                    self.queue.remember(id, &data);
                }
            }
        }
        for message in std::mem::take(&mut plan.messages) {
            let Some(path) = message.paths.first() else { return Err(Error::corrupt("empty merge message")) };
            let resolved = attributes
                .as_mut()
                .map(|attrs| super::AttrWalk::TwoTrees.resolve(attrs, self.paths, path))
                .transpose()?
                .flatten();
            if !self.paths.matches(path, resolved.as_ref())? || message.kind == fori_diff::merge::Kind::AutoMerging {
                continue;
            }
            let path = path.clone();
            plan.messages.push(message);
            let mut text = Vec::new();
            merge::display(&mut text, &plan, [&left, &right], false)?;
            plan.messages.clear();
            let header = self.render.conflicts.entry(path).or_default();
            header.extend_from_slice(b"remerge ");
            header.extend_from_slice(&text);
        }
        // Git sorts the patch by source path after emitting ordered records.
        // A pathspec without matching conflict messages needs no such pass.
        self.render.remerge_order =
            self.opts.patch && (self.paths.patterns().next().is_none() || !self.render.conflicts.is_empty());
        Ok(())
    }

    pub(super) fn conflict_headers(&mut self) -> Result<()> {
        let paths = &self.queue.paths;
        let mut missing = self.render.conflicts.keys().map(Vec::as_slice).collect::<std::collections::BTreeSet<_>>();
        for p in &self.queue.pairs {
            missing.remove(queue::name(paths, p.from.clone().unwrap_or_else(|| p.path.clone()))?);
        }
        if self.opts.statuses.matches(b'U') && self.opts.pickaxe.is_none() && self.opts.find_objects.is_empty() {
            for path in missing {
                self.queue.add(Change { path, before: None, after: None, unmerged: true }, false);
            }
        }
        Ok(())
    }
}
