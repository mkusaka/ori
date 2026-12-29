//! Migrate embedded repositories only after validating the entire selection.
use super::{Selection, foreach, mapping, sync};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    output_error, rev_parse, sparse_checkout,
};
use fori_core::{Error, FileMode, Format, HashKind, Lock, Result, Sha1, Sha256, TempFile};
use fori_repo::Repository;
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
    let ready = plan.into_iter().map(Migration::prepare).collect::<Result<Vec<_>>>()?;
    for (migration, gitfile, guard) in ready {
        migration.apply(gitfile, guard)?;
    }
    Ok(ExitStatus::Success)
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
        let repo = Repository::discover_child(&dir, &ctx.overrides)?;
        if repo.layout.worktree.as_deref() != Some(&dir)
            || repo.layout.common_dir != repo.layout.git_dir
            || repo.layout.format != H::FORMAT
            || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&repo.layout.git_dir)
        {
            return Err(Error::invalid("unexpected submodule repository"));
        }
        if source.is_file() {
            let mut sink = io::sink();
            let child = Context {
                repo,
                cwd: dir,
                out: &mut sink,
                optional_locks: false,
                overrides: ctx.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            visit::<H>(&child, &[], top, plan, depth + 1)?;
            continue;
        }
        if source != repo.layout.git_dir
            || source.join("modules").exists()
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
