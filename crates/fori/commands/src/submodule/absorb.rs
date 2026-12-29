//! Migrate embedded repositories only after validating the entire selection.
use super::children::{Check, Child};
use super::{Selection, foreach, mapping, sync};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    output_error, rev_parse, sparse_checkout,
};
use fori_core::{Error, FileMode, Format, HashKind, Lock, Result, Sha1, Sha256, TempFile};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

struct Migration {
    source: PathBuf,
    target: PathBuf,
    config: Vec<u8>,
    replacement: Vec<u8>,
    display: Vec<u8>,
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
    let mut plan = check(ctx, args)?;
    if !prefix.is_empty() {
        for entry in &mut plan.0 {
            entry.display.splice(..0, prefix.iter().copied());
        }
    }
    plan.apply()?;
    Ok(ExitStatus::Success)
}

pub(crate) struct Plan(Vec<Migration>);

pub(super) fn check(ctx: &Context<'_>, args: &[OsString]) -> Result<Plan> {
    let paths = match args {
        [dash, paths @ ..] if dash == "--" => paths,
        _ if args.iter().any(|a| a.as_bytes().starts_with(b"-")) => {
            return Err(Error::unsupported("absorbgitdirs option"));
        }
        _ => args,
    };
    let mut plan = Vec::new();
    match ctx.repo.layout.format {
        Format::Sha1 => visit::<Sha1>(ctx, paths, ctx.root()?, &mut plan, 0)?,
        Format::Sha256 => visit::<Sha256>(ctx, paths, ctx.root()?, &mut plan, 0)?,
    }
    Ok(Plan(plan))
}

impl Plan {
    pub(crate) fn apply(self) -> Result<()> {
        let ready = self.0.into_iter().map(Migration::prepare).collect::<Result<Vec<_>>>()?;
        for (migration, gitfile, guard) in ready {
            migration.apply(gitfile, guard)?;
        }
        Ok(())
    }
}

// Retained descendants can move with their owner only when there is no
// checked-out worktree, alternate store or other backlink to update. Never
// use a retained child's config to locate its worktree.
fn retained<H: HashKind>(ctx: &Context<'_>, source: &Path, depth: u8) -> Result<()> {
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
            || child.config.raw("core.worktree").is_some()
            || child.config.raw("extensions.worktreeconfig").is_some()
            || !child.layout.alternates.is_empty()
            || ["worktrees", "objects/info/alternates", "config.lock", "index.lock", "HEAD.lock"]
                .iter()
                .any(|p| dir.join(p).symlink_metadata().is_ok())
        {
            return Err(Error::unsupported("relocating connected or shared submodule storage"));
        }
        retained::<H>(ctx, &dir, depth + 1)?;
    }
    Ok(())
}

fn visit<H: HashKind>(
    ctx: &Context<'_>,
    paths: &[OsString],
    top: &Path,
    plan: &mut Vec<Migration>,
    depth: u8,
) -> Result<()> {
    if depth >= 32 {
        return Err(Error::invalid("submodule recursion too deep"));
    }
    if ctx.repo.layout.git_dir != ctx.repo.layout.common_dir
        || ctx.repo.config.raw("extensions.submodulepathconfig").is_some()
    {
        return Err(Error::unsupported("non-default submodule layout"));
    }
    let root = ctx.root()?;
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
        for slot in child.index.slots() {
            if matches!(child.index.entry(slot)?.mode, 0o160000 | 0o040000) {
                return Err(Error::unsupported("absorb embedded nested repository"));
            }
        }
        retained::<H>(ctx, &source, depth)?;
        let base = mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
        let target = mapping::directory(&base, module.name)?;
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
        plan.push(Migration { source, target, config, replacement, display: rev_parse::relative(top, &dir) });
    }
    selection.finish()
}

impl Migration {
    fn prepare(self) -> Result<(Self, TempFile, Lock)> {
        let file = self.source.join("config");
        let guard = Lock::take(&file, FileMode::Private)?;
        if sync::read(&file)?.0 != self.config {
            return Err(Error::invalid("submodule config changed before migration"));
        }
        let dir = self.source.parent().ok_or_else(|| Error::invalid("missing submodule parent"))?;
        let mut gitfile = TempFile::new(dir, FileMode::Normal)?;
        gitfile
            .write_all(b"gitdir: ")
            .and_then(|()| gitfile.write_all(&rev_parse::relative(dir, &self.target)))
            .and_then(|()| gitfile.write_all(b"\n"))
            .map_err(|e| Error::io("write", &self.source, e))?;
        Ok((self, gitfile, guard))
    }

    fn apply(self, gitfile: TempFile, guard: Lock) -> Result<()> {
        let parent = self.target.parent().ok_or_else(|| Error::invalid("missing modules parent"))?;
        fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
        let mut stderr = io::stderr().lock();
        for part in [
            b"Migrating git directory of '".as_slice(),
            &self.display,
            b"' from\n'",
            self.source.as_os_str().as_bytes(),
            b"' to\n'",
            self.target.as_os_str().as_bytes(),
            b"'\n",
        ] {
            stderr.write_all(part).map_err(output_error)?;
        }
        // The source lock owns a path inside the directory being moved.
        drop(guard);
        renameat_with(CWD, &self.source, CWD, &self.target, RenameFlags::NOREPLACE)
            .map_err(|e| Error::io("relocate", &self.source, e.into()))?;
        gitfile.persist_new(&self.source)?;
        let file = self.target.join("config");
        let mut lock = Lock::take(&file, FileMode::Private)?;
        let (bytes, mode) = sync::read(&file)?;
        if bytes != self.config {
            return Err(Error::invalid("submodule config changed during migration"));
        }
        lock.write_all(&self.replacement).map_err(|e| Error::io("write", &file, e))?;
        lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", &file, e))?;
        lock.commit()
    }
}
