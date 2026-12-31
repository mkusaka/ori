//! Read-only recursion: the manifest identifies active children, not repository locations.
use super::{Selection, foreach, mapping};
use crate::{Context, prune_packed::Stamp, stage::Snapshot};
use fori_core::{Error, HashKind, Result};
use fori_repo::Repository;
use std::{
    collections::HashMap,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) fn identity(path: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.symlink_metadata().map_err(|e| Error::io("inspect submodule directory", path, e))?;
    if !meta.is_dir() {
        return Err(Error::invalid("expected submodule directory"));
    }
    Ok((meta.dev(), meta.ino()))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Location {
    pub(super) root: (u64, u64),
    pub(super) admin: (u64, u64),
    pub(super) gitfile: Option<Stamp>,
}

pub(super) struct Attachment<H: HashKind> {
    location: Location,
    index: Option<Stamp>,
    pub(super) head: fori_refs::Resolved<H>,
}

impl<H: HashKind> Attachment<H> {
    pub(super) fn check(&self, repo: &Repository) -> Result<()> {
        self.location.check(repo)?;
        self.location.check_index::<H>(repo, self.index)?;
        if crate::revision::head::<H>(&repo.layout)? != self.head {
            return Err(Error::invalid("submodule changed during registration"));
        }
        Ok(())
    }
}

impl Location {
    pub(super) fn capture(repo: &Repository) -> Result<Self> {
        let layout = &repo.layout;
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing submodule worktree"))?;
        let root_id = identity(root)?;
        let admin = identity(&layout.git_dir)?;
        let dot = root.join(".git");
        let gitfile = if dot == layout.git_dir { None } else { Stamp::get(&dot)? };
        if Repository::resolve_child_git_dir(root)?.as_ref() != Some(&layout.git_dir) {
            return Err(Error::invalid("submodule gitdir changed during checkout"));
        }
        Ok(Self { root: root_id, admin, gitfile })
    }

    pub(super) fn check(&self, repo: &Repository) -> Result<()> {
        if *self != Self::capture(repo)? {
            return Err(Error::invalid("submodule directory changed during update"));
        }
        Ok(())
    }

    fn check_index<H: HashKind>(&self, repo: &Repository, verified: Option<Stamp>) -> Result<Option<Stamp>> {
        let path = &repo.layout.index_file;
        if self.gitfile.is_none() && Stamp::get(path)?.is_none() {
            return Ok(None);
        }
        crate::worktree::check_result_index::<H>(path, verified)
            .map_err(|e| Error::invalid(format!("submodule index changed: {e}")))
    }

    pub(super) fn attachment<H: HashKind>(self, repo: &Repository) -> Result<Attachment<H>> {
        let index = self.check_index::<H>(repo, None)?;
        let head = crate::revision::head::<H>(&repo.layout)?;
        Ok(Attachment { location: self, index, head })
    }

    // Checkout intentionally changes HEAD and the index. A successful hook
    // can still move HEAD again or reconnect the path to a different child.
    pub(super) fn check_result<H: HashKind>(
        &self,
        repo: &Repository,
        target: fori_core::Id<H>,
        name: &[u8],
    ) -> Result<Attachment<H>> {
        self.check(repo)?;
        let result = self.attachment::<H>(repo)?;
        if result.head.name != name || result.head.id != Some(target) {
            return Err(Error::invalid("submodule HEAD changed during checkout"));
        }
        Ok(result)
    }
}

/// Discovery, not initialization or opening the retained storage of an absent child.
pub(crate) struct Child<'a> {
    pub(crate) repo: Repository,
    overrides: &'a [OsString],
}

