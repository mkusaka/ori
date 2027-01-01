//! Local, explicitly permitted clone targets. Inspect every destination and
//! source tree (including grandchildren) before the first registration.
use super::{mapping, url};
use crate::effects::{bootstrap, claim, gitlink};
use crate::prune_packed::Stamp;
use crate::{Context, ExitStatus, Standalone, clone, rev_parse, revision, stage, switch, transfer};
use fori_core::{Error, HashKind, Id, ObjectKind, RepoPath, Result};
use fori_repo::{Config, Repository};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

mod publish;
mod reconnect;
pub(crate) use reconnect::Checkout;

enum Source<H: HashKind> {
    Clone(Vec<u8>),
    Staged { staging: claim::Claimed, checkout: Box<Checkout<H>>, local: bool },
    Retained(reconnect::Retained<H>),
}

pub(super) struct Fresh<H: HashKind> {
    path: Vec<u8>,
    name: Vec<u8>,
    storage: Vec<u8>,
    source: Source<H>,
    dir: PathBuf,
    admin: PathBuf,
    target: Id<H>,
    recommended: bool,
    pools: Option<Arc<Pools>>,
    nested: Vec<Self>,
    config: Config,
}

// Recursive update passes the original argv to each child, not the outer clone's resolved paths.
struct Pools {
    references: clone::modules::References,
    stores: Vec<(PathBuf, (u64, u64))>,
}

impl Pools {
    fn anchor(root: &Path, path: &Path) -> PathBuf {
        if path.is_absolute() || path.as_os_str().is_empty() {
            return path.to_owned();
        }
        // The planned checkout may not exist yet. Only cancel leading parents against
        // its validated directory chain; preserve symlinks followed by .. in the operand.
        let mut base = root;
        let mut parts = path.components();
        while let Some(first) = parts.clone().next() {
            match first {
                Component::CurDir => (),
                Component::ParentDir => base = base.parent().unwrap_or(base),
                _ => break,
            }
            parts.next();
        }
        base.join(parts.as_path())
    }

    fn store(path: &Path) -> Result<(PathBuf, (u64, u64))> {
        let git = Repository::resolve_git_dir(path, &path.join(".git"))?.unwrap_or_else(|| path.to_owned());
        let admin = git.canonicalize().map_err(|e| Error::io("resolve", &git, e))?;
        let objects = admin.join("objects");
        let identity = super::children::identity(&objects)?;
        Ok((objects, identity))
    }

    fn check(&self) -> Result<()> {
        for (path, expected) in self.references.paths.iter().zip(&self.stores) {
            if Self::store(path)? != *expected {
                return Err(Error::invalid("submodule reference changed during recursive update"));
            }
        }
        Ok(())
    }
}

// A staged clone or a sibling checkout can run hooks. Watch a constant
// number of inputs rather than rescan the whole index for each child.
pub(super) struct Parent {
    files: Vec<(PathBuf, Option<Stamp>)>,
    branch: Option<Vec<u8>>,
}

impl Parent {
    pub(super) fn update(ctx: &Context<'_>) -> Result<Self> {
        let mut inputs = Self::capture(ctx)?;
        // Reftable leaves the HEAD stub unchanged across branch switches.
        if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
            inputs.branch = Some(url::branch(&ctx.repo.layout)?);
        }
        inputs.watch_pointer(ctx)?;
        Ok(inputs)
    }

    pub(super) fn watch_pointer(&mut self, ctx: &Context<'_>) -> Result<()> {
        let pointer = ctx.root()?.join(".git");
        if pointer != ctx.repo.layout.git_dir {
            self.watch(pointer)?;
        }
        Ok(())
    }

    pub(super) fn capture(ctx: &Context<'_>) -> Result<Self> {
        let mut inputs = Self::configuration(&ctx.repo.layout)?;
        inputs.watch(ctx.repo.layout.index_file.clone())?;
        inputs.watch(ctx.root()?.join(".gitmodules"))?;
        Ok(inputs)
    }

    pub(super) fn configuration(layout: &fori_repo::Layout) -> Result<Self> {
        let mut inputs = Self::configs(layout)?;
        inputs.watch(layout.git_dir.join("HEAD"))?;
        Ok(inputs)
    }

    pub(super) fn configs(layout: &fori_repo::Layout) -> Result<Self> {
        let mut inputs = Self { files: Vec::new(), branch: None };
        inputs.watch(layout.common_dir.join("config"))?;
        inputs.watch(layout.git_dir.join("config.worktree"))?;
        Ok(inputs)
    }

    pub(super) fn watch(&mut self, path: PathBuf) -> Result<()> {
        let stamp = Stamp::get(&path)?;
        self.files.push((path, stamp));
        Ok(())
    }

    // Init writes the common config. Do not adopt a new index or manifest with it.
    pub(super) fn registered(&mut self, ctx: &Context<'_>) -> Result<()> {
        let config = ctx.repo.layout.common_dir.join("config");
        for (path, stamp) in &mut self.files {
            if *path == config {
                *stamp = Stamp::get(path)?;
            }
        }
        self.check(&ctx.repo)
    }

    pub(super) fn check(&self, repo: &Repository) -> Result<()> {
        self.check_layout(&repo.layout)
    }

    fn check_files(&self) -> Result<()> {
        for (path, stamp) in &self.files {
            if Stamp::get(path)? != *stamp {
                return Err(Error::invalid("superproject changed during submodule update"));
            }
        }
        Ok(())
    }

    pub(super) fn check_layout(&self, layout: &fori_repo::Layout) -> Result<()> {
        self.check_files()?;
        if let Some(branch) = &self.branch
            && url::branch(layout)? != *branch
        {
            return Err(Error::invalid("superproject branch changed during submodule update"));
        }
        let root = layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing superproject root"))?;
        if Repository::resolve_child_git_dir(root)?.as_ref() != Some(&layout.git_dir) {
            return Err(Error::invalid("superproject gitdir changed during submodule update"));
        }
        Ok(())
    }
}

