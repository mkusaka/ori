//! Read-only recursion: the manifest identifies active children, not repository locations.
use super::{Selection, foreach, mapping};
use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use fori_repo::Repository;
use std::{collections::HashMap, io::Write};

pub(crate) struct Children(HashMap<Vec<u8>, Vec<u8>>);

pub(crate) fn partial(repo: &Repository) -> bool {
    repo.layout.partial_clone.is_some()
        || repo.config.entries().any(|(_, key, _)| key.starts_with(b"remote.") && key.ends_with(b".promisor"))
}

/// Diff may need a child after its checkout has been removed or replaced
/// by a file. The retained child's index supplies the next manifest when
/// comparing deleted nested gitlinks. Never interpret a path as a gitdir.
pub(crate) fn retained<H: HashKind>(
    repo: &Repository,
    path: &[u8],
    overrides: &[std::ffi::OsString],
) -> Result<Option<Repository>> {
    let modules = mapping::directory(&repo.layout.common_dir, b"modules")?;
    if !modules.try_exists().map_err(|e| Error::io("inspect", &modules, e))? {
        return Ok(None);
    }
    let snapshot = Snapshot::<H>::read_for_diff(&repo.layout.index_file)?;
    let config = mapping::load_from(repo.layout.worktree.as_deref(), &snapshot, || {
        let opts = fori_odb::StoreOptions { alternates: repo.layout.alternates.clone(), ..Default::default() };
        fori_odb::ObjectStore::open(&repo.layout.objects_dir, &opts)
    })?;
    let mappings = mapping::by_path(&config)?;
    let Some(module) = mappings.get(path) else { return Ok(None) };
    let dir = mapping::directory(&modules, module.name)?;
    if !dir.try_exists().map_err(|e| Error::io("inspect", &dir, e))? {
        return Ok(None);
    }
    let child = Repository::discover_absorbed(&dir, overrides)?;
    if child.layout.format != H::FORMAT {
        return Err(Error::unsupported("retained submodule format"));
    }
    Ok(Some(child))
}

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

/// Optional index refresh is safe only for a real embedded gitdir or the
/// validated, path-mapped gitdir in this superproject's modules directory.
pub(crate) fn check_refresh(parent: &Repository, child: &Repository, path: &[u8]) -> Result<()> {
    let root = parent.layout.worktree.as_deref().ok_or_else(|| Error::unsupported("bare submodule refresh"))?;
    let cwd = mapping::directory(root, path)?;
    let layout = &child.layout;
    let dot = cwd.join(".git");
    if layout.worktree.as_ref() != Some(&cwd) || layout.common_dir != layout.git_dir || dot.is_symlink() {
        return Err(Error::unsupported("redirected submodule refresh"));
    }
    if layout.git_dir != dot {
        let cfg = mapping::read(root)?.unwrap_or_default();
        let entries = mapping::by_path(&cfg)?;
        let name = entries.get(path).map_or(path, |entry| entry.name);
        let modules = mapping::directory(&parent.layout.common_dir, b"modules")?;
        if layout.git_dir != mapping::directory(&modules, name)? {
            return Err(Error::unsupported("external submodule refresh"));
        }
    }
    Ok(())
}

// Embedded gitlinks can participate in a merge without .gitmodules or
// activation. A gitfile must still point into this superproject's modules.
pub(crate) fn merge_child<'a>(ctx: &Context<'_>, path: &[u8], out: &'a mut dyn Write) -> Result<Option<Context<'a>>> {
    let root = ctx.root()?;
    let cfg = mapping::read(root)?.unwrap_or_default();
    let entries = mapping::by_path(&cfg)?;
    let name = entries.get(path).map_or(path, |entry| entry.name);
    open(ctx, path, name, out)
}

/// A manifest supplies a name and policy, never a fetch destination. Only
/// a previously cloned repository's own remote configuration supplies URLs.
pub(crate) struct FetchLink {
    pub name: Vec<u8>,
    pub path: Vec<u8>,
    pub policy: Option<Vec<u8>>,
    url: Option<Vec<u8>>,
}

pub(crate) fn fetch_manifest<H: HashKind>(ctx: &Context<'_>, image: &Snapshot<H>) -> Result<fori_repo::Config> {
    mapping::load_from(ctx.repo.layout.worktree.as_deref(), image, || ctx.objects::<H>())
}

pub(crate) fn historical_manifest(bytes: &[u8]) -> Result<fori_repo::Config> {
    mapping::parse(bytes)
}

impl FetchLink {
    pub(crate) fn new(ctx: &Context<'_>, cfg: &fori_repo::Config, path: &[u8]) -> Result<Self> {
        mapping::validate(path)?;
        let modules = mapping::by_path(cfg)?;
        let module = modules.get(path);
        let name = module.map_or(path, |m| m.name);
        let key = [b"submodule.".as_slice(), name, b".fetchrecursesubmodules"].concat();
        let policy = cfg
            .entries()
            .chain(ctx.repo.config.entries())
            .filter(|(_, k, _)| *k == key)
            .map(|(_, _, v)| v.unwrap_or(b"true").to_vec())
            .next_back();
        Ok(Self {
            name: name.to_vec(),
            path: path.to_vec(),
            policy,
            url: module.and_then(|m| m.url).map(<[u8]>::to_vec),
        })
    }

    pub(crate) fn open(&self, ctx: &Context<'_>, indexed: bool) -> Result<Option<Repository>> {
        if let Some(root) = &ctx.repo.layout.worktree {
            if !indexed && !Selection::new(ctx, &[])?.active(ctx, &self.name, &self.path)? {
                return Ok(None);
            }
            if let Some(cwd) = foreach::populated(&ctx.repo, root, &self.path, &self.name)? {
                let child = Repository::discover_child(&cwd, &ctx.overrides)?;
                if child.layout.worktree.as_ref() != Some(&cwd) || child.layout.common_dir != child.layout.git_dir {
                    return Err(Error::unsupported("redirected submodule fetch"));
                }
                return Ok(Some(child));
            }
            let dot = mapping::directory(root, &self.path)?.join(".git");
            if dot.try_exists().map_err(|e| Error::io("inspect", &dot, e))? {
                return Err(Error::invalid("invalid submodule repository"));
            }
        }
        let modules = mapping::directory(&ctx.repo.layout.common_dir, b"modules")?;
        let dir = mapping::directory(&modules, &self.name)?;
        if !dir.try_exists().map_err(|e| Error::io("inspect", &dir, e))? {
            return Ok(None);
        }
        Ok(Some(Repository::discover_absorbed(&dir, &ctx.overrides)?))
    }

    pub(crate) fn remote<'a>(&self, ctx: &Context<'_>, child: &'a Repository) -> Result<&'a [u8]> {
        super::remote::name(ctx, child, self.url.as_deref())
    }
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
        open(ctx, path, name, out)
    }
}

fn open<'a>(ctx: &Context<'_>, path: &[u8], name: &[u8], out: &'a mut dyn Write) -> Result<Option<Context<'a>>> {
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
