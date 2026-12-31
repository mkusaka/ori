//! Only follow gitlinks from the checked out index. In particular, an
//! arbitrary path or update command in .gitmodules is never executed.
use crate::{Context, ExitStatus, Standalone, config, stage::Snapshot, switch};
use fori_core::{Error, HashKind, RepoPath, Result};
use fori_repo::{Config, Repository, Scope, Source};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn resolve(base: &[u8], raw: &[u8]) -> Result<Vec<u8>> {
    if raw.is_empty() || raw.starts_with(b"-") || raw.iter().any(|b| b.is_ascii_control()) {
        return Err(Error::invalid("invalid submodule URL"));
    }
    if !raw.starts_with(b"./") && !raw.starts_with(b"../") {
        return Ok(raw.to_vec());
    }
    let mut path = super::path(base).to_owned();
    for part in raw.split(|&b| b == b'/') {
        match part {
            b"." | b"" => (),
            b".." => {
                if !path.pop() {
                    return Err(Error::invalid("invalid relative submodule URL"));
                }
            }
            _ => path.push(OsStr::from_bytes(part)),
        }
    }
    Ok(path.as_os_str().as_bytes().to_vec())
}

fn destination(root: &Path, path: &[u8]) -> Result<PathBuf> {
    RepoPath::checked(path, true, true)?;
    let mut dir = root.to_owned();
    for part in path.split(|&b| b == b'/') {
        if part.contains(&b'\\') || part.iter().any(|b| b.is_ascii_control()) {
            return Err(Error::invalid("invalid submodule path"));
        }
        dir.push(OsStr::from_bytes(part));
        if dir.is_symlink() {
            return Err(Error::invalid("symbolic link in submodule path"));
        }
    }
    Ok(dir)
}

fn child_reference(objects: &Path, name: &[u8]) -> Result<PathBuf> {
    let git = objects
        .parent()
        .filter(|_| objects.ends_with("objects"))
        .ok_or_else(|| Error::unsupported("nonstandard alternate object root"))?;
    if super::init::existing_config(git)?.boolean("extensions.submodulepathconfig", false)? {
        return Err(Error::unsupported("alternate repository with configured submodule gitdirs"));
    }
    destination(&destination(git, b"modules")?, name)
}