pub(super) fn settings(config: &Config) -> impl Iterator<Item = (&[u8], Option<&[u8]>)> {
    config.entries().filter(|(_, k, _)| *k != b"core.worktree").map(|(_, k, v)| (k, v))
}

fn local_path(config: &Config, cwd: &Path, source: &[u8]) -> Result<PathBuf> {
    use fori_net::endpoint::Endpoint;
    // Inspect the endpoint that clone will use, but retain the original URL in config.
    let actual = transfer::config::fetch_url(config, None, Some(source))?;
    if actual != source && !source.windows(3).any(|w| w == b"://") {
        let candidate = cwd.join(OsStr::from_bytes(source));
        if !source.split(|&b| b == b'/').next().is_some_and(|part| part.contains(&b':'))
            || candidate.try_exists().map_err(|e| Error::io("inspect", &candidate, e))?
        {
            return Err(Error::unsupported("ambiguous rewritten submodule source"));
        }
    }
    if !source.iter().chain(&actual).any(u8::is_ascii_control)
        && transfer::allowed(config, "file", false)?
        && let Ok(Endpoint::Local(path) | Endpoint::File(path)) = Endpoint::parse(&actual)
        && path.is_absolute()
        && (actual.starts_with(b"/") || actual == source && source.starts_with(b"file:///"))
    {
        return Ok(path);
    }
    Err(Error::unsupported("submodule requires explicitly allowed local transport"))
}

fn local_source(src: &Path, overrides: &[OsString]) -> Result<Repository> {
    // Discovery alone could return an enclosing repository. Require an
    // exact match, either the child's pointer or the named bare directory.
    let dot = Repository::resolve_child_git_dir(src)?;
    let git: &Path = match &dot {
        Some(path) => path,
        None if src.symlink_metadata().is_ok_and(|m| m.is_dir())
            && Repository::resolve_git_dir(src, src)?.as_deref() == Some(src) =>
        {
            src
        }
        None => return Err(Error::unsupported("submodule clone source")),
    };
    // A literal worktree/.git URL names the same repository as its parent.
    if dot.is_none()
        && src.file_name() == Some(OsStr::new(".git"))
        && let Some(root) = src.parent()
    {
        let repo = Repository::discover_child(root, overrides)?;
        if repo.layout.git_dir == src && repo.layout.worktree.as_deref() == Some(root) {
            return Ok(repo);
        }
    }
    let repo = if dot.is_some() {
        Repository::discover_child(src, overrides)?
    } else {
        Repository::discover_with(
            src,
            &fori_repo::DiscoverOptions { git_dir: Some(git), overrides, ..Default::default() },
        )?
    };
    if (dot.is_none() && repo.layout.worktree.is_some())
        || (repo.layout.git_dir != git
            && repo.layout.git_dir != git.canonicalize().map_err(|e| Error::io("resolve submodule source", git, e))?)
    {
        return Err(Error::unsupported("submodule source layout"));
    }
    Ok(repo)
}

fn destination(root: &Path, common: &Path, path: &[u8], storage: &[u8]) -> Result<(PathBuf, PathBuf)> {
    let (dir, admin) = locations(root, common, path, storage)?;
    if admin.exists() {
        return Err(Error::unsupported("existing submodule repository for clone"));
    }
    Ok((dir, admin))
}

fn locations(root: &Path, common: &Path, path: &[u8], storage: &[u8]) -> Result<(PathBuf, PathBuf)> {
    let dir = mapping::directory(root, path)?;
    if dir.exists() && fs::read_dir(&dir).map_err(|e| Error::io("inspect", &dir, e))?.next().is_some() {
        return Err(Error::unsupported("nonempty submodule destination"));
    }
    let modules = mapping::directory(common, b"modules")?;
    let admin = mapping::directory(&modules, storage)?;
    for part in admin.ancestors().skip(1).take_while(|p| *p != modules) {
        if part.join("HEAD").symlink_metadata().is_ok() {
            return Err(Error::invalid("overlapping submodule repositories"));
        }
    }
    Ok((dir, admin))
}

// Workers borrow only immutable discovery inputs, never the parent's output.
#[derive(Clone, Copy)]
struct Inputs<'a> {
    adding: bool,
    recommendations: Option<&'a Config>,
    shallow: Option<std::num::NonZeroU32>,
    cwd: &'a Path,
    overrides: &'a [OsString],
}

pub(super) struct Request<'a, H: HashKind> {
    pub(super) path: &'a [u8],
    pub(super) name: &'a [u8],
    pub(super) storage: Vec<u8>,
    pub(super) source: &'a [u8],
    pub(super) target: Id<H>,
}

