//! Manifest-only edits never stage the edited file. A URL change also
//! synchronizes the superproject registration when the module is active.
use super::mapping;
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    effects::submodule::Manifest,
    output_error,
    prune_packed::Stamp,
};
use fori_core::{Error, Result};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(super) fn run(
    ctx: &mut Context<'_>,
    args: &[OsString],
    url: bool,
    mut quiet: bool,
    helper: bool,
) -> Result<ExitStatus> {
    let mut args = args.iter();
    let mut flags = true;
    let mut default = false;
    let mut branch = None;
    let mut values = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-q" | b"--quiet" if flags => quiet = true,
            b"-d" | b"--default" if flags && !url => default = true,
            b"-b" | b"--branch" if flags && !url => {
                let Some(value) = args.next().filter(|v| helper || !v.is_empty()) else {
                    return super::options::usage();
                };
                branch = Some(value.as_bytes());
            }
            arg if flags && !url && arg.starts_with(b"--branch=") => branch = arg.strip_prefix(b"--branch="),
            [b'-', b'b', value @ ..] if flags && !url => branch = Some(value),
            arg if flags && arg.starts_with(b"-") => return super::options::usage(),
            arg => {
                values.push(arg);
                flags &= helper;
            }
        }
    }
    let (path, value) = match (url, values.as_slice()) {
        (true, [path, new]) => (*path, Some(*new)),
        (false, _) if default && branch.is_some() => {
            return Err(Error::invalid("options '--branch' and '--default' cannot be used together"));
        }
        (false, _) if !default && branch.is_none() => return Err(Error::invalid("--branch or --default required")),
        (false, [path]) => (*path, branch),
        _ => {
            if url {
                eprintln!(
                    "usage: git submodule set-url [--quiet] <path> <newurl>

    -q, --[no-]quiet      suppress output for setting url of a submodule\n"
                );
            } else {
                eprintln!(
                    "usage: git submodule set-branch [-q|--quiet] (-d|--default) <path>
   or: git submodule set-branch [-q|--quiet] (-b|--branch) <branch> <path>

    -d, --[no-]default    set the default tracking branch to master
    -b, --[no-]branch <branch>
                          set the default tracking branch\n"
                );
            }
            return Ok(ExitStatus::Usage);
        }
    };
    if !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::unsupported("submodule edit from subdirectory"));
    }
    let root = ctx.root()?;
    mapping::directory(root, path)?;
    let file = root.join(".gitmodules");
    let stamp = Stamp::get(&file)?.ok_or_else(|| Error::invalid("missing .gitmodules"))?;
    let (bytes, permissions) = mapping::contents(root)?.ok_or_else(|| Error::invalid("missing .gitmodules"))?;
    let manifest = mapping::parse(&bytes)?;
    let modules = mapping::by_path(&manifest)?;
    let module = modules.get(path).ok_or_else(|| {
        Error::invalid(format!(
            "no submodule mapping found in .gitmodules for path '{}'",
            String::from_utf8_lossy(path)
        ))
    })?;
    let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 module name"))?;
    let key = format!("submodule.{name}.{}", if url { "url" } else { "branch" });
    let sync = url && super::Selection::new(ctx, &[])?.active(ctx, module.name, path)?;
    let layout = &ctx.repo.layout;
    let parent = sync.then(|| super::sync::Inputs::configuration(layout)).transpose()?;
    let inactive = (url && !sync).then(|| super::fresh::Parent::configs(layout)).transpose()?;
    let mut updated = Vec::new();
    let req = Request::Pair { key: key.as_bytes(), value, matcher: Matcher::Any, all: false, append: false };
    if config::edit::rewrite(&bytes, req, &mut updated)? != Outcome::Changed {
        return Ok(ExitStatus::Failure);
    }
    mapping::by_path(&mapping::parse(&updated)?)?;
    let mut plan = super::sync::Plan { quiet, ..Default::default() };
    if url {
        plan.watch_mapping(layout, path)?;
    }
    if sync && let Some(raw) = value {
        match ctx.repo.layout.format {
            fori_core::Format::Sha1 => plan.add::<fori_core::Sha1>(ctx, path, module.name, raw, None, 0)?,
            fori_core::Format::Sha256 => plan.add::<fori_core::Sha256>(ctx, path, module.name, raw, None, 0)?,
        }
    }
    let manifest = match Manifest::prepare(root, &bytes, permissions, &updated) {
        Ok(lock) => lock,
        Err(e) if matches!(e.reason(), fori_core::Reason::Locked(_)) => {
            let _ = writeln!(
                std::io::stderr(),
                "error: could not lock config file .gitmodules: File exists\nwarning: Could not update .gitmodules entry {key}"
            );
            return Ok(ExitStatus::Failure);
        }
        Err(e) => return Err(e),
    };
    let configs = plan.prepare(ctx, parent)?;
    if let Some(inputs) = inactive {
        // No remote was selected, but switching branches can change conditional includes.
        let current = fori_repo::Repository::discover(root, &ctx.overrides)?;
        if current.layout.git_dir != layout.git_dir || !super::update::same_config(&ctx.repo.config, &current.config) {
            return Err(Error::invalid("configuration changed during submodule edit"));
        }
        inputs.check(&ctx.repo)?;
    }
    if !stamp.matches(&file) {
        return Err(Error::invalid(".gitmodules changed during edit"));
    }
    manifest.publish()?;
    configs.publish().inspect_err(|_| {
        eprintln!("error: published .gitmodules; check submodule URLs before retrying");
    })?;
    ctx.out.write_all(&plan.messages).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