pub(crate) enum Check {
    Worktree(&'static str),
    Populated,
    GitDir,
    Exclusive,
}

impl<'a> Child<'a> {
    pub(crate) fn open(dir: &Path, format: fori_core::Format, overrides: &'a [OsString], check: Check) -> Result<Self> {
        let repo = Repository::discover_child(dir, overrides)?;
        let layout = &repo.layout;
        if layout.worktree.as_deref() != Some(dir) || layout.format != format {
            return Err(match check {
                Check::Worktree(reason) => Error::unsupported(reason),
                Check::Populated => Error::invalid("unexpected submodule layout"),
                _ => Error::invalid("unexpected submodule repository"),
            });
        }
        if matches!(check, Check::Exclusive) && layout.common_dir != layout.git_dir
            || matches!(check, Check::Exclusive | Check::GitDir)
                && Repository::resolve_child_git_dir(dir)?.as_ref() != Some(&layout.git_dir)
        {
            return Err(Error::invalid("unexpected submodule repository"));
        }
        Ok(Self { repo, overrides })
    }

    pub(crate) fn context(self, cwd: PathBuf, out: &mut dyn Write) -> Context<'_> {
        context(self.repo, cwd, self.overrides, out)
    }
}

// The caller decides how to open the repository and whether to allow optional
// locks. Never inherit its index, pager, storage session or author override.
pub(crate) fn context<'a>(
    repo: Repository,
    cwd: PathBuf,
    overrides: &[OsString],
    out: &'a mut dyn Write,
) -> Context<'a> {
    Context {
        repo,
        cwd,
        out,
        optional_locks: false,
        overrides: overrides.to_vec(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    }
}

#[derive(Default)]
pub(crate) struct Children(HashMap<Vec<u8>, Vec<u8>>);

pub(crate) fn partial(repo: &Repository) -> bool {
    repo.layout.partial_clone.is_some()
        || repo.config.entries().any(|(_, key, _)| {
            let Some(remote) = key.strip_prefix(b"remote.") else { return false };
            !remote.starts_with(b"/") && (remote.ends_with(b".promisor") || remote.ends_with(b".partialclonefilter"))
        })
}

