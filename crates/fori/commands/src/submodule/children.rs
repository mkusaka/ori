//! Read-only recursion: the manifest identifies active children, not repository locations.
use super::{Selection, foreach, mapping};
use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use fori_repo::Repository;
use std::{collections::HashMap, io::Write};

pub(crate) struct Children(HashMap<Vec<u8>, Vec<u8>>);

// Fetch publishes tracking refs before pull's integration driver can check
// the worktree. Check the same precondition before either operation starts.
pub(crate) fn require_unpopulated<H: HashKind>(ctx: &Context<'_>, reason: &'static str) -> Result<()> {
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut work = None;
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.mode != 0o160000 {
            continue;
        }
        let tree = match &work {
            Some(tree) => tree,
            None => work.insert(fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?),
        };
        let path = fori_core::RepoPath::new(entry.path)?;
        if tree.stat(path)?.is_some_and(|s| s.mode & 0o170000 == 0o040000) && !tree.vacant_after(path, |_| false)? {
            return Err(Error::unsupported(reason));
        }
    }
    Ok(())
}

impl Children {
    pub(crate) fn active<H: HashKind>(ctx: &Context<'_>, snapshot: &Snapshot<H>) -> Result<Self> {
        let config = mapping::load(ctx, snapshot)?;
        if config.entries().any(|(_, key, value)| {
            key.starts_with(b"submodule.")
                && (key.contains(&b':') || (key.ends_with(b".path") && value.is_some_and(|v| v.contains(&b':'))))
        }) {
            return Err(Error::unsupported("colon in submodule name or path"));
        }
        let selection = Selection::new(ctx, &[])?;
        let mut active = HashMap::new();
        let mut modules = mapping::by_path(&config)?.into_iter().collect::<Vec<_>>();
        modules.sort_unstable_by_key(|(path, _)| *path);
        for (path, module) in modules {
            if selection.active(ctx, module.name, path)? {
                active.insert(path.to_vec(), module.name.to_vec());
            }
        }
        Ok(Self(active))
    }

    pub(crate) fn contains(&self, path: &[u8]) -> bool {
        self.0.contains_key(path)
    }

    pub(crate) fn open<'a>(
        &self,
        ctx: &Context<'_>,
        path: &[u8],
        out: &'a mut dyn Write,
    ) -> Result<Option<Context<'a>>> {
        let Some(name) = self.0.get(path) else { return Ok(None) };
        let Some(cwd) = foreach::populated(&ctx.repo, ctx.root()?, path, name)? else { return Ok(None) };
        let repo = Repository::discover_child(&cwd, &ctx.overrides)?;
        if repo.layout.worktree.as_ref() != Some(&cwd) || repo.layout.format != ctx.repo.layout.format {
            return Err(Error::unsupported("mismatched submodule worktree or object format"));
        }
        Ok(Some(Context {
            repo,
            cwd,
            out,
            optional_locks: false,
            overrides: ctx.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        }))
    }
}
