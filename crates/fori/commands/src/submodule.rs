//! Resolve paths from the superproject index, not from an untrusted manifest.
mod foreach;
mod mapping;
use crate::{Context, ExitStatus, output_error, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    match args {
        [action, rest @ ..] if action == "foreach" => return foreach::run(ctx, rest, false),
        [flag, action, rest @ ..] if (flag == "--quiet" || flag == "-q") && action == "foreach" => {
            return foreach::run(ctx, rest, true);
        }
        _ => (),
    }
    let mut init = false;
    let mut quiet = false;
    let mut cached = false;
    let mut action = false;
    let mut options = true;
    let mut paths = Vec::new();
    for arg in args {
        match arg.as_bytes() {
            b"--" if options => options = false,
            b"init" if options && !action => {
                init = true;
                action = true;
            }
            b"status" if options && !action => action = true,
            b"-q" | b"--quiet" if options => quiet = true,
            b"--cached" if options => cached = true,
            v if options && (!action || v.starts_with(b"-")) => {
                return Err(Error::unsupported("submodule command or option"));
            }
            path => {
                mapping::validate(path)?;
                paths.push(path);
            }
        }
    }
    if init && cached {
        return Ok(ExitStatus::Usage);
    }
    if !ctx.repo.layout.prefix.is_empty() || ctx.repo.config.raw("submodule.active").is_some() {
        return Err(Error::unsupported("submodule prefix or active pathspec"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, init, quiet, &paths),
        Format::Sha256 => execute::<Sha256>(ctx, init, quiet, &paths),
    }
}

pub(crate) fn helper(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [action, name] = args
        && action == "gitdir"
    {
        mapping::validate(name.as_bytes())?;
        let layout = &ctx.repo.layout;
        let Some(name) = name.to_str() else { return Err(Error::unsupported("non-UTF-8 module name")) };
        let key = format!("submodule.{name}.gitdir");
        if ctx.repo.config.raw(&key).is_some() || ctx.repo.config.raw("extensions.submodulepathconfig").is_some() {
            return Err(Error::unsupported("configured submodule gitdir"));
        }
        let path = layout.common_dir.join("modules").join(name);
        let relative = path.strip_prefix(ctx.root()?).unwrap_or(&path);
        ctx.out.write_all(relative.as_os_str().as_bytes()).map_err(output_error)?;
        ctx.out.write_all(b"\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if args.first().is_some_and(|a| a == "init" || a == "status" || a == "foreach") {
        return run(ctx, args);
    }
    Err(Error::unsupported("submodule helper"))
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, init: bool, quiet: bool, paths: &[&[u8]]) -> Result<ExitStatus> {
    let root = ctx.root()?;
    let image = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let cfg = mapping::read(root)?;
    if cfg.is_none() && image.index.cursor().get(b".gitmodules", 0)?.is_some() {
        return Err(Error::unsupported("index-only .gitmodules"));
    }
    let cfg = cfg.unwrap_or_default();
    let mappings = mapping::by_path(&cfg)?;
    let mut links = Vec::new();
    for slot in image.index.slots() {
        let entry = image.index.entry(slot)?;
        if entry.mode == 0o040000 {
            return Err(Error::unsupported("sparse submodule index"));
        }
        if entry.mode != 0o160000 || (!paths.is_empty() && !paths.contains(&entry.path)) {
            continue;
        }
        if entry.stage != 0 {
            return Err(Error::unsupported("unmerged submodule"));
        }
        let Some(module) = mappings.get(entry.path) else {
            return Err(Error::invalid(format!(
                "no submodule mapping found in .gitmodules for path '{}'",
                String::from_utf8_lossy(entry.path)
            )));
        };
        let dir = mapping::directory(root, entry.path)?;
        let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
        let key = format!("submodule.{name}");
        let known = ctx.repo.config.raw(&format!("{key}.url")).is_some();
        let active = ctx.repo.config.boolean(&format!("{key}.active"), known)?;
        if init && !known {
            let url = module.url.ok_or_else(|| Error::invalid("missing submodule URL"))?;
            if url.starts_with(b"./") || url.starts_with(b"../") {
                return Err(Error::unsupported("relative submodule URL"));
            }
        }
        if !init && active {
            let dot = dir.join(".git");
            match dot.symlink_metadata() {
                Ok(meta) if meta.is_symlink() => return Err(Error::invalid("symbolic link at submodule gitdir")),
                Ok(_) => return Err(Error::unsupported("populated submodule status")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(Error::io("inspect submodule", dot, e)),
            }
        }
        links.push((entry, module, key, active, known));
    }
    if paths.iter().any(|path| !links.iter().any(|(entry, ..)| entry.path == *path)) {
        return Err(Error::unsupported("submodule pathspec"));
    }
    for (entry, module, key, active, known) in links {
        if init {
            if !active {
                crate::config::set_local(ctx, format!("{key}.active").as_bytes(), Some(b"true"))?;
            }
            if !known {
                crate::config::set_local(ctx, format!("{key}.url").as_bytes(), module.url)?;
                if !quiet {
                    let _ = writeln!(
                        io::stderr(),
                        "Submodule '{}' ({}) registered for path '{}'",
                        String::from_utf8_lossy(module.name),
                        String::from_utf8_lossy(module.url.unwrap_or_default()),
                        String::from_utf8_lossy(entry.path)
                    );
                }
            }
            let update = format!("{key}.update");
            if module.update.is_some() && ctx.repo.config.raw(&update).is_none() {
                crate::config::set_local(ctx, update.as_bytes(), module.update)?;
            }
        } else if !quiet {
            write!(ctx.out, "-{} ", entry.id).map_err(output_error)?;
            ctx.out.write_all(entry.path).map_err(output_error)?;
            ctx.out.write_all(b"\n").map_err(output_error)?;
        }
    }
    Ok(ExitStatus::Success)
}
