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
        Ok(slot.get().map(|child| child as &dyn Submodule<H>))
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
        let refs = revision::refs::<H>(&self.repo.layout)?;
        let mut history = History::new(&self.objects, Overrides::default());
        let mut found = false;
        ranges::ref_pages(&*refs, b"refs/", |page| {
            for row in page.rows() {
                if found {
                    break;
                }
                let tip = match row.peel {
                    fori_refs::Peel::Peeled(id) => id,
                    _ => row.id,
                };
                found = self.contains(tip)? && history.is_ancestor(ours, tip)? && history.is_ancestor(theirs, tip)?;
            }
            Ok(())
        })?;
        Ok(found)
    }
}
