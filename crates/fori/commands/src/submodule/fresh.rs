//! Local, explicitly permitted clone targets. Inspect every destination and
//! source tree (including grandchildren) before the first registration.
use super::{mapping, url};
use crate::{Context, ExitStatus, clone, rev_parse, revision, stage, transfer};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256};
use fori_repo::{Config, Repository};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) struct Fresh<H: HashKind> {
    path: Vec<u8>,
    name: Vec<u8>,
    source: Vec<u8>,
    dir: PathBuf,
    admin: PathBuf,
    target: Id<H>,
    nested: Vec<Self>,
    config: Config,
}

fn destination(root: &Path, common: &Path, path: &[u8], name: &[u8]) -> Result<(PathBuf, PathBuf)> {
    let dir = mapping::directory(root, path)?;
    if dir.exists() && fs::read_dir(&dir).map_err(|e| Error::io("inspect", &dir, e))?.next().is_some() {
        return Err(Error::unsupported("nonempty submodule destination"));
    }
    let modules = mapping::directory(common, b"modules")?;
    let admin = mapping::directory(&modules, name)?;
    for part in admin.ancestors().skip(1).take_while(|p| *p != modules) {
        if part.join("HEAD").symlink_metadata().is_ok() {
            return Err(Error::invalid("overlapping submodule repositories"));
        }
    }
    if admin.exists() {
        return Err(Error::unsupported("reconnect existing submodule"));
    }
    Ok((dir, admin))
}

pub(super) struct Request<'a, H: HashKind> {
    pub(super) path: &'a [u8],
    pub(super) name: &'a [u8],
    pub(super) source: &'a [u8],
    pub(super) target: Id<H>,
}