pub(crate) fn missing_reference(repo: &Repository, name: &[u8]) -> Result<Option<PathBuf>> {
    if repo.config.get("submodule.alternatelocation") != Some(b"superproject")
        || repo.config.get("submodule.alternateerrorstrategy").unwrap_or(b"die") != b"die"
    {
        return Ok(None);
    }
    let mut alternates = Vec::new();
    super::reference::inherited(&repo.layout.objects_dir, &mut alternates)?;
    for objects in alternates {
        let path = child_reference(&objects, name)?;
        if !path.try_exists().map_err(|e| Error::io("inspect alternate", &path, e))? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

#[derive(Default)]
pub(crate) struct References {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) dissociate: bool,
}

impl References {
    // Check every requested store before registering any child. Clone rechecks at use.
    pub(crate) fn check(&self, ctx: &Context<'_>, policy: Policy) -> Result<()> {
        if self.paths.is_empty() {
            return Ok(());
        }
        let config = Config::standalone(&ctx.cwd, &ctx.overrides)?;
        if policy.depth.is_some()
            || policy.filter.is_some()
            || config.raw("core.alternaterefscommand").is_some()
            || config.raw("core.alternaterefsprefixes").is_some()
        {
            return Err(Error::unsupported("submodule reference with partial history or custom enumeration"));
        }
        let args = super::reference::protected(&ctx.cwd, &config, &ctx.overrides);
        for path in &self.paths {
            if path.as_os_str().is_empty() {
                return Err(Error::invalid("empty submodule reference"));
            }
            super::reference::resolve(&ctx.cwd, &args, path, false, ctx.repo.layout.format)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Policy {
    pub(crate) jobs: Option<usize>,
    pub(crate) depth: Option<std::num::NonZeroU32>,
    pub(crate) remote: bool,
    pub(crate) progress: bool,
    pub(crate) single: bool,
    pub(crate) refs: Option<fori_repo::RefStorage>,
    pub(crate) filter: Option<fori_net::protocol::BlobFilter>,
}

pub(crate) fn recommends_shallow(cfg: &Config, name: &[u8]) -> Result<bool> {
    if let Ok(name) = std::str::from_utf8(name) {
        return cfg.boolean(&format!("submodule.{name}.shallow"), false);
    }
    let key = [b"submodule.".as_slice(), name, b".shallow"].concat();
    match cfg.entries().rev().find(|(_, k, _)| *k == key) {
        Some((_, _, value)) => fori_repo::config_boolean(value),
        None => Ok(false),
    }
}

pub(super) fn populate<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &[u8],
    quiet: bool,
    depth: usize,
    policy: Policy,
    public: &Path,
    // The private root of the whole clone and the name it will be published under.
    top: (&Path, &Path),
) -> Result<ExitStatus> {
    if depth >= 32 {
        return Err(Error::invalid("submodule recursion too deep"));
    }
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cfg = Config::default();
    let mut links = Vec::new();
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.path == b".gitmodules" && entry.mode & 0o170000 == 0o100000 {
            let mut bytes = Vec::new();
            ctx.objects::<H>()?.read(&entry.id, &mut bytes)?;
            cfg.parse(Source { scope: Scope::Local, file: None }, &bytes)?;
        } else if entry.mode == 0o160000 {
            links.push(entry);
        }
    }
    let mut alternates = Vec::new();
    let strategy = match ctx.repo.config.get("submodule.alternatelocation") {
        None | Some(b"no") => None,
        Some(b"superproject") => {
            super::reference::inherited(&ctx.repo.layout.objects_dir, &mut alternates)?;
            match ctx.repo.config.get("submodule.alternateerrorstrategy").unwrap_or(b"die") {
                mode @ (b"die" | b"info" | b"ignore") => Some(mode),
                _ => return Err(Error::invalid("invalid submodule alternate error strategy")),
            }
        }
        _ => return Err(Error::invalid("invalid submodule alternate location")),
    };
    let mut missing = None;
    let mut tasks = Vec::new();
    let mut admins = std::collections::BTreeSet::new();
    let mut destinations = std::collections::BTreeSet::new();
    // Reuse init's persisted selector at the root. Selected children recurse independently.
    let active = if depth == 0 { crate::submodule::selection::Selection::new(ctx, &[])?.active_paths } else { None };
    let mut gitdirs = crate::submodule::Gitdirs::new(&ctx.repo)?;
    for link in links {
        if let Some(spec) = &active
            && !spec.matches(link.path, None)?
        {
            continue;
        }
        let name = cfg
            .entries()
            .find_map(|(_, k, v)| {
                if v != Some(link.path) {
                    return None;
                }
                k.strip_prefix(b"submodule.")?.strip_suffix(b".path")
            })
            .ok_or_else(|| Error::invalid("missing submodule mapping"))?;
        // Git submodule-config.c: discard invalid section names before URL or path lookup.
        if name.is_empty() || name.split(|b| matches!(b, b'/' | b'\\')).any(|part| part == b"..") {
            eprintln!("warning: ignoring suspicious submodule name: {}", name.escape_ascii());
            continue;
        }
        // Git submodule-config.c: ignore paths that would be parsed
        // as an option by a submodule child command.
        if link.path.starts_with(b"-") {
            eprintln!(
                "warning: ignoring 'submodule.{}.path' which may be interpreted as a command-line option: {}",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(link.path)
            );
            continue;
        }
        let key = [b"submodule.".as_slice(), name, b".url"].concat();
        let raw = cfg
            .entries()
            .rev()
            .find_map(|(_, k, v)| if k == key { v } else { None })
            .ok_or_else(|| Error::invalid("missing submodule URL"))?;
        if raw.starts_with(b"-") {
            eprintln!(
                "warning: ignoring '{}' which may be interpreted as a command-line option: {}",
                String::from_utf8_lossy(&key),
                String::from_utf8_lossy(raw)
            );
            return Err(Error::invalid("missing submodule URL"));
        }
        let url = resolve(base, raw)?;
        let dest = destination(ctx.root()?, link.path)?;
        let modules = ctx.repo.layout.common_dir.join("modules");
        if modules.is_symlink() {
            return Err(Error::invalid("symbolic submodule directory"));
        }
        let gitdir = gitdirs.plan(name)?;
        let admin = destination(&modules, &gitdir.storage)?;
        // Check the complete namespace before any worker can initialize
        // a repository inside another child's hooks or object hierarchy.
        if !admins.insert(admin.clone()) || !destinations.insert(dest.clone()) {
            return Err(Error::invalid("submodule directory already exists"));
        }
        if admin.exists()
            || admin
                .parent()
                .into_iter()
                .flat_map(Path::ancestors)
                .take_while(|p| *p != modules)
                .any(|p| p.join("HEAD").exists())
        {
            return Err(Error::invalid("overlapping submodule repositories"));
        }
        let config = Config::standalone(&ctx.cwd, &ctx.overrides)?;
        let actual = crate::transfer::config::fetch_url(&config, None, Some(&url))?;
        let endpoint = fori_net::endpoint::Endpoint::parse(&actual).map_err(|e| Error::invalid(e.to_string()))?;
        if !crate::transfer::allowed(&config, endpoint.protocol(), false)? {
            return Err(Error::invalid("transport not allowed for submodule"));
        }
        let branch = if policy.remote {
            let key = [b"submodule.".as_slice(), name, b".branch"].concat();
            let branch = cfg
                .entries()
                .chain(ctx.repo.config.entries())
                .rev()
                .find_map(|(_, k, v)| (k == key).then_some(v))
                .flatten();
            match branch {
                Some(b".") => Some(
                    crate::revision::head::<H>(&ctx.repo.layout)?
                        .name
                        .strip_prefix(b"refs/heads/")
                        .ok_or_else(|| Error::invalid("cannot inherit a detached submodule branch"))?
                        .to_vec(),
                ),
                Some(name) => Some(name.to_vec()),
                None => None,
            }
        } else {
            None
        };
        if let Some(branch) = &branch {
            fori_refs::RefName::qualified(&[b"refs/heads/".as_slice(), branch].concat())?;
        }
        let target = if policy.remote { Target::Remote(branch) } else { Target::Pinned(link.id, policy.depth) };
        let mut args = Vec::new();
        if let Some(mode) = strategy {
            for objects in &alternates {
                let reference = child_reference(objects, name)?;
                if !reference.is_dir() {
                    let message = format!(
                        "submodule '{}' cannot add alternate: path '{}' does not exist",
                        String::from_utf8_lossy(name),
                        reference.display()
                    );
                    match mode {
                        b"die" => {
                            missing.get_or_insert(message);
                        }
                        b"info" => eprintln!("{message}"),
                        _ => (),
                    }
                    continue;
                }
                args.push("--reference".into());
                args.push(reference.into_os_string());
            }
        }
        tasks.push(Job {
            // Unlike init, a recursive clone records absolute locations.
            gitdir: gitdir
                .value
                .map(|_| admin.strip_prefix(top.0).map(|path| top.1.join(path)))
                .transpose()
                .map_err(|_| Error::unsupported("recursive clone with separate gitdir"))?,
            shallow: recommends_shallow(&cfg, name)?,
            config,
            key,
            url,
            dest,
            admin,
            target,
            path: link.path,
            args,
            public: public.join(OsStr::from_bytes(link.path)),
        });
    }
    for paths in [&admins, &destinations] {
        for path in paths {
            if path.ancestors().skip(1).any(|p| paths.contains(p)) {
                return Err(Error::invalid(format!("'{}' is inside git dir of another submodule", path.display())));
            }
        }
    }
    let jobs = match policy.jobs {
        Some(n) => n,
        None => usize::try_from(ctx.repo.config.integer("submodule.fetchjobs", 1)?)
            .map_err(|_| Error::invalid("invalid submodule.fetchJobs"))?,
    };
    let jobs = if jobs == 0 { std::thread::available_parallelism().map_or(1, usize::from) } else { jobs };
    // Trace the requested width even when the queue turns out to be empty.
    fori_core::trace::parallel(jobs);
    if tasks.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if jobs > 64 {
        return Err(Error::unsupported("too many clone workers"));
    }
    for task in &tasks {
        config::set_local(ctx, &task.key, Some(&task.url))?;
        let Some(name) = task.key.strip_prefix(b"submodule.").and_then(|k| k.strip_suffix(b".url")) else { continue };
        if let Some(path) = &task.gitdir {
            let key = [b"submodule.".as_slice(), name, b".gitdir"].concat();
            config::set_local(ctx, &key, Some(path.as_os_str().as_bytes()))?;
        }
        if !quiet {
            let safe = task.url.split(|b| matches!(b, b'?' | b'#')).next().unwrap_or_default();
            eprintln!(
                "Submodule '{}' ({}) registered for path '{}'",
                String::from_utf8_lossy(name),
                String::from_utf8_lossy(&crate::transfer::anonymize(safe)),
                String::from_utf8_lossy(task.path)
            );
        }
    }
    if let Some(message) = missing {
        crate::effects::bootstrap::directory(&ctx.repo.layout.common_dir.join("modules"))?;
        eprintln!("fatal: {message}");
        return Ok(ExitStatus::Failure);
    }
    let mut tasks = tasks.into_iter();
    while !tasks.as_slice().is_empty() {
        let mut done = Vec::new();
        let cwd = &ctx.cwd;
        let overrides = &ctx.overrides;
        if jobs == 1 || tasks.len() == 1 {
            if let Some(task) = tasks.next() {
                done.push(task.run(cwd, overrides, quiet, policy)?);
            }
        } else {
            std::thread::scope(|scope| -> Result<()> {
                let mut workers = Vec::new();
                for task in tasks.by_ref().take(jobs) {
                    workers.push(
                        std::thread::Builder::new()
                            .spawn_scoped(scope, move || task.run(cwd, overrides, quiet, policy))
                            .map_err(|e| Error::io("start clone worker", cwd, e))?,
                    );
                }
                for worker in workers {
                    done.push(worker.join().map_err(|_| Error::invalid("submodule clone worker failed"))??);
                }
                Ok(())
            })?;
        }
        // Publish output in index order and recurse only after siblings
        // have joined, so the same job budget bounds the whole tree.
        for (repo, cwd, url, output, display) in done {
            ctx.out.write_all(&output).map_err(crate::output_error)?;
            let mut child = Context {
                repo,
                cwd,
                out: &mut *ctx.out,
                optional_locks: true,
                overrides: ctx.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            if let Some(mode) = strategy {
                config::set_local(&child, b"submodule.alternateLocation", Some(b"superproject"))?;
                config::set_local(&child, b"submodule.alternateErrorStrategy", Some(mode))?;
                child.repo = Repository::discover_child(&child.cwd, &child.overrides)?;
            }
            let status = populate::<H>(&mut child, &url, quiet, depth + 1, policy, &display, top)?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
    }
    Ok(ExitStatus::Success)
}

struct Job<'a, H: HashKind> {
    gitdir: Option<PathBuf>,
    shallow: bool,
    config: Config,
    key: Vec<u8>,
    url: Vec<u8>,
    dest: PathBuf,
    admin: PathBuf,
    target: Target<H>,
    path: &'a [u8],
    public: PathBuf,
    args: Vec<OsString>,
}

type Completed = (Repository, PathBuf, Vec<u8>, Vec<u8>, PathBuf);
impl<H: HashKind> Job<'_, H> {
    fn run(self, cwd: &Path, overrides: &[OsString], quiet: bool, policy: Policy) -> Result<Completed> {
        let mut output = Vec::new();
        let client =
            Standalone { cwd: cwd.to_owned(), config: self.config, overrides: overrides.to_vec(), out: &mut output };
        let mut child = install::<H>(
            client,
            &self.url,
            (self.dest, self.admin, Some(&self.public)),
            quiet,
            (self.target, &|| Ok(())),
            if self.shallow { Policy { depth: std::num::NonZeroU32::new(1), ..policy } } else { policy },
            self.args,
        )?;
        let checked =
            crate::revision::head::<H>(&child.repo.layout)?.id.ok_or_else(|| Error::invalid("missing child HEAD"))?;
        if !quiet {
            child.line(
                &[b"Submodule path '".as_slice(), self.path, b"': checked out '", checked.hex().as_bytes(), b"'"]
                    .concat(),
            )?;
        }
        Ok((child.repo, child.cwd, self.url, output, self.public))
    }
}

type ParentCheck<'a> = &'a dyn Fn() -> Result<()>;

/// Install one validated child. Callers own protocol and destination checks,
/// parent registration, display paths, and recursion into grandchildren.
pub(crate) fn checkout<'a, H: HashKind>(
    standalone: Standalone<'a>,
    url: &[u8],
    paths: (PathBuf, PathBuf, Option<&Path>),
    quiet: bool,
    target: Option<(fori_core::Id<H>, ParentCheck<'_>)>,
    policy: Policy,
    references: &References,
) -> Result<Context<'a>> {
    let mut args = Vec::new();
    for path in &references.paths {
        args.push("--reference".into());
        args.push(path.as_os_str().to_owned());
    }
    if references.dissociate {
        args.push("--dissociate".into());
    }
    let target: (Target<H>, ParentCheck<'_>) = match target {
        Some((id, verify)) => (Target::Pinned(id, None), verify),
        None => (Target::None, &|| Ok(())),
    };
    install(standalone, url, paths, quiet, target, policy, args)
}

// A recommendation limits the initial clone, not the fetch for a missing pin.
pub(crate) fn fetch_pin<H: HashKind>(
    child: &mut Context<'_>,
    target: fori_core::Id<H>,
    depth: Option<std::num::NonZeroU32>,
    quiet: bool,
    no_fetch: bool,
) -> Result<()> {
    if child.objects::<H>()?.contains(&target)? {
        return Ok(());
    }
    if no_fetch {
        return Err(Error::unsupported("shallow pin requires a separate fetch"));
    }
    let mut args = vec![OsString::from("--no-recurse-submodules")];
    if let Some(depth) = depth {
        args.push(format!("--depth={depth}").into());
    }
    if quiet {
        args.push("--quiet".into());
    }
    let remote = child.repo.config.get("clone.defaultremotename").unwrap_or(b"origin");
    args.extend([OsStr::from_bytes(remote).to_owned(), target.to_string().into()]);
    if crate::fetch::run(child, &args)? != ExitStatus::Success {
        return Err(Error::invalid("Direct fetching of that commit failed."));
    }
    Ok(())
}

enum Target<H: HashKind> {
    None,
    Pinned(fori_core::Id<H>, Option<std::num::NonZeroU32>),
    Remote(Option<Vec<u8>>),
}

fn install<'a, H: HashKind>(
    mut standalone: Standalone<'a>,
    url: &[u8],
    (dest, admin, public): (PathBuf, PathBuf, Option<&Path>),
    quiet: bool,
    (target, check_parent): (Target<H>, ParentCheck<'_>),
    policy: Policy,
    mut args: Vec<OsString>,
) -> Result<Context<'a>> {
    args.extend([OsString::from("--no-checkout"), "--separate-git-dir".into(), admin.clone().into()]);
    if quiet {
        args.push("-q".into());
    }
    if policy.progress {
        args.push("--progress".into());
    }
    if let Some(depth) = policy.depth {
        args.push(format!("--depth={depth}").into());
    }
    if policy.single {
        args.push("--single-branch".into());
    } else if policy.depth.is_some() {
        // Without the explicit negative, clone would infer single-branch from depth.
        args.push("--no-single-branch".into());
    }
    if let Some(refs) = policy.refs {
        args.push("--ref-storage-format".into());
        args.push(match refs {
            fori_repo::RefStorage::Files => "files".into(),
            fori_repo::RefStorage::Reftable => "reftable".into(),
        });
    }
    if let Some(filter) = policy.filter {
        args.push(format!("--filter={filter}").into());
    }
    args.extend(["--".into(), OsStr::from_bytes(url).to_owned(), dest.clone().into()]);
    if super::run_at(&mut standalone, &args, public, true)? != ExitStatus::Success {
        return Err(Error::invalid("submodule clone failed"));
    }
    check_parent()?;
    let dot = dest.join(".git");
    if !dest.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !admin.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !dot.symlink_metadata().is_ok_and(|m| m.is_file())
        || Repository::resolve_child_git_dir(&dest)?.as_ref() != Some(&admin)
    {
        return Err(Error::invalid("unexpected submodule destination"));
    }
    // Nothing from a no-checkout clone belongs beside the gitfile. In
    // particular, a second path must not be overwritten by the forced checkout.
    for entry in std::fs::read_dir(&dest).map_err(|e| Error::io("inspect", &dest, e))? {
        if entry.map_err(|e| Error::io("inspect", &dest, e))?.file_name() != ".git" {
            return Err(Error::invalid("submodule destination changed during clone"));
        }
    }
    let mut child = Context {
        repo: Repository::discover_child(&dest, &standalone.overrides)?,
        cwd: dest.clone(),
        out: standalone.out,
        optional_locks: true,
        overrides: standalone.overrides,
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    if child.repo.layout.git_dir != admin
        || child.repo.layout.format != H::FORMAT
        || child.repo.layout.worktree.as_ref() != Some(&dest)
    {
        return Err(Error::invalid("unexpected submodule repository"));
    }
    let resolve = |repo: &Repository, name: &[u8]| {
        crate::revision::refs::<H>(&repo.layout)?.resolve(fori_refs::RefName::qualified(name)?)
    };
    let mut tracking = None;
    let id = match &target {
        Target::None => {
            crate::effects::gitlink::relativize(&child.repo)?;
            return Ok(child);
        }
        Target::Pinned(id, _) => *id,
        Target::Remote(None) => crate::revision::head::<H>(&child.repo.layout)?
            .id
            .ok_or_else(|| Error::invalid("unborn submodule remote HEAD"))?,
        Target::Remote(Some(branch)) => {
            let remote = child.repo.config.get("clone.defaultremotename").unwrap_or(b"origin");
            let name = [b"refs/remotes/".as_slice(), remote, b"/", branch].concat();
            let expected = resolve(&child.repo, &name)?;
            let id = expected.id.ok_or_else(|| Error::invalid("submodule remote branch not found"))?;
            tracking = Some((name, expected));
            id
        }
    };
    let checkout = crate::submodule::InitialCheckout::<H>::cloned(&child.repo)?;
    crate::effects::gitlink::relativize(&child.repo)?;
    let current = Repository::discover_child(&child.cwd, &child.overrides)?;
    let checkout = checkout.linked(&child.repo, &current)?;
    if let Target::Pinned(_, fetch_depth) = target
        && public.is_some()
        && policy.depth.is_some()
    {
        checkout.check(&child.repo)?;
        fetch_pin(&mut child, id, fetch_depth, quiet, false)?;
    }
    let verify = |repo: &Repository| {
        check_parent()?;
        checkout.check(repo)?;
        if let Some((name, expected)) = &tracking
            && resolve(repo, name)? != *expected
        {
            return Err(Error::invalid("remote submodule branch changed before checkout"));
        }
        Ok(())
    };
    verify(&child.repo)?;
    let hex = id.hex();
    if switch::checkout_reconnected(&mut child, switch::Reconnected::Detached(hex.as_bytes()), &verify)?
        != ExitStatus::Success
    {
        return Err(Error::invalid("submodule checkout failed"));
    }
    if public.is_none() {
        check_parent()?;
        checkout.check_result(&child.repo, id)?;
    }
    Ok(child)
}
