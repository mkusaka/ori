use crate::{
    Context,
    stage::{Snapshot, Store},
};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result, hash_object};
use fori_diff::{DIRECTORY, ReadTrees, TreeIter};
use fori_index::{Entry, SparseWriter, StatData};

pub(crate) fn materialized_directory<H: HashKind>(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<bool> {
    let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
    for slot in base.index.slots() {
        if let Some(path) = base.index.path(slot)?.strip_suffix(b"/")
            && cleaner.stat_cached(path)?.is_some_and(|file| file.mode & 0o170000 == DIRECTORY)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Read a full logical snapshot and whether the physical index was sparse.
/// The original disk image is retained for the normal lock-time comparison.
pub(crate) fn read_expanded<H: HashKind>(ctx: &Context<'_>) -> Result<(Snapshot<H>, bool)> {
    expand_snapshot(ctx, Snapshot::<H>::read(&ctx.repo.layout.index_file)?)
}

pub(crate) fn expand_snapshot<H: HashKind>(ctx: &Context<'_>, base: Snapshot<H>) -> Result<(Snapshot<H>, bool)> {
    expand_to(ctx, base, None)
}

pub(super) fn expand_to<H: HashKind>(
    ctx: &Context<'_>,
    mut base: Snapshot<H>,
    rules: Option<&super::Rules>,
) -> Result<(Snapshot<H>, bool)> {
    let sparse = base.index.extension(b"sdir").is_some();
    if sparse {
        let time = base.metadata.as_ref().map(StatData::from).unwrap_or_default().mtime;
        let store = ctx.objects::<H>()?;
        let mut path = Vec::new();
        // Shared tree objects can represent exponentially many logical paths.
        // Charge the expanded names, not just the compressed index bytes.
        let mut budget = 256usize * 1024 * 1024;
        let work = rules.map(|_| fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)).transpose()?;
        base.index = base.index.rewrite_sparse(time, false, rules.is_some(), |dir, writer| {
            if let (Some(rules), Some(work)) = (rules, &work)
                && !rules.descend(dir.path)
                && let Some(name) = dir.path.strip_suffix(b"/")
                && work.stat(RepoPath::new(name)?)?.is_none()
            {
                return writer.push(dir);
            }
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

pub(crate) struct SparseTree<'a, H: HashKind> {
    image: std::rc::Rc<()>,
    trees: crate::stage::PendingTrees<'a, H>,
}

impl<'a, H: HashKind> SparseTree<'a, H> {
    pub(crate) fn for_image(self, base: &Snapshot<H>) -> Result<crate::stage::PendingTrees<'a, H>> {
        if !std::rc::Rc::ptr_eq(&self.image, &base.identity()) {
            return Err(Error::invalid("foreign sparse cache tree"));
        }
        Ok(self.trees)
    }
}

pub(super) fn cache<'a, H: HashKind>(
    store: &'a fori_odb::ObjectStore<H>,
    base: &Snapshot<H>,
) -> Result<SparseTree<'a, H>> {
    base.index.sparse_writer(true)?;
    let plan = base.index.splice(&[], &Default::default())?.discard_tree();
    Ok(SparseTree { image: base.identity(), trees: crate::stage::prepare_trees(store, &plan)? })
}