impl<H: HashKind> Fresh<H> {
    pub(super) fn prepare(ctx: &Context<'_>, request: Request<'_, H>, recursive: bool) -> Result<Self> {
        if rev_parse::LOCAL_ENV.split(|&c| c == b'\n').any(|k| {
            !matches!(k, b"" | b"GIT_CONFIG_PARAMETERS" | b"GIT_CONFIG_COUNT" | b"GIT_PREFIX")
                && std::env::var_os(OsStr::from_bytes(k)).is_some()
        }) || std::env::var_os("GIT_OBJECT_STORAGE_FORMAT").is_some()
            || std::env::var_os("GIT_DEFAULT_OBJECT_STORAGE_FORMAT").is_some()
            || ctx.repo.config.raw("extensions.submodulepathconfig").is_some()
            || ctx.repo.config.raw("submodule.alternatelocation").is_some()
        {
            return Err(Error::unsupported("submodule clone configuration"));
        }
        let name = std::str::from_utf8(request.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
        if ctx.repo.config.raw(&format!("submodule.{name}.gitdir")).is_some() {
            return Err(Error::unsupported("configured submodule gitdir"));
        }
        let mut budget = 1_000_000usize;
        Self::inspect(
            ctx,
            ctx.root()?,
            &ctx.repo.layout.common_dir,
            request,
            if recursive { Some(0) } else { None },
            &mut budget,
        )
    }

    fn inspect(
        ctx: &Context<'_>,
        root: &Path,
        common: &Path,
        request: Request<'_, H>,
        depth: Option<u8>,
        budget: &mut usize,
    ) -> Result<Self> {
        let Request { path, name, source, target } = request;
        if depth.is_some_and(|n| n >= 32) {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let (dir, admin) = destination(root, common, path, name)?;
        let config = Config::standalone(&ctx.cwd, &ctx.overrides)?;
        if !source.starts_with(b"/")
            || source.iter().any(u8::is_ascii_control)
            || !matches!(fori_net::endpoint::Endpoint::parse(source), Ok(fori_net::endpoint::Endpoint::Local(_)))
            || transfer::config::fetch_url(&config, None, Some(source))? != source
            || !transfer::allowed(&config, "file", false)?
        {
            return Err(Error::unsupported("submodule requires explicitly allowed local transport"));
        }
        let src = Path::new(OsStr::from_bytes(source));
        let Some(git) = Repository::resolve_child_git_dir(src)? else {
            return Err(Error::unsupported("non-worktree submodule source"));
        };
        let repo = Repository::discover_child(src, &ctx.overrides)?;
        if repo.layout.format != H::FORMAT
            || repo.layout.git_dir != git
            || git != repo.layout.common_dir
            || repo.layout.objects_dir != git.join("objects")
            || repo.layout.partial_clone.is_some()
            || !repo.layout.alternates.is_empty()
            || git.join("shallow").exists()
            || git.join("objects/info/alternates").exists()
            || config.raw("core.hookspath").is_some()
            || config.raw("init.templatedir").is_some()
            || config.raw("init.defaultobjectstorageformat").is_some()
            || repo.config.entries().any(|(_, k, _)| k.starts_with(b"uploadpack.") || k == b"transfer.hiderefs")
        {
            return Err(Error::unsupported("submodule source layout or configuration"));
        }
        let mut sink = io::sink();
        let child = Context {
            repo,
            cwd: src.to_owned(),
            out: &mut sink,
            overrides: ctx.overrides.clone(),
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
                let plan = Self::inspect(
                    ctx,
                    &dir,
                    &admin,
                    Request { path: &path, name: module.name, source: &source, target: id },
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
            source: source.to_vec(),
            dir,
            admin,
            target,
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
        if others.iter().any(|o| overlaps(&self.name, &o.name) || overlaps(&self.path, &o.path)) {
            return Err(Error::invalid("overlapping submodule destinations"));
        }
        Ok(())
    }

    pub(super) fn install(self, ctx: &mut Context<'_>, quiet: bool, checkout: bool, top: &Path) -> Result<()> {
        if destination(ctx.root()?, &ctx.repo.layout.common_dir, &self.path, &self.name)?
            != (self.dir.clone(), self.admin.clone())
        {
            return Err(Error::invalid("submodule destination changed"));
        }
        let mut child = clone::modules::checkout(
            ctx,
            self.config,
            &self.source,
            self.dir.clone(),
            self.admin,
            quiet,
            checkout.then_some(self.target),
        )?;
        if !checkout {
            return Ok(());
        }
        if !quiet {
            child.line(
                &[
                    b"Submodule path '".as_slice(),
                    &rev_parse::relative(top, &self.dir),
                    b"': checked out '",
                    self.target.hex().as_bytes(),
                    b"'",
                ]
                .concat(),
            )?;
        }
        if !self.nested.is_empty() {
            let mut listing = super::status::Listing { quiet, ..Default::default() };
            child.cwd = top.to_owned();
            super::execute::<H>(&child, super::Operation::Init, &mut listing, &[], 0)?;
            child.cwd = self.dir;
            for nested in self.nested {
                nested.install(&mut child, quiet, true, top)?;
            }
        }
        Ok(())
    }
}

pub(super) fn helper(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut path, mut name, mut raw, mut quiet) = (None, None, None, false);
    let mut args = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--path" => path = args.next(),
            b"--name" => name = args.next(),
            b"--url" => raw = args.next(),
            b"--quiet" | b"-q" => quiet = true,
            b"--require-init" => (),
            _ => return Err(Error::unsupported("submodule helper clone option")),
        }
    }
    let (Some(path), Some(name), Some(raw)) = (path, name, raw) else {
        return Err(Error::unsupported("submodule helper clone arguments"));
    };
    match ctx.repo.layout.format {
        Format::Sha1 => helper_clone::<Sha1>(ctx, path, name, raw, quiet),
        Format::Sha256 => helper_clone::<Sha256>(ctx, path, name, raw, quiet),
    }
}
fn helper_clone<H: HashKind>(
    ctx: &mut Context<'_>,
    path: &[u8],
    name: &[u8],
    raw: &[u8],
    quiet: bool,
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
    let plan = Fresh::prepare(ctx, Request { path, name, source: raw, target: entry.id }, false)?;
    plan.install(ctx, quiet, false, &ctx.cwd.clone())?;
    Ok(ExitStatus::Success)
}
