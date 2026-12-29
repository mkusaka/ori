use crate::{
    Context,
    stage::{Snapshot, Store},
};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result, hash_object};
use fori_diff::{DIRECTORY, PublishTrees, ReadTrees, TreeIter};
use fori_index::{Entry, SparseWriter, StatData};

/// Read a full logical snapshot and whether the physical index was sparse.
/// The original disk image is retained for the normal lock-time comparison.
pub(crate) fn read_expanded<H: HashKind>(ctx: &Context<'_>) -> Result<(Snapshot<H>, bool)> {
    expand_snapshot(ctx, Snapshot::<H>::read(&ctx.repo.layout.index_file)?)
}

pub(crate) fn expand_snapshot<H: HashKind>(ctx: &Context<'_>, mut base: Snapshot<H>) -> Result<(Snapshot<H>, bool)> {
    let sparse = base.index.extension(b"sdir").is_some();
    if sparse {
        let time = base.metadata.as_ref().map(StatData::from).unwrap_or_default().mtime;
        let store = ctx.objects::<H>()?;
        let mut path = Vec::new();
        // Shared tree objects can represent exponentially many logical paths.
        // Charge the expanded names, not just the compressed index bytes.
        let mut budget = 256usize * 1024 * 1024;
        base.index = base.index.expand_sparse(time, false, |dir, writer| {
            path.clear();
            path.extend_from_slice(dir.path);
            expand(&Store(&store), writer, &mut path, dir.id, 0, &mut budget)
        })?;
    }
    Ok((base, sparse))
}

fn expand<H: HashKind>(
    store: &Store<'_, H>,
    writer: &mut SparseWriter<H>,
    path: &mut Vec<u8>,
    id: Id<H>,
    depth: u8,
    budget: &mut usize,
) -> Result<()> {
    if depth >= 100 {
        return Err(Error::unsupported("deep sparse directory"));
    }
    let mut data = Vec::new();
    store.read_tree(id, &mut data)?;
    if hash_object::<H>(ObjectKind::Tree, &data)? != id {
        return Err(Error::corrupt("sparse directory hash mismatch"));
    }
    if data.is_empty() {
        return Err(Error::unsupported("empty sparse tree"));
    }
    let prefix = path.len();
    for item in TreeIter::<H>::new(&data) {
        let item = item?;
        path.extend_from_slice(item.name);
        *budget = budget
            .checked_sub(path.len().saturating_add(128))
            .ok_or_else(|| Error::unsupported("large sparse expansion"))?;
        RepoPath::new(path)?;
        if item.item.mode == DIRECTORY {
            path.push(b'/');
            expand(store, writer, path, item.item.id, depth + 1, budget)?;
        } else {
            writer.push(Entry {
                path,
                mode: item.item.mode,
                id: item.item.id,
                flags: fori_index::Flags { skip_worktree: true, ..Default::default() },
                stage: 0,
                stat: Default::default(),
            })?;
        }
        path.truncate(prefix);
    }
    Ok(())
}

// Recompute TREE from the staged rows instead of trusting an on-disk tree
// ID to replace them. No object writes are needed for committed subtrees.
struct Existing<'a, H: HashKind>(Store<'a, H>);
impl<H: HashKind> ReadTrees<H> for Existing<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.0.read_tree(id, out)
    }
}
impl<H: HashKind> PublishTrees<H> for Existing<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        self.0.verify(ids)
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object::<H>(ObjectKind::Tree, data)?;
        match self.0.0.header(&id) {
            Ok((ObjectKind::Tree, _)) => Ok(id),
            Ok(_) => Err(Error::corrupt("sparse tree type mismatch")),
            Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                Err(Error::unsupported("sparse conversion with unstored index tree"))
            }
            Err(e) => Err(e),
        }
    }
}

pub(crate) struct SparseTree {
    image: std::rc::Rc<()>,
    payload: Vec<u8>,
}

impl SparseTree {
    pub(crate) fn for_image<H: HashKind>(self, base: &Snapshot<H>) -> Result<Vec<u8>> {
        if !std::rc::Rc::ptr_eq(&self.image, &base.identity()) {
            return Err(Error::invalid("foreign sparse cache tree"));
        }
        Ok(self.payload)
    }
}

pub(super) fn cache<H: HashKind>(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<SparseTree> {
    base.index.sparse_writer(true)?;
    let plan = base.index.splice(&[], &Default::default())?.discard_tree();
    Ok(SparseTree { image: base.identity(), payload: cache_for_splice(ctx, &plan)? })
}

pub(crate) fn cache_for_splice<H: HashKind>(ctx: &Context<'_>, plan: &fori_index::Splice<'_, H>) -> Result<Vec<u8>> {
    let store = ctx.objects::<H>()?;
    let (_, tree) = fori_diff::trees_for_splice(&Existing(Store(&store)), plan)?;
    Ok(tree)
}
