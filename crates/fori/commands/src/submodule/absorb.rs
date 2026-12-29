//! Migrate embedded repositories only after validating the entire selection.
use super::children::{Check, Child};
use super::{Selection, foreach, mapping, sync};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    effects::{absorb::Prepared, gitlink::Relink, registration},
    rev_parse, sparse_checkout,
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    ffi::OsString,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

struct Migration {
    source: PathBuf,
    target: PathBuf,
    config: Vec<u8>,
    replacement: Vec<u8>,
    display: Vec<u8>,
    nested: Option<Relink>,
}

pub(super) fn run(ctx: &Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (prefix, args) = match args {
        [arg, rest @ ..] if let Some(value) = arg.as_bytes().strip_prefix(b"--super-prefix=") => {
            let path = value.strip_suffix(b"/").ok_or_else(|| Error::invalid("invalid submodule prefix"))?;
            mapping::validate(path)?;
            (value, rest)
        }
        _ => (b"".as_slice(), args),
    };
    let Some(mut plan) = check(ctx, args)? else { return Ok(ExitStatus::Failure) };
    if !prefix.is_empty() {
        for entry in &mut plan.0 {
            entry.display.splice(..0, prefix.iter().copied());
        }
    }
    plan.apply()?;
    Ok(ExitStatus::Success)
}

pub(crate) struct Plan(Vec<Migration>);

pub(super) fn check(ctx: &Context<'_>, args: &[OsString]) -> Result<Option<Plan>> {
    let paths = match args {
        [dash, paths @ ..] if dash == "--" => paths,
        _ if args.iter().any(|a| a.as_bytes().starts_with(b"-")) => {
            return Err(Error::unsupported("absorbgitdirs option"));
        }
        _ => args,
    };
    let mut plan = Vec::new();
    let matched = match ctx.repo.layout.format {
        Format::Sha1 => visit::<Sha1>(ctx, paths, ctx.root()?, &mut plan, 0)?,
        Format::Sha256 => visit::<Sha256>(ctx, paths, ctx.root()?, &mut plan, 0)?,
    };
    Ok(matched.then_some(Plan(plan)))
}

impl Plan {
    pub(super) fn deinit_target(&self) -> Result<(&Path, &[u8])> {
        let [migration] = self.0.as_slice() else {
            return Err(Error::unsupported("deinit requires one embedded repository"));
        };
        if migration.nested.is_some() {
            return Err(Error::unsupported("deinit nested embedded repository"));
        }
        Ok((&migration.target, &migration.replacement))
    }

    pub(crate) fn apply(self) -> Result<()> {
        let ready = self.0.into_iter().map(Migration::prepare).collect::<Result<Vec<_>>>()?;
        for (migration, nested) in ready {
            migration.publish()?;
            if let Some(nested) = nested {
                nested.publish()?;
            }
        }
        Ok(())
    }
}

// Only an independently verified indexed leaf can have a live backlink.
fn retained<H: HashKind>(ctx: &Context<'_>, source: &Path, depth: u8, connected: Option<&Path>) -> Result<()> {
    let modules = source.join("modules");
    match modules.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("inspect", &modules, e)),
        Ok(m) if m.is_dir() && depth < 32 => (),
        _ => return Err(Error::unsupported("redirected or deeply nested submodule storage")),
    }
    let children = fs::read_dir(&modules).map_err(|e| Error::io("read", &modules, e))?;
    for item in children {
        let item = item.map_err(|e| Error::io("inspect", &modules, e))?;
        let dir = mapping::directory(&modules, item.file_name().as_bytes())?;
        for file in ["config", "HEAD", "objects", "objects/info", "objects/pack"] {
            if dir.join(file).is_symlink() {
                return Err(Error::unsupported("redirected retained submodule"));
            }
        }
        if !dir.join("HEAD").is_file() {
            return Err(Error::unsupported("grouped submodule storage"));
        }
        let child = fori_repo::Repository::discover_absorbed(&dir, &ctx.overrides)?;
        if child.layout.format != H::FORMAT
            || child.config.raw("core.worktree").is_some() && Some(dir.as_path()) != connected
            || child.config.raw("extensions.worktreeconfig").is_some()
            || !child.layout.alternates.is_empty()
            || ["worktrees", "objects/info/alternates", "config.lock", "index.lock", "HEAD.lock"]
                .iter()
                .any(|p| dir.join(p).symlink_metadata().is_ok())
        {
            return Err(Error::unsupported("relocating connected or shared submodule storage"));
        }
        retained::<H>(ctx, &dir, depth + 1, None)?;
    }
    Ok(())
}

