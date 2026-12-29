//! Gitlinks are merged by reachability in the child, not by looking up a
//! commit or a commit-graph position in the superproject.
use crate::{Context, ranges, revision, stage::Snapshot, submodule::children};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::merge::Submodule;
use fori_history::{History, Overrides};
use fori_odb::ObjectStore;
use fori_repo::Repository;
use std::{cell::OnceCell, collections::BTreeMap};

struct Child<H: HashKind> {
    repo: Repository,
    objects: ObjectStore<H>,
}

type Slots<H> = BTreeMap<Vec<u8>, OnceCell<Child<H>>>;

pub(super) struct Children<'a, 'out, H: HashKind> {
    ctx: &'a Context<'out>,
    links: OnceCell<Slots<H>>,
}

impl<'a, 'out, H: HashKind> Children<'a, 'out, H> {
    pub(super) fn new(ctx: &'a Context<'out>) -> Self {
        Self { ctx, links: OnceCell::new() }
    }

    pub(super) fn get(&self, path: &[u8]) -> Result<Option<&dyn Submodule<H>>> {
        Ok(self.child(path)?.map(|child| child as &dyn Submodule<H>))
    }

    fn child(&self, path: &[u8]) -> Result<Option<&Child<H>>> {
        let parent = &self.ctx.repo;
        if parent.layout.worktree.is_none() {
            return Ok(None);
        }
        if self.links.get().is_none() {
            let image = Snapshot::<H>::read_for_diff(&parent.layout.index_file)?;
            let mut links = Slots::new();
            for slot in image.index.slots() {
                let e = image.index.entry(slot)?;
                if e.mode == 0o160000 && e.stage == 0 {
                    links.insert(e.path.to_vec(), OnceCell::new());
                }
            }
            let _ = self.links.set(links);
        }
        let Some(slot) = self.links.get().and_then(|links| links.get(path)) else { return Ok(None) };
        if slot.get().is_none() {
            let mut out = std::io::sink();
            let Some(ctx) = children::merge_child(self.ctx, path, &mut out)? else { return Ok(None) };
            let admin = &ctx.repo.layout.common_dir;
            if !ranges::replacements::<H>(&ctx)?.allows_graph()
                || admin.join("shallow").try_exists().unwrap_or(true)
                || admin.join("info/grafts").try_exists().unwrap_or(true)
            {
                return Err(Error::unsupported("modified submodule ancestry"));
            }
            let objects = ctx.objects::<H>()?;
            let _ = slot.set(Child { repo: ctx.repo, objects });
        }
        Ok(slot.get())
    }

    pub(super) fn resolutions(&self, path: &[u8], ours: Id<H>, theirs: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        let child = self.child(path)?.ok_or_else(|| Error::invalid("submodule disappeared during merge"))?;
        let tips = child.tips()?;
        let mut history = History::new(&child.objects, Overrides::default());
        let mut walk = History::new(&child.objects, Overrides::default());
        let options =
            fori_history::Options { parents: fori_history::Parents { min: 2, max: None }, ..Default::default() };
        // A later merge containing an earlier resolution isn't a new choice.
        // Commit times need not follow parent order, so check both directions.
        let mut first = Vec::new();
        'merges: for id in walk.excluding(&tips, &[ours], options)? {
            let id = id?;
            if !history.is_ancestor(ours, id)? || !history.is_ancestor(theirs, id)? {
                continue;
            }
            for &previous in &first {
                if history.is_ancestor(previous, id)? {
                    continue 'merges;
                }
            }
            for i in (0..first.len()).rev() {
                if let Some(&previous) = first.get(i)
                    && history.is_ancestor(id, previous)?
                {
                    first.remove(i);
                }
            }
            first.push(id);
        }
        // Wording and indentation from Git merge-ort.c:merge_submodule.
        match first.len() {
            0 => return Err(Error::invalid("submodule merge resolution disappeared")),
            1 => out.extend_from_slice(b", but a possible merge resolution exists: "),
            _ => out.extend_from_slice(b", but multiple possible merges exist:\n"),
        }
        let minimum = revision::minimum(&child.repo.config, &child.objects)?;
        let mut buf = Vec::new();
        for id in first {
            child.objects.read(&id, &mut buf)?;
            out.extend_from_slice(b"    ");
            out.extend_from_slice(revision::abbreviated(&child.objects, id, &id.hex(), minimum)?);
            out.push(b' ');
            crate::pretty::commit_subject(fori_history::Commit::<H>::parse(&buf)?.message(), out);
            out.push(b'\n');
        }
        Ok(())
    }
}

impl<H: HashKind> Submodule<H> for Child<H> {
    fn contains(&self, id: Id<H>) -> Result<bool> {
        Ok(self.objects.contains(&id)? && self.objects.header(&id)?.0 == ObjectKind::Commit)
    }
    fn is_ancestor(&self, old: Id<H>, new: Id<H>) -> Result<bool> {
        History::new(&self.objects, Overrides::default()).is_ancestor(old, new)
    }
    fn has_common_merge(&self, ours: Id<H>, theirs: Id<H>) -> Result<bool> {
        let mut history = History::new(&self.objects, Overrides::default());
        for tip in self.tips()? {
            if history.is_ancestor(ours, tip)? && history.is_ancestor(theirs, tip)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl<H: HashKind> Child<H> {
    fn tips(&self) -> Result<Vec<Id<H>>> {
        let refs = revision::refs::<H>(&self.repo.layout)?;
        let mut tips = Vec::new();
        if let Some(head) = revision::head::<H>(&self.repo.layout)?.id {
            tips.push(head);
        }
        ranges::ref_pages(&*refs, b"refs/", |page| {
            for row in page.rows() {
                let tip = match row.peel {
                    fori_refs::Peel::Peeled(id) => id,
                    _ => row.id,
                };
                if self.contains(tip)? {
                    tips.push(tip);
                }
            }
            Ok(())
        })?;
        Ok(tips)
    }
}