/// Diff may need a child after its checkout has been removed or replaced
/// by a file. The retained child's index supplies the next manifest when
/// comparing deleted nested gitlinks. Never interpret a path as a gitdir.
pub(crate) fn retained<H: HashKind>(
    repo: &Repository,
    path: &[u8],
    overrides: &[std::ffi::OsString],
) -> Result<Option<Repository>> {
    let modules = mapping::directory(&repo.layout.git_dir, b"modules")?;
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

/// One read-only pass, never retained across hooks or publication. Unlike
/// Children::active, this includes inactive and unmapped embedded checkouts.
#[derive(Default)]
pub(crate) struct WorktreeNames {
    manifest: Option<(PathBuf, Option<Stamp>)>,
    names: HashMap<Vec<u8>, Vec<u8>>,
}

impl WorktreeNames {
    fn name<'a>(&'a mut self, root: &Path, path: &'a [u8]) -> Result<&'a [u8]> {
        if let Some((file, _)) = &self.manifest {
            if file.parent() != Some(root) {
                return Err(Error::invalid("submodule discovery changed worktrees"));
            }
        } else {
            let file = root.join(".gitmodules");
            let stamp = Stamp::get(&file)?;
            let cfg = mapping::read(root)?.unwrap_or_default();
            self.names = mapping::by_path(&cfg)?.into_iter().map(|(p, m)| (p.to_vec(), m.name.to_vec())).collect();
            self.manifest = Some((file, stamp));
        }
        self.check()?;
        Ok(self.names.get(path).map_or(path, Vec::as_slice))
    }

    fn check(&self) -> Result<()> {
        if let Some((file, stamp)) = &self.manifest
            && Stamp::get(file)? != *stamp
        {
            return Err(Error::invalid("submodule manifest changed during discovery"));
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<()> {
        self.check()
    }

    pub(crate) fn merge_child<'a>(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        out: &'a mut dyn Write,
    ) -> Result<Option<Context<'a>>> {
        open(ctx, path, self.name(ctx.root()?, path)?, out)
    }

    /// Optional index refresh is safe only for a real embedded gitdir or the
    /// validated, path-mapped gitdir in this superproject's modules directory.
    pub(crate) fn check_refresh(&mut self, parent: &Repository, child: &Repository, path: &[u8]) -> Result<()> {
        let root = parent.layout.worktree.as_deref().ok_or_else(|| Error::unsupported("bare submodule refresh"))?;
        let cwd = mapping::directory(root, path)?;
        let layout = &child.layout;
        let dot = cwd.join(".git");
        if layout.worktree.as_ref() != Some(&cwd) || layout.common_dir != layout.git_dir || dot.is_symlink() {
            return Err(Error::unsupported("redirected submodule refresh"));
        }
        if layout.git_dir != dot {
            let name = self.name(root, path)?;
            let modules = mapping::directory(&parent.layout.git_dir, b"modules")?;
            if layout.git_dir != mapping::directory(&modules, name)? {
                return Err(Error::unsupported("external submodule refresh"));
            }
        }
        Ok(())
    }
}

pub(crate) fn check_refresh(parent: &Repository, child: &Repository, path: &[u8]) -> Result<()> {
    WorktreeNames::default().check_refresh(parent, child, path)
}

// Embedded gitlinks can participate in a merge without .gitmodules or
// activation. A gitfile must still point into this superproject's modules.
pub(crate) fn merge_child<'a>(ctx: &Context<'_>, path: &[u8], out: &'a mut dyn Write) -> Result<Option<Context<'a>>> {
    WorktreeNames::default().merge_child(ctx, path, out)
}

#[test]
fn worktree_names_are_scoped_to_one_manifest() -> Result<()> {
    let dir = crate::effects::claim::Claimed::create(&std::env::temp_dir())?;
    let root = dir.path();
    let publish = |bytes: &[u8]| match mapping::contents(root)? {
        None => crate::effects::bootstrap::write_new(&root.join(".gitmodules"), bytes),
        Some((old, mode)) => crate::effects::submodule::Manifest::prepare(root, &old, mode, bytes)?.publish(),
    };
    let mut absent = WorktreeNames::default();
    assert_eq!(absent.name(root, b"embedded")?, b"embedded");
    publish(b"[submodule \"one\"]\npath = a\n[submodule \"two\"]\npath = b\n")?;
    assert!(absent.name(root, b"a").is_err());
    let mut pass = WorktreeNames::default();
    assert_eq!(pass.name(root, b"a")?, b"one");
    assert_eq!(pass.name(root, b"b")?, b"two");
    assert_eq!(pass.name(root, b"unmapped")?, b"unmapped");
    publish(b"[submodule \"two\"]\npath = a\n[submodule \"one\"]\npath = b\n")?;
    assert!(pass.name(root, b"b").is_err());
    assert!(pass.finish().is_err());
    assert_eq!(WorktreeNames::default().name(root, b"b")?, b"one");
    publish(b"[submodule \"one\"]\npath = a\n[submodule \"two\"]\npath = a\n")?;
    assert!(WorktreeNames::default().name(root, b"a").is_err());
    Ok(())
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
        let modules = mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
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

pub(crate) use super::absorb::Plan as Absorb;

pub(crate) fn removal(ctx: &Context<'_>, path: &[u8], module: Option<&[u8]>) -> Result<Repository> {
    use std::os::unix::ffi::OsStrExt;
    let root = ctx.root()?;
    let dir = super::mapping::directory(root, path)?;
    let actual =
        Repository::resolve_child_git_dir(&dir)?.ok_or_else(|| Error::unsupported("rm unverified submodule"))?;
    let modules = super::mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
    let name = match module {
        Some(name) => name,
        None => actual
            .strip_prefix(&modules)
            .map_err(|_| Error::unsupported("rm unmapped embedded repository"))?
            .as_os_str()
            .as_bytes(),
    };
    super::foreach::populated(&ctx.repo, root, path, name)?
        .ok_or_else(|| Error::unsupported("rm missing repository"))?;
    Ok(Child::open(&dir, ctx.repo.layout.format, &ctx.overrides, Check::Exclusive)?.repo)
}

pub(crate) fn absorb(ctx: &Context<'_>, path: &[u8]) -> Result<Absorb> {
    use std::os::unix::ffi::OsStrExt;
    if ctx.repo.layout.prefix.is_empty() && !path.iter().any(|b| b"*?[:".contains(b)) {
        return super::absorb::check(ctx, &[std::ffi::OsStr::from_bytes(path).to_owned()])?
            .ok_or_else(|| Error::invalid("submodule no longer tracked"));
    }
    Err(Error::unsupported("non-literal submodule absorption"))
}

pub(crate) fn tree_manifest<H: HashKind>(
    store: &fori_odb::ObjectStore<H>,
    tree: fori_core::Id<H>,
) -> Result<fori_repo::Config> {
    use fori_core::ObjectKind;
    let mut buf = Vec::new();
    if store.read(&tree, &mut buf)? != ObjectKind::Tree {
        return Err(Error::corrupt("invalid commit tree"));
    }
    for entry in fori_diff::TreeIter::<H>::new(&buf) {
        let entry = entry?;
        if entry.name != b".gitmodules" {
            continue;
        }
        let mut bytes = Vec::new();
        if entry.item.mode & 0o170000 != 0o100000 || store.read(&entry.item.id, &mut bytes)? != ObjectKind::Blob {
            return Err(Error::corrupt("invalid .gitmodules"));
        }
        return historical_manifest(&bytes);
    }
    Ok(fori_repo::Config::default())
}

impl Children {
    pub(crate) fn incoming<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        store: &fori_odb::ObjectStore<H>,
        tree: fori_core::Id<H>,
    ) -> Result<()> {
        let config = tree_manifest(store, tree)?;
        let selection = Selection::new(ctx, &[])?;
        let mut entries = mapping::by_path(&config)?.into_iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(path, _)| *path);
        for (path, module) in entries {
            if selection.active(ctx, module.name, path)? {
                if self.0.get(path).is_some_and(|old| old != module.name) {
                    return Err(Error::unsupported("submodule name replacement"));
                }
                self.0.insert(path.to_vec(), module.name.to_vec());
            }
        }
        Ok(())
    }

    pub(crate) fn reconnect(&self, ctx: &Context<'_>, path: &[u8]) -> Result<Repository> {
        let name = self.0.get(path).ok_or_else(|| Error::invalid("unknown submodule"))?;
        let modules = mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
        let dir = mapping::directory(&modules, name)?;
        if dir.ancestors().take_while(|p| *p != modules).skip(1).any(|p| p.join("HEAD").exists()) {
            return Err(Error::invalid(format!("'{}' is inside git dir of another submodule", dir.display())));
        }
        let repo = Repository::discover_absorbed(&dir, &ctx.overrides)?;
        if repo.layout.format != ctx.repo.layout.format {
            return Err(Error::unsupported("submodule object format"));
        }
        Ok(repo)
    }

    pub(crate) fn active<H: HashKind>(ctx: &Context<'_>, snapshot: &Snapshot<H>) -> Result<Self> {
        let config = mapping::load(ctx, snapshot)?;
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

    // A historical path is a display name, never a directory to open. Resolve
    // it through the module name back to an active, validated checkout.
    pub(crate) fn historical_paths<H: HashKind>(
        &self,
        store: &fori_odb::ObjectStore<H>,
        tree: fori_core::Id<H>,
    ) -> Result<HashMap<Vec<u8>, &[u8]>> {
        let config = tree_manifest(store, tree)?;
        let mut active = self.0.iter().collect::<Vec<_>>();
        active.sort_unstable_by_key(|(path, _)| *path);
        let current: HashMap<_, _> =
            active.into_iter().map(|(path, name)| (name.as_slice(), path.as_slice())).collect();
        let mut paths = HashMap::new();
        let mut entries = mapping::by_path(&config)?.into_iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(path, _)| *path);
        for (path, module) in entries {
            if let Some(&active) = current.get(module.name) {
                paths.insert(path.to_vec(), active);
            }
        }
        Ok(paths)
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
    let check = Check::Worktree("mismatched submodule worktree or object format");
    let child = Child::open(&cwd, ctx.repo.layout.format, &ctx.overrides, check)?;
    Ok(Some(child.context(cwd, out)))
}