fn visit<H: HashKind>(
    ctx: &Context<'_>,
    paths: &[OsString],
    top: &Path,
    plan: &mut Vec<Migration>,
    depth: u8,
) -> Result<bool> {
    if depth >= 32 {
        return Err(Error::invalid("submodule recursion too deep"));
    }
    let root = ctx.root()?;
    let layout = &ctx.repo.layout;
    if ctx.repo.config.raw("extensions.submodulepathconfig").is_some() {
        return Err(Error::unsupported("configured submodule layout"));
    }
    if layout.git_dir != layout.common_dir {
        let admin = &layout.git_dir;
        let dot = root.join(".git");
        if admin.parent() != Some(layout.common_dir.join("worktrees").as_path())
            || registration::linked_dir(root)? != *admin
            || registration::link_data(&admin.join("commondir"))?.as_deref() != Some(b"../..")
            || registration::link_data(&admin.join("gitdir"))?
                .is_none_or(|back| back != dot.as_os_str().as_bytes() && back != rev_parse::relative(admin, &dot))
        {
            return Err(Error::invalid("unverified linked submodule parent"));
        }
    }
    let (snapshot, _) = sparse_checkout::read_expanded::<H>(ctx)?;
    let manifest = mapping::load(ctx, &snapshot)?;
    let modules = mapping::by_path(&manifest)?;
    let mut selection = Selection::new(ctx, paths)?;
    for slot in snapshot.index.slots() {
        let entry = snapshot.index.entry(slot)?;
        if !selection.selected(entry.path)? || entry.mode != 0o160000 {
            continue;
        }
        if entry.stage != 0 {
            return Err(Error::unsupported("absorb unmerged submodule"));
        }
        let dir = mapping::directory(root, entry.path)?;
        let source = dir.join(".git");
        let Some(module) = modules.get(entry.path) else {
            if !source.exists() {
                continue;
            }
            return Err(Error::invalid(format!(
                "could not lookup name for submodule '{}'",
                String::from_utf8_lossy(entry.path)
            )));
        };
        if foreach::populated(&ctx.repo, root, entry.path, module.name)?.is_none() {
            continue;
        }
        let session = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::Exclusive)?;
        if source.is_file() {
            let mut sink = io::sink();
            let child = session.context(dir, &mut sink);
            visit::<H>(&child, &[], top, plan, depth + 1)?;
            continue;
        }
        let repo = session.repo;
        if source != repo.layout.git_dir
            || source.join("objects/info/alternates").exists()
            || source.join("commondir").exists()
        {
            return Err(Error::unsupported("relocating nested or shared repository storage"));
        }
        if source.join("worktrees").exists() {
            return Err(Error::invalid(format!(
                "relocate_gitdir for submodule '{}' with more than one worktree not supported",
                String::from_utf8_lossy(entry.path)
            )));
        }
        let child = crate::stage::Snapshot::<H>::read(&repo.layout.index_file)?;
        let mut sink = io::sink();
        let parent = super::children::context(repo, dir.clone(), &ctx.overrides, &mut sink);
        let base = mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
        let target = mapping::directory(&base, module.name)?;
        let mut nested = None;
        let mut connected = None;
        for slot in child.index.slots() {
            let link = child.index.entry(slot)?;
            if link.mode == 0o040000 || link.stage != 0 {
                return Err(Error::unsupported("sparse or unmerged nested index"));
            }
            if link.mode != 0o160000 {
                continue;
            }
            if nested.is_some() || parent.repo.config.raw("extensions.submodulepathconfig").is_some() {
                return Err(Error::unsupported("multiple or configured nested repositories"));
            }
            let manifest = mapping::load_from(None, &child, || parent.objects::<H>())?;
            let mappings = mapping::by_path(&manifest)?;
            let name = mappings.get(link.path).ok_or_else(|| Error::unsupported("unmapped nested submodule"))?.name;
            let root = foreach::populated(&parent.repo, &dir, link.path, name)?
                .ok_or_else(|| Error::unsupported("unpopulated nested submodule"))?;
            let leaf = Child::open(&root, H::FORMAT, &ctx.overrides, Check::Exclusive)?.repo;
            let admin = mapping::directory(&source.join("modules"), name)?;
            if name.contains(&b'/')
                || leaf.layout.git_dir != admin
                || leaf.config.all("core.worktree").count() != 1
                || !admin.join("modules").symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(Error::unsupported("non-leaf nested submodule storage"));
            }
            nested =
                Some(Relink::prepare(&leaf, root, target.join("modules").join(std::ffi::OsStr::from_bytes(name)))?);
            connected = Some(admin);
        }
        retained::<H>(ctx, &source, depth, connected.as_deref())?;
        if target.exists()
            || target.ancestors().take_while(|p| *p != base).any(|p| p.join("HEAD").exists())
            || plan.iter().any(|m| m.target.starts_with(&target) || target.starts_with(&m.target))
        {
            return Err(Error::invalid("overlapping submodule repository storage"));
        }
        let key = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
        if ctx.repo.config.raw(&format!("submodule.{key}.gitdir")).is_some() {
            return Err(Error::unsupported("configured submodule gitdir"));
        }
        let file = source.join("config");
        let (config, _) = sync::read(&file)?;
        let worktree = rev_parse::relative(&target, &dir);
        let request = Request::Pair {
            key: b"core.worktree",
            value: Some(&worktree),
            matcher: Matcher::Any,
            all: false,
            append: false,
        };
        let mut replacement = Vec::new();
        if config::edit::rewrite(&config, request, &mut replacement)? != Outcome::Changed {
            return Err(Error::invalid("multiple core.worktree values"));
        }
        plan.push(Migration { source, target, config, replacement, display: rev_parse::relative(top, &dir), nested });
    }
    selection.matched(paths)
}

impl Migration {
    fn prepare(self) -> Result<(Prepared, Option<Relink>)> {
        Ok((Prepared::prepare(self.source, self.target, self.config, self.replacement, self.display)?, self.nested))
    }
}