impl<H: HashKind> Fresh<H> {
    pub(super) fn for_add(
        ctx: &Context<'_>,
        path: &[u8],
        (name, storage): (&[u8], &[u8]),
        source: &[u8],
        branch: Option<&[u8]>,
        reuse: bool,
    ) -> Result<(Self, Id<H>)> {
        let config = Config::standalone(&ctx.cwd, &ctx.overrides)?;
        // A relative superproject remote can leave a relative clone URL.
        // Keep its spelling in the registration and prefix the clone's
        // origin without erasing `..` across a possible symlink.
        let absolute;
        let source = if source.starts_with(b"./") || source.starts_with(b"../") {
            if transfer::config::fetch_url(&config, None, Some(source))? != source {
                return Err(Error::unsupported("rewritten relative submodule source"));
            }
            absolute = ctx.root()?.join(OsStr::from_bytes(source));
            absolute.as_os_str().as_bytes()
        } else {
            source
        };
        Self::check_config(ctx, name)?;
        let (_, admin) = locations(ctx.root()?, &ctx.repo.layout.git_dir, path, storage)?;
        if admin.is_dir() {
            if !reuse || branch.is_some() {
                return Err(Error::invalid(
                    "a local git directory for this submodule already exists; use --force to reuse it",
                ));
            }
            // Reuse never fetches the new URL: the retained checkout supplies the gitlink.
            let retained = Repository::discover_absorbed(&admin, &ctx.overrides)?;
            let key = format!("submodule.{}.url", String::from_utf8_lossy(name));
            let origin = retained.config.get("remote.origin.url");
            if origin.is_none() || (origin != Some(source) && origin != ctx.repo.config.get(&key)) {
                return Err(Error::unsupported("unverified retained submodule origin"));
            }
            let target =
                revision::head::<H>(&retained.layout)?.id.ok_or_else(|| Error::invalid("missing child HEAD"))?;
            let request = Request { path, name, storage: storage.to_vec(), source, target };
            let plan = Self::batch(ctx, vec![request], false, true, 1, None, None)?
                .pop()
                .filter(Self::retained)
                .ok_or_else(|| Error::invalid("retained submodule disappeared"))?;
            return Ok((plan, target));
        }
        let src = local_path(&config, &ctx.cwd, source)?;
        let repo = local_source(&src, &ctx.overrides)?;
        if repo.layout.format != H::FORMAT {
            return Err(Error::unsupported("submodule object format"));
        }
        let target = if let Some(branch) = branch {
            if branch.starts_with(b"-") || branch == b"HEAD" {
                return Err(Error::invalid("invalid submodule branch"));
            }
            let reference = [b"refs/heads/".as_slice(), branch].concat();
            let refs = revision::refs::<H>(&repo.layout)?;
            // The short checkout spelling must not select an uninspected tag
            // or the default local branch instead of the remote-tracking ref.
            let tag = [b"refs/tags/origin/".as_slice(), branch].concat();
            let local = [b"refs/heads/origin/".as_slice(), branch].concat();
            if refs.resolve(fori_refs::RefName::qualified(&tag)?)?.id.is_some()
                || revision::head::<H>(&repo.layout)?.name == local
            {
                return Err(Error::unsupported("ambiguous submodule branch"));
            }
            refs.resolve(fori_refs::RefName::qualified(&reference)?)?
                .id
                .ok_or_else(|| Error::unsupported("missing submodule source branch"))?
        } else {
            revision::head::<H>(&repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn submodule source"))?
        };
        let request = Request { path, name, storage: storage.to_vec(), source, target };
        let plan = Self::prepare(ctx, request, true)?;
        if branch.is_some() && plan.config.get("clone.defaultremotename").is_some_and(|n| n != b"origin") {
            return Err(Error::unsupported("submodule branch with nonstandard remote"));
        }
        Ok((plan, target))
    }

    pub(super) fn retained(&self) -> bool {
        matches!(self.source, Source::Retained(_))
    }

    /// Add keeps the cloned branch attached, unlike update's detached checkout.
    pub(super) fn attach(
        self,
        ctx: &Context<'_>,
        quiet: bool,
        branch: Option<&[u8]>,
        policy: clone::modules::Policy,
        references: &clone::modules::References,
    ) -> Result<super::children::Attachment<H>> {
        let locate = if self.retained() { locations } else { destination };
        if locate(ctx.root()?, &ctx.repo.layout.git_dir, &self.path, &self.storage)?
            != (self.dir.clone(), self.admin.clone())
        {
            return Err(Error::invalid("submodule destination changed"));
        }
        let mut sink = io::sink();
        let mut staged = None;
        let (mut child, checkout) = match self.source {
            Source::Retained(mut plan) => {
                let (repo, cwd) = plan.open(ctx, &self.path, &self.admin)?;
                let child = super::children::context(repo, cwd, &ctx.overrides, &mut sink);
                let checkout = plan.checkout(&child)?;
                (child, checkout)
            }
            Source::Staged { .. } => return Err(Error::invalid("unexpected staged add")),
            Source::Clone(source) => {
                let client = Standalone {
                    cwd: ctx.cwd.clone(),
                    config: self.config,
                    overrides: ctx.overrides.clone(),
                    out: &mut sink,
                };
                staged = publish::Add::prepare(ctx, &self.dir, &self.admin)?;
                let paths = match &staged {
                    Some(stage) => (stage.dir.clone(), stage.admin.clone(), Some(self.dir.as_path())),
                    None => (self.dir, self.admin, None),
                };
                let child = clone::modules::checkout::<H>(client, &source, paths, quiet, None, policy, references)?;
                let checkout = Checkout::cloned(&child.repo)?;
                (child, checkout)
            }
        };
        // -B can replace a local branch. Pin both ends before exposing the clone.
        let branches = |repo: &Repository| -> Result<_> {
            let Some(branch) = branch else { return Ok(None) };
            let refs = revision::refs::<H>(&repo.layout)?;
            let resolve = |prefix: &[u8]| refs.resolve(fori_refs::RefName::qualified(&[prefix, branch].concat())?);
            Ok(Some((resolve(b"refs/heads/")?, resolve(b"refs/remotes/origin/")?)))
        };
        let expected = branches(&child.repo)?;
        let verify = |repo: &Repository| {
            checkout.check(repo)?;
            if branches(repo)? != expected {
                return Err(Error::invalid("submodule branch changed before checkout"));
            }
            Ok(())
        };
        // A template hook must see the public checkout, and its writes must
        // survive even when it vetoes the command. Inspect the installed hooks.
        if let Some(stage) = staged.take() {
            let hooks = fori_repo::Hooks::new(&child.repo)?;
            let mut visible = false;
            for event in ["post-checkout", "post-index-change", "reference-transaction"] {
                visible |= hooks.find(event).is_some() || hooks.configured(event)?.next().is_some();
            }
            if visible {
                child.cwd = stage.publish(ctx, &self.path, &self.storage, &child.repo)?;
                child.repo = Repository::discover_child(&child.cwd, &ctx.overrides)?;
            } else {
                staged = Some(stage);
            }
        }
        verify(&child.repo)?;
        let start;
        let (actual, target) = if let Some(branch) = branch {
            // Checkout records the spelling of the start point in the branch reflog.
            start = [b"origin/".as_slice(), branch].concat();
            let remote = [b"refs/remotes/".as_slice(), &start].concat();
            let resolved = revision::resolve::<H>(&child, &start)?;
            if resolved.name.as_deref() != Some(remote.as_slice()) {
                return Err(Error::invalid("unexpected submodule checkout reference"));
            }
            (Some(resolved.id), switch::Reconnected::Branch { branch, start: &start })
        } else {
            (revision::head::<H>(&child.repo.layout)?.id, switch::Reconnected::Current)
        };
        if actual != Some(self.target) {
            return Err(Error::invalid("submodule source changed during clone"));
        }
        if switch::checkout_reconnected(&mut child, target, &verify)? != ExitStatus::Success {
            return Err(Error::invalid("submodule checkout failed"));
        }
        let attached = checkout.attached(&child.repo, self.target, branch)?;
        if let Some(stage) = staged {
            stage.publish(ctx, &self.path, &self.storage, &child.repo)?;
        }
        Ok(attached)
    }

    fn check_config(ctx: &Context<'_>, name: &[u8]) -> Result<()> {
        let storage = std::env::var_os("GIT_OBJECT_STORAGE_FORMAT")
            .or_else(|| std::env::var_os("GIT_DEFAULT_OBJECT_STORAGE_FORMAT"));
        let foreach = std::env::var_os("GIT_DIR").as_deref() == Some(OsStr::new(".git"))
            && ctx.cwd == ctx.root()?
            && Repository::resolve_child_git_dir(&ctx.cwd)?.as_ref() == Some(&ctx.repo.layout.git_dir);
        if rev_parse::LOCAL_ENV.split(|&c| c == b'\n').any(|k| {
            !(matches!(k, b"" | b"GIT_CONFIG_PARAMETERS" | b"GIT_CONFIG_COUNT" | b"GIT_PREFIX")
                || foreach && k == b"GIT_DIR")
                && std::env::var_os(OsStr::from_bytes(k)).is_some()
        }) || Repository::object_payload(storage.as_deref().map_or(b"files", OsStrExt::as_bytes))?.is_some()
            || ctx.repo.config.raw("submodule.alternatelocation").is_some()
        {
            return Err(Error::unsupported("submodule clone configuration"));
        }
        std::str::from_utf8(name).map(drop).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))
    }

    fn prepare(ctx: &Context<'_>, request: Request<'_, H>, adding: bool) -> Result<Self> {
        Self::check_config(ctx, request.name)?;
        let mut budget = 1_000_000usize;
        Self::inspect(
            Inputs { cwd: &ctx.cwd, overrides: &ctx.overrides, shallow: None, adding, recommendations: None },
            ctx.root()?,
            &ctx.repo.layout.git_dir,
            request,
            None,
            &mut budget,
        )
    }

    // Plan in parallel but recheck overlaps and publish in index order.
    pub(super) fn batch(
        ctx: &Context<'_>,
        requests: Vec<Request<'_, H>>,
        recursive: bool,
        no_fetch: bool,
        jobs: usize,
        shallow: Option<std::num::NonZeroU32>,
        recommendations: Option<&Config>,
    ) -> Result<Vec<Self>> {
        for request in &requests {
            Self::check_config(ctx, request.name)?;
        }
        let input = Inputs { cwd: &ctx.cwd, overrides: &ctx.overrides, shallow, recommendations, adding: false };
        let root = ctx.root()?;
        let common = &ctx.repo.layout.git_dir;
        let inspect = |request: Request<'_, H>| {
            let (dir, admin) = locations(root, common, request.path, &request.storage)?;
            if admin.try_exists().map_err(|e| Error::io("inspect", &admin, e))? {
                if shallow.is_some() {
                    return Err(Error::unsupported("shallow retained submodule fetch"));
                }
                let retained = reconnect::Retained::inspect(
                    &admin,
                    &dir,
                    input.overrides,
                    request.target,
                    no_fetch,
                    recursive,
                    (root, request.name),
                )?;
                return Ok(Self {
                    path: request.path.to_vec(),
                    name: request.name.to_vec(),
                    storage: request.storage,
                    source: Source::Retained(retained),
                    dir,
                    admin,
                    target: request.target,
                    recommended: false,
                    pools: None,
                    nested: Vec::new(),
                    config: Config::standalone(input.cwd, input.overrides)?,
                });
            }
            let mut budget = 1_000_000usize;
            Self::inspect(input, root, common, request, recursive.then_some(0), &mut budget)
        };
        let mut plans = Vec::with_capacity(requests.len());
        let mut collect = |plan: Self| -> Result<()> {
            plan.check_siblings(&plans)?;
            plans.push(plan);
            Ok(())
        };
        fori_core::trace::parallel(jobs);
        let width = fori_core::threads(requests.len()).min(jobs).clamp(1, 32);
        let mut pending = requests.into_iter();
        while let Some(first) = pending.next() {
            if width == 1 || pending.len() == 0 {
                collect(inspect(first)?)?;
                continue;
            }
            std::thread::scope(|scope| -> Result<()> {
                let mut workers = Vec::with_capacity(width);
                for request in std::iter::once(first).chain(pending.by_ref().take(width - 1)) {
                    let handle = std::thread::Builder::new()
                        .spawn_scoped(scope, move || inspect(request))
                        .map_err(|e| Error::io("start submodule inspection", root, e))?;
                    workers.push(handle);
                }
                for worker in workers {
                    collect(worker.join().map_err(|_| Error::invalid("submodule inspection failed"))??)?;
                }
                Ok(())
            })?;
        }
        Ok(plans)
    }

    fn inspect(
        ctx: Inputs<'_>,
        root: &Path,
        common: &Path,
        request: Request<'_, H>,
        depth: Option<u8>,
        budget: &mut usize,
    ) -> Result<Self> {
        let Request { path, name, storage, source, target } = request;
        if depth.is_some_and(|n| n >= 32) {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let (dir, admin) = destination(root, common, path, &storage)?;
        let config = Config::standalone(ctx.cwd, ctx.overrides)?;
        let src = local_path(&config, ctx.cwd, source)?;
        let repo = local_source(&src, ctx.overrides)?;
        let git = &repo.layout.git_dir;
        if repo.layout.format != H::FORMAT
            || git != &repo.layout.common_dir
            || repo.layout.objects_dir != git.join("objects")
            || repo.layout.partial_clone.is_some()
            || !repo.layout.alternates.is_empty()
            || git.join("shallow").exists()
            || git.join("objects/info/alternates").exists()
            || config.raw("core.hookspath").is_some()
            || config.path("init.templatedir")?.is_some_and(|dir| {
                !ctx.adding || !dir.is_absolute() || dir.join("config").exists() || dir.join("HEAD").exists()
            })
            || config.raw("init.defaultobjectstorageformat").is_some()
            || repo.config.entries().any(|(_, k, _)| {
                k.starts_with(b"uploadpack.") && k != b"uploadpack.allowreachablesha1inwant"
                    || k == b"transfer.hiderefs"
            })
        {
            return Err(Error::unsupported("submodule source layout or configuration"));
        }
        let mut sink = io::sink();
        let child = Context {
            repo,
            cwd: src,
            out: &mut sink,
            overrides: ctx.overrides.to_vec(),
            optional_locks: false,
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        let objects = child.objects::<H>()?;
        if !matches!(objects.header(&target), Ok((ObjectKind::Commit, _))) {
            return Err(Error::unsupported("submodule clone target requires fetch"));
        }
        // file:// uses upload-pack, not a copy of the whole object store.
        // A dangling object in the source need not arrive with the clone.
        let recommended = match ctx.recommendations {
            Some(cfg) => clone::modules::recommends_shallow(cfg, name)? && source.starts_with(b"file:///"),
            None => false,
        };
        if (recommended || ctx.shallow.is_some())
            && (!source.starts_with(b"file:///") || transfer::config::fetch_url(&config, None, Some(source))? != source)
        {
            return Err(Error::unsupported("shallow submodule requires file transport"));
        }
        if source.starts_with(b"file:///") {
            let refs = revision::refs::<H>(&child.repo.layout)?;
            let mut history = crate::ranges::history(&child, &objects)?;
            // A detached HEAD is advertised independently of refs/heads/.
            let mut reachable = revision::head::<H>(&child.repo.layout)?.id == Some(target);
            crate::ranges::ref_pages(&*refs, b"refs/heads/", |page| {
                for row in page.rows() {
                    if reachable || history.is_ancestor(target, row.id)? {
                        reachable = true;
                        break;
                    }
                }
                Ok(())
            })?;
            if !reachable {
                return Err(Error::unsupported("submodule target outside advertised branches"));
            }
        }
        let tree = revision::tree(&objects, target, &mut Vec::new())?;
        let mut links = Vec::new();
        let mut manifest = Config::default();
        fori_diff::staged(
            &stage::Store(&objects),
            Some(tree),
            &fori_index::Image::empty(),
            fori_diff::Intent::Show,
            |entry| {
                *budget = budget.checked_sub(1).ok_or_else(|| Error::unsupported("large recursive submodule clone"))?;
                RepoPath::checked(entry.path, true, true)?;
                let item = entry.before.ok_or_else(|| Error::corrupt("missing submodule tree entry"))?;
                if entry.path == b".gitmodules" {
                    if item.mode & 0o170000 != 0o100000 || objects.header(&item.id)?.1 > 16 * 1024 * 1024 {
                        return Err(Error::invalid("invalid child .gitmodules"));
                    }
                    let mut bytes = Vec::new();
                    if objects.read(&item.id, &mut bytes)? != ObjectKind::Blob {
                        return Err(Error::corrupt("expected submodule manifest"));
                    }
                    manifest = mapping::parse(&bytes)?;
                } else if entry.path.rsplit(|c| *c == b'/').next() == Some(b".gitattributes") {
                    return Err(Error::unsupported("submodule checkout attributes"));
                } else if item.mode == 0o160000 {
                    links.push((entry.path.to_vec(), item.id));
                }
                Ok(())
            },
        )?;
        let modules = mapping::by_path(&manifest)?;
        let mut nested = Vec::new();
        // The child will be cloned under the same configuration.
        let configured = config.boolean("init.defaultsubmodulepathconfig", false)?;
        if let Some(depth) = depth {
            for (path, id) in links {
                let module =
                    modules.get(path.as_slice()).ok_or_else(|| Error::unsupported("unmapped nested gitlink"))?;
                if module.update.is_some() {
                    return Err(Error::unsupported("nested update strategy"));
                }
                let raw = module.url.ok_or_else(|| Error::invalid("missing submodule URL"))?;
                let source = if raw.starts_with(b"./") || raw.starts_with(b"../") {
                    url::relative(source, raw)?
                } else {
                    raw.to_vec()
                };
                let storage = if configured { mapping::initial_storage(module.name)? } else { module.name.to_vec() };
                let plan = Self::inspect(
                    Inputs { recommendations: ctx.recommendations.map(|_| &manifest), ..ctx },
                    &dir,
                    &admin,
                    Request { path: &path, name: module.name, storage, source: &source, target: id },
                    Some(depth + 1),
                    budget,
                )?;
                plan.check_siblings(&nested)?;
                nested.push(plan);
            }
        }
        Ok(Self {
            path: path.to_vec(),
            name: name.to_vec(),
            storage,
            source: Source::Clone(source.to_vec()),
            dir,
            admin,
            target,
            recommended,
            pools: None,
            nested,
            config,
        })
    }

    pub(super) fn check_siblings(&self, others: &[Self]) -> Result<()> {
        // A case-folding filesystem can alias two planned but not yet
        // created directories. Check whole components, in either order.
        fn overlaps(a: &[u8], b: &[u8]) -> bool {
            let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
            long.get(..short.len()).is_some_and(|p| p.eq_ignore_ascii_case(short))
                && matches!(long.get(short.len()), None | Some(b'/'))
        }
        if others.iter().any(|o| overlaps(&self.storage, &o.storage) || overlaps(&self.path, &o.path)) {
            return Err(Error::invalid("overlapping submodule destinations"));
        }
        Ok(())
    }

    pub(super) fn reconnect_command(self, ctx: &mut Context<'_>) -> Result<(Repository, PathBuf, Id<H>)> {
        let Source::Retained(plan) = &self.source else {
            return Err(Error::unsupported("custom update requiring a new clone"));
        };
        if locations(ctx.root()?, &ctx.repo.layout.git_dir, &self.path, &self.storage)?
            != (self.dir.clone(), self.admin.clone())
        {
            return Err(Error::invalid("retained submodule destination changed"));
        }
        let index_file = self.admin.join("index");
        let index = stage::Snapshot::<H>::read(&index_file)?;
        let (repo, cwd) =
            crate::effects::gitlink::reset_index(&index_file, &index, || plan.open(ctx, &self.path, &self.admin))?;
        Ok((repo, cwd, self.target))
    }

    fn needs_stage(&self, policy: clone::modules::Policy, single: Option<bool>) -> bool {
        !self.retained() && (self.recommended || policy.depth.is_some() || single == Some(true))
    }

    pub(super) fn bind_pools(
        plans: &mut [Self],
        ctx: &Context<'_>,
        root: &Path,
        policy: clone::modules::Policy,
        raw: &clone::modules::References,
    ) -> Result<()> {
        if plans.iter().all(Self::retained) {
            return Ok(());
        }
        let references = clone::modules::References {
            paths: raw.paths.iter().map(|path| Pools::anchor(root, path)).collect(),
            dissociate: raw.dissociate,
        };
        references.check(ctx, policy)?;
        let stores = references.paths.iter().map(|path| Pools::store(path)).collect::<Result<_>>()?;
        let pools = Arc::new(Pools { references, stores });
        for plan in plans.iter_mut().filter(|p| !p.retained()) {
            plan.pools = Some(Arc::clone(&pools));
            Self::bind_pools(&mut plan.nested, ctx, &plan.dir, policy, raw)?;
        }
        Ok(())
    }

    pub(super) fn check_staging(
        &self,
        policy: clone::modules::Policy,
        single: Option<bool>,
        references: &clone::modules::References,
    ) -> Result<usize> {
        let staged = self.needs_stage(policy, single);
        // A manifest recommendation adds depth even when the command supplied none.
        if staged && (policy.filter.is_some() || self.recommended && !references.paths.is_empty()) {
            return Err(Error::unsupported("staged submodule with shallow references or filter"));
        }
        let mut count = usize::from(staged);
        for child in &self.nested {
            count += child.check_staging(policy, single, references)?;
        }
        Ok(count)
    }

    // Depth and branch selection can both omit the pinned commit. Verify
    // every target privately before publishing the first registration.
    pub(super) fn stage_clone(
        &mut self,
        ctx: &Context<'_>,
        policy: clone::modules::Policy,
        single: Option<bool>,
        quiet: bool,
        no_fetch: bool,
        references: &clone::modules::References,
    ) -> Result<()> {
        for child in &mut self.nested {
            child.stage_clone(ctx, policy, single, quiet, no_fetch, references)?;
        }
        if !self.needs_stage(policy, single) {
            return Ok(());
        }
        let Source::Clone(source) = &self.source else { return Err(Error::invalid("already staged submodule")) };
        let references = if let Some(pools) = &self.pools {
            pools.check()?;
            &pools.references
        } else {
            references
        };
        use std::os::unix::fs::MetadataExt;
        let staging = claim::Claimed::scratch(Some(ctx.root()?))?;
        let device = |path: &Path| path.metadata().map(|m| m.dev()).map_err(|e| Error::io("stat", path, e));
        let parent = self
            .admin
            .ancestors()
            .skip(1)
            .find(|p| p.is_dir())
            .ok_or_else(|| Error::invalid("missing modules parent"))?;
        if staging.path().starts_with(&ctx.repo.layout.common_dir) || device(staging.path())? != device(parent)? {
            return Err(Error::unsupported("submodule clone needs private staging on the repository filesystem"));
        }
        let mut sink = io::sink();
        let client = Standalone {
            cwd: ctx.cwd.clone(),
            config: Config::standalone(&ctx.cwd, &ctx.overrides)?,
            overrides: ctx.overrides.clone(),
            out: &mut sink,
        };
        // Only a local object copy, not a file transport, reports completion.
        let local = transfer::config::fetch_url(&client.config, None, Some(source))?.starts_with(b"/");
        let admin = staging.path().join("admin");
        let depth = if self.recommended { std::num::NonZeroU32::new(1) } else { policy.depth };
        let mut child = clone::modules::checkout::<H>(
            client,
            source,
            (staging.path().join("tree"), admin.clone(), None),
            true,
            None,
            clone::modules::Policy { depth, single: single.unwrap_or(depth.is_some()), ..policy },
            references,
        )?;
        clone::modules::fetch_pin(&mut child, self.target, policy.depth, quiet, no_fetch)?;
        let objects = child.objects::<H>()?;
        let tree = revision::tree(&objects, self.target, &mut Vec::new())?;
        fori_diff::staged(
            &stage::Store(&objects),
            Some(tree),
            &fori_index::Image::empty(),
            fori_diff::Intent::Show,
            |change| {
                if let Some(item) = change.before
                    && item.mode != 0o160000
                    && objects.header(&item.id)?.0 != ObjectKind::Blob
                {
                    return Err(Error::corrupt("invalid staged checkout object"));
                }
                Ok(())
            },
        )?;
        crate::config::set_local(&child, b"core.worktree", None)?;
        let checkout = Checkout::cloned(&child.repo)?;
        self.source = Source::Staged { staging, checkout: Box::new(checkout), local };
        Ok(())
    }

    // A checkout hook may have changed the repository we are about to
    // register children in. Never copy settings from a replacement manifest.
    pub(super) fn check_checkout(ctx: &Context<'_>, target: Id<H>) -> Result<()> {
        let root = ctx.root()?;
        let layout = &ctx.repo.layout;
        if Repository::resolve_child_git_dir(root)?.as_ref() != Some(&layout.git_dir)
            || revision::head::<H>(layout)?.id != Some(target)
        {
            return Err(Error::invalid("submodule checkout changed before recursive initialization"));
        }
        let current = Repository::discover_child(root, &ctx.overrides)?;
        // Clone relativizes core.worktree after discovery. Compare its resolved path instead.
        if current.layout.git_dir != layout.git_dir
            || current.layout.common_dir != layout.common_dir
            || current.layout.worktree != layout.worktree
            || !settings(&current.config).eq(settings(&ctx.repo.config))
        {
            return Err(Error::invalid("submodule configuration changed during checkout"));
        }
        let image = stage::Snapshot::<H>::read(&layout.index_file)?;
        let objects = ctx.objects::<H>()?;
        let tree = revision::tree(&objects, target, &mut Vec::new())?;
        fori_diff::staged(&stage::Store(&objects), Some(tree), &image.index, fori_diff::Intent::Show, |change| {
            if change.path == b".gitmodules"
                || change.unmerged
                || change.before.is_some_and(|e| e.mode == 0o160000)
                || change.after.is_some_and(|e| e.mode == 0o160000)
            {
                return Err(Error::invalid("submodule index changed during checkout"));
            }
            Ok(())
        })?;
        let expected = mapping::load_from(None, &image, || ctx.objects::<H>())?;
        let actual = mapping::read(root)?.ok_or_else(|| Error::invalid("missing checked out .gitmodules"))?;
        if !super::update::same_config(&expected, &actual) || !image.unchanged(&layout.index_file) {
            return Err(Error::invalid("submodule inputs changed during checkout"));
        }
        Ok(())
    }

    pub(super) fn descendants(
        plans: Vec<Self>,
        ctx: &mut Context<'_>,
        listing: &mut super::status::Listing,
        top: &Path,
        (policy, references): (clone::modules::Policy, &clone::modules::References),
        (target, init): (Id<H>, bool),
        verify: &dyn Fn(&Repository) -> Result<()>,
    ) -> Result<()> {
        verify(&ctx.repo)?;
        let mut parent = Parent::update(ctx)?;
        Self::check_checkout(ctx, target)?;
        let mut guard = super::InitGuard { parent: &mut parent, verify };
        guard.check(&ctx.repo)?;
        if init {
            let cwd = std::mem::replace(&mut ctx.cwd, top.to_owned());
            let registered = super::execute::<H>(ctx, super::Operation::Init, listing, &[], 0, Some(&mut guard));
            ctx.cwd = cwd;
            if !registered? {
                return Err(Error::invalid("recursive submodule registration failed"));
            }
            super::reload(ctx)?;
        }
        Self::install_all(plans, ctx, listing, top, policy, references, &guard)
    }

    pub(super) fn install_all(
        plans: Vec<Self>,
        ctx: &mut Context<'_>,
        listing: &mut super::status::Listing,
        top: &Path,
        policy: clone::modules::Policy,
        references: &clone::modules::References,
        guard: &super::InitGuard<'_>,
    ) -> Result<()> {
        for plan in plans {
            guard.check(&ctx.repo)?;
            plan.install(ctx, listing, Some(guard), top, policy, references)?;
        }
        Ok(())
    }

    pub(super) fn check_destination(&self, repo: &Repository) -> Result<()> {
        let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing superproject root"))?;
        let locate = if self.retained() { locations } else { destination };
        let (dir, admin) = locate(root, &repo.layout.git_dir, &self.path, &self.storage).map_err(|e| {
            if matches!(e.reason(), fori_core::Reason::Unsupported(_)) {
                Error::invalid("submodule destination changed after preflight")
            } else {
                e
            }
        })?;
        if dir != self.dir || admin != self.admin || mapping::admin(repo, &self.name)? != admin {
            return Err(Error::invalid("submodule destination changed"));
        }
        if let Some(pools) = &self.pools {
            pools.check()?;
        }
        Ok(())
    }

    fn install(
        self,
        ctx: &mut Context<'_>,
        listing: &mut super::status::Listing,
        guard: Option<&super::InitGuard<'_>>,
        top: &Path,
        policy: clone::modules::Policy,
        references: &clone::modules::References,
    ) -> Result<()> {
        let quiet = listing.quiet;
        self.check_destination(&ctx.repo)?;
        let check_parent = || guard.map_or(Ok(()), |guard| guard.check(&ctx.repo));
        let mut child = match self.source {
            Source::Clone(source) => {
                let client = Standalone {
                    cwd: ctx.cwd.clone(),
                    config: self.config,
                    overrides: ctx.overrides.clone(),
                    out: &mut *ctx.out,
                };
                clone::modules::checkout(
                    client,
                    &source,
                    (self.dir.clone(), self.admin, None),
                    quiet,
                    guard.map(|_| (self.target, &check_parent as &dyn Fn() -> Result<()>)),
                    policy,
                    self.pools.as_ref().map_or(references, |p| &p.references),
                )?
            }
            Source::Staged { staging, checkout, local } => {
                if !quiet {
                    eprintln!("Cloning into '{}'...", self.dir.display());
                }
                bootstrap::directory(self.admin.parent().ok_or_else(|| Error::invalid("missing modules directory"))?)?;
                check_parent()?;
                claim::move_new_at(staging.directory_handle()?, Path::new("admin"), rustix::fs::CWD, &self.admin)
                    .map_err(|e| Error::io("publish staged repository", &self.admin, e.into()))?;
                check_parent()?;
                checkout.check_admin(&self.admin)?;
                if local && !quiet {
                    eprintln!("done.");
                }
                let previous = Repository::discover_absorbed(&self.admin, &ctx.overrides)?;
                let cwd = gitlink::reconnect(ctx, &self.path, &previous)?;
                let repo = Repository::discover_child(&cwd, &ctx.overrides)?;
                let checkout = checkout.linked(&previous, &repo)?;
                checkout.check(&repo)?;
                let mut child = super::children::context(repo, cwd, &ctx.overrides, ctx.out);
                let hex = self.target.hex();
                let target = switch::Reconnected::Staged(hex.as_bytes());
                let verify = |repo: &Repository| {
                    check_parent()?;
                    if let Some(pools) = &self.pools {
                        pools.check()?;
                    }
                    checkout.check(repo)
                };
                if switch::checkout_reconnected(&mut child, target, &verify)? != ExitStatus::Success {
                    return Err(Error::invalid("staged submodule checkout failed"));
                }
                check_parent()?;
                checkout.check_result(&child.repo, self.target)?;
                child
            }
            Source::Retained(plan) => {
                let guard = guard.ok_or_else(|| Error::invalid("missing retained checkout guard"))?;
                plan.install(ctx, &self.path, &self.admin, self.target, guard)?;
                if !quiet {
                    ctx.line(
                        &[
                            b"Submodule path '".as_slice(),
                            &super::display_path(&listing.super_prefix, top, &self.dir),
                            b"': checked out '",
                            self.target.hex().as_bytes(),
                            b"'",
                        ]
                        .concat(),
                    )?;
                }
                return Ok(());
            }
        };
        if guard.is_none() {
            return Ok(());
        }
        if !quiet {
            child.line(
                &[
                    b"Submodule path '".as_slice(),
                    &super::display_path(&listing.super_prefix, top, &self.dir),
                    b"': checked out '",
                    self.target.hex().as_bytes(),
                    b"'",
                ]
                .concat(),
            )?;
        }
        if !self.nested.is_empty() {
            Self::descendants(
                self.nested,
                &mut child,
                listing,
                top,
                (policy, references),
                (self.target, true),
                &|repo| {
                    check_parent()?;
                    let head = revision::head::<H>(&repo.layout)?;
                    if head.id != Some(self.target) || head.name != b"HEAD" {
                        return Err(Error::invalid("recursive parent changed before submodule checkout"));
                    }
                    Ok(())
                },
            )?;
        }
        Ok(())
    }
}

pub(super) fn helper_clone<H: HashKind>(
    ctx: &mut Context<'_>,
    path: &[u8],
    name: &[u8],
    raw: &[u8],
    quiet: bool,
    policy: clone::modules::Policy,
    references: &clone::modules::References,
) -> Result<ExitStatus> {
    let (base, _) = crate::sparse_checkout::read_expanded::<H>(ctx)?;
    let cfg = mapping::load(ctx, &base)?;
    let modules = mapping::by_path(&cfg)?;
    let module = modules
        .get(path)
        .filter(|m| m.name == name)
        .ok_or_else(|| Error::unsupported("unmapped submodule helper clone"))?;
    let key = format!(
        "submodule.{}.url",
        std::str::from_utf8(name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?
    );
    let expected = ctx.repo.config.get(&key).or(module.url).ok_or_else(|| Error::invalid("missing submodule URL"))?;
    if url::resolve(ctx, expected)?.as_ref() != raw {
        return Err(Error::unsupported("submodule helper clone URL override"));
    }
    let entry = base
        .index
        .cursor()
        .get(path, 0)?
        .filter(|e| e.mode == 0o160000)
        .ok_or_else(|| Error::invalid("missing gitlink"))?;
    references.check(ctx, policy)?;
    let storage = mapping::Gitdirs::new(&ctx.repo)?.existing(name)?;
    let plan = Fresh::prepare(ctx, Request { path, name, storage, source: raw, target: entry.id }, false)?;
    plan.install(
        ctx,
        &mut super::status::Listing { quiet, ..Default::default() },
        None,
        &ctx.cwd.clone(),
        policy,
        references,
    )?;
    Ok(ExitStatus::Success)
}
