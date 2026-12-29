use super::{Batches, Change, LogDiff, Output, Queue, Render, queue};
use crate::{Context, merge, pretty, revision, stage};
use fori_core::{Error, HashKind, Id, Result};
use fori_diff::{ReadTrees, merge::Plan, tree_to_tree_with_limit};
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

impl LogDiff {
    pub(crate) fn remerge<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        commit: &Commit<'_, H>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let parents = commit.parents().collect::<Vec<_>>();
        let &[a, b] = parents.as_slice() else { return Err(Error::unsupported("octopus remerge")) };
        if self.opts.harder || self.opts.reverse || self.opts.break_rewrites {
            return Err(Error::unsupported("remerge with transformed sources"));
        }
        let label = |id: Id<H>| -> Result<Vec<u8>> {
            let mut raw = Vec::new();
            store.read(&id, &mut raw)?;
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
        let mut plan = merged.plan;
        let mut output = Output {
            store,
            opts: &self.opts,
            paths: &self.paths,
            batches: Batches::new(store, minimum, false, self.high),
            links: None,
            queue: Queue::default(),
            render: Render::default(),
            out,
            header: None,
            changed: false,
        };
        // Keep every synthetic object private to this comparison.
        for (id, data) in std::mem::take(&mut plan.blobs) {
            output.queue.remember(id, &data);
        }
        tree_to_tree_with_limit(
            &Trees(&plan, store),
            Some(merged.root),
            Some(commit.tree),
            self.opts.max_depth,
            |c| {
                if self.paths.matches(c.path, None)? {
                    output.queue.add(c, false);
                }
                Ok(())
            },
        )?;
        for message in std::mem::take(&mut plan.messages) {
            let Some(path) = message.paths.first() else { return Err(Error::corrupt("empty merge message")) };
            if !self.paths.matches(path, None)? || message.kind == fori_diff::merge::Kind::AutoMerging {
                continue;
            }
            let path = path.clone();
            plan.messages.push(message);
            let mut text = Vec::new();
            merge::display(&mut text, &plan, [&left, &right], false)?;
            plan.messages.clear();
            let header = output.render.conflicts.entry(path).or_default();
            header.extend_from_slice(b"remerge ");
            header.extend_from_slice(&text);
        }
        output.flush()?;
        Ok(output.changed)
    }
}

impl<H: HashKind> Output<'_, H> {
    pub(super) fn conflict_headers(&mut self) -> Result<()> {
        let paths = &self.queue.paths;
        let mut missing = self.render.conflicts.keys().map(Vec::as_slice).collect::<std::collections::BTreeSet<_>>();
        for p in &self.queue.pairs {
            missing.remove(queue::name(paths, p.from.clone().unwrap_or_else(|| p.path.clone()))?);
        }
        if self.opts.statuses.matches(b'U') && self.opts.pickaxe.is_none() && self.opts.find_object.is_none() {
            for path in missing {
                self.queue.add(Change { path, before: None, after: None, unmerged: true }, false);
            }
        }
        let paths = &self.queue.paths;
        self.queue.pairs.sort_by_key(|p| paths.get(p.from.clone().unwrap_or_else(|| p.path.clone())));
        Ok(())
    }
}
