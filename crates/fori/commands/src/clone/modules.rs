//! Only follow gitlinks from the checked out index. In particular, an
//! arbitrary path or update command in .gitmodules is never executed.
use crate::{Context, ExitStatus, Standalone, config, stage::Snapshot, switch};
use fori_core::{Error, FileMode, HashKind, Lock, RepoPath, Result};
use fori_repo::{Config, Repository, Scope, Source};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn relative(from: &Path, to: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for parent in from.ancestors() {
        if let Ok(rest) = to.strip_prefix(parent) {
            return prefix.join(rest);
        }
        prefix.push("..");
    }
    to.to_owned()
}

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
    RepoPath::new(path)?;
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

pub(super) fn populate<H: HashKind>(ctx: &mut Context<'_>, base: &[u8], quiet: bool, depth: usize) -> Result<()> {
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
    for link in links {
        let name = cfg
            .entries()
            .find_map(|(_, k, v)| {
                if v != Some(link.path) {
                    return None;
                }
                k.strip_prefix(b"submodule.")?.strip_suffix(b".path")
            })
            .ok_or_else(|| Error::invalid("missing submodule mapping"))?;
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
        let url = resolve(base, raw)?;
        let dest = destination(ctx.root()?, link.path)?;
        let modules = ctx.repo.layout.common_dir.join("modules");
        if modules.is_symlink() {
            return Err(Error::invalid("symbolic submodule directory"));
        }
        let admin = destination(&modules, name)?;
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
        config::set_local(ctx, &key, Some(&url))?;
        let mut child = checkout::<H>(ctx, config, &url, dest, admin, quiet, Some(link.id))?;
        if !quiet {
            child.line(
                &[b"Submodule path '".as_slice(), link.path, b"': checked out '", link.id.hex().as_bytes(), b"'"]
                    .concat(),
            )?;
        }
        populate::<H>(&mut child, &url, quiet, depth + 1)?;
    }
    Ok(())
}

/// Install one validated child. Callers own protocol and destination checks,
/// parent registration, display paths, and recursion into grandchildren.
pub(crate) fn checkout<'a, H: HashKind>(
    ctx: &'a mut Context<'_>,
    config: Config,
    url: &[u8],
    dest: PathBuf,
    admin: PathBuf,
    quiet: bool,
    target: Option<fori_core::Id<H>>,
) -> Result<Context<'a>> {
    let mut args: Vec<OsString> = vec!["--no-checkout".into(), "--separate-git-dir".into(), admin.clone().into()];
    if quiet {
        args.push("-q".into());
    }
    args.extend(["--".into(), OsStr::from_bytes(url).to_owned(), dest.clone().into()]);
    let mut standalone =
        Standalone { cwd: ctx.cwd.clone(), config, overrides: ctx.overrides.clone(), out: &mut *ctx.out };
    if super::run(&mut standalone, &args)? != ExitStatus::Success {
        return Err(Error::invalid("submodule clone failed"));
    }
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
        repo: Repository::discover_child(&dest, &ctx.overrides)?,
        cwd: dest.clone(),
        out: &mut *ctx.out,
        optional_locks: true,
        overrides: ctx.overrides.clone(),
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
    config::set_local(&child, b"core.worktree", Some(relative(&admin, &dest).as_os_str().as_bytes()))?;
    let mut lock = Lock::take(&dot, FileMode::Normal)?;
    if !dot.symlink_metadata().map_err(|e| Error::io("inspect", &dot, e))?.is_file()
        || Repository::resolve_child_git_dir(&dest)?.as_ref() != Some(&admin)
    {
        return Err(Error::invalid("submodule gitfile changed"));
    }
    lock.write_all(&[b"gitdir: ".as_slice(), relative(&dest, &admin).as_os_str().as_bytes(), b"\n"].concat())
        .map_err(|e| Error::io("write", &dot, e))?;
    lock.commit()?;
    let Some(target) = target else { return Ok(child) };
    if switch::checkout(
        &mut child,
        &["-q".into(), "-f".into(), "--no-recurse-submodules".into(), "--detach".into(), target.to_string().into()],
    )? != ExitStatus::Success
    {
        return Err(Error::invalid("submodule checkout failed"));
    }
    Ok(child)
}
