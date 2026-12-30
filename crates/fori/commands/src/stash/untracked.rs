//! The third stash parent is a standalone tree of non-index paths. Never
//! remove paths absent from it, even if new files turn up during a hook.
use crate::{
    Context, checkout_index,
    effects::index,
    restore::Leaves,
    stage::{Snapshot, Store},
};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_index::{Edit, Entry, Image, Index};
use fori_odb::ObjectStore;
use fori_work::{
    Cleaner, FileStat, Paths,
    checkout::{Decision, Disk, Mode, PathState, Plan, Trees, Worktree, plan},
};

pub(super) struct Extras {
    paths: Paths,
    stats: Vec<Option<FileStat>>,
    nested: Vec<Vec<u8>>,
    empty_dirs: Vec<(Vec<u8>, FileStat)>,
}
impl Extras {
    pub(super) fn scan<H: HashKind>(
        ctx: &Context<'_>,
        image: &Image<H>,
        paths: Paths,
        spec: Option<&fori_repo::Pathspec>,
        directories: Paths,
    ) -> Result<Self> {
        let mut stats = Vec::with_capacity(paths.len());
        let mut nested = Vec::new();
        if !paths.is_empty() {
            let mut cleaner = Cleaner::<H>::new(&ctx.repo, image)?;
            for path in paths.iter() {
                if let Some(spec) = spec
                    && !spec.matches(path, None)?
                {
                    stats.push(None);
                    continue;
                }
                if path.ends_with(b"/") {
                    // The untracked scan stops at repository boundaries.
                    // Git counts them when deciding to stash, but never
                    // stages a gitlink or cleans files beneath that root.
                    nested.push(path.to_vec());
                    stats.push(None);
                    continue;
                }
                cleaner.preflight(path)?;
                let file = cleaner.stat(path)?.ok_or_else(|| Error::invalid("untracked path vanished"))?;
                index::mode(&file, None, index::policy(ctx)?)?;
                stats.push(Some(file));
            }
        }
        // Empty directories alone never cause a stash. They are removed by
        // the equivalent of git clean -d only after a successful push.
        let mut empty_dirs = Vec::with_capacity(directories.len());
        if !directories.is_empty() {
            let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
            for name in directories.iter() {
                let path = RepoPath::new(name)?;
                if let Some(file) = work.stat(path)?
                    && file.mode & 0o170000 == 0o040000
                    && image.cursor().get(name, 0)?.is_none()
                    && !work.is_cwd(path)?
                {
                    empty_dirs.push((name.to_vec(), file));
                }
            }
        }
        Ok(Self { paths, stats, nested, empty_dirs })
    }
    pub(super) fn is_empty(&self) -> bool {
        self.nested.is_empty() && !self.stats.iter().any(Option::is_some)
    }
    pub(super) fn selected(&self) -> impl Iterator<Item = (&[u8], &FileStat)> {
        self.paths.iter().zip(&self.stats).filter_map(|(name, stat)| Some((name, stat.as_ref()?)))
    }
    pub(super) fn tree<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        objects: &ObjectStore<H>,
        image: &Image<H>,
    ) -> Result<Id<H>> {
        let mut cleaner = Cleaner::with_blobs(&ctx.repo, image, |id, data| objects.read(id, data).map(|_| ()))?;
        let mut edits = Vec::with_capacity(self.paths.len());
        for path in &self.nested {
            eprintln!("Ignoring path {}", String::from_utf8_lossy(path));
        }
        let mut data = Vec::new();
        let policy = index::policy(ctx)?;
        let mut blobs = objects.transaction();
        for (path, file) in self.selected() {
            data.clear();
            let read = cleaner.read(path, file, &mut data)?;
            if &read.stat != file {
                return Err(Error::invalid("untracked file changed while stashing"));
            }
            let id = blobs.write(ObjectKind::Blob, &data)?;
            edits.push(Edit::Put(Entry {
                path,
                stage: 0,
                id,
                mode: index::mode(file, None, policy)?,
                stat: Default::default(),
                flags: Default::default(),
            }));
        }
        blobs.commit()?;
        let empty = Index::<H>::empty();
        Ok(crate::stage::build_trees(objects, &empty.splice(&edits, &Default::default())?)?.0)
    }
    pub(super) fn remove<H: HashKind>(&self, ctx: &Context<'_>) -> Result<()> {
        if self.is_empty() && self.empty_dirs.is_empty() {
            return Ok(());
        }
        let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
        let mut inputs = Vec::with_capacity(self.paths.len());
        for (name, expected) in self.selected() {
            inputs.push((RepoPath::new(name)?, Some(*expected)));
        }
        // Keep each saved identity attached through the depth sort. The
        // checkout executor checks the whole set before the first unlink.
        inputs
            .sort_by_cached_key(|(path, _)| std::cmp::Reverse(path.as_bytes().iter().filter(|b| **b == b'/').count()));
        let (removals, expected) = inputs.into_iter().unzip();
        let plan = Plan::<H> {
            removals,
            expected,
            prune_only: Vec::new(),
            directories: Vec::new(),
            files: Vec::new(),
            edits: Vec::new(),
        };
        work.execute(&plan, |_| Ok(Vec::new()))?;
        for (name, expected) in &self.empty_dirs {
            work.prune_empty(RepoPath::new(name)?, *expected)?;
        }
        Ok(())
    }
}

pub(super) fn restore<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>, tree: Id<H>) -> Result<bool> {
    let source = Leaves::read(&Store(objects).materialize(ctx)?, Some(tree))?;
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let mut n = 0;
    let mut paths = Vec::new();
    let mut success = true;
    let mut obstruction = None;
    while let Some((name, item)) = source.get(n)? {
        n = n.saturating_add(1);
        let path = RepoPath::new(name)?;
        match work.stat(path) {
            Ok(None) => {}
            Ok(Some(_)) => {
                eprintln!("{} already exists, no checkout", String::from_utf8_lossy(name));
                success = false;
                continue;
            }
            Err(error) => {
                // checkout-index skips existing leaves, but stops at a
                // blocked parent after writing the preceding paths.
                let Some(parent) = work.blocker(path)? else { return Err(error) };
                obstruction = Some(parent);
                break;
            }
        }
        paths.push(PathState { path, index: None, target: Some(item), disk: Disk::Missing, trees: Trees::One });
    }
    let Decision::Ready(plan) = plan(paths, Mode::Protect { overwrite_ignored: false })? else { return Ok(false) };
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let prepared = checkout_index::prepare(ctx, objects, &base, Some(tree), &plan)?;
    checkout_index::materialize(ctx, objects, prepared, &work, &plan)?;
    if let Some(parent) = obstruction {
        eprintln!("fatal: cannot create directory at '{}': File exists", String::from_utf8_lossy(parent.as_bytes()));
        return Ok(false);
    }
    Ok(success)
}
