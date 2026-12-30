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

pub(super) const URL: &str = "usage: git submodule set-url [--quiet] <path> <newurl>

    -q, --[no-]quiet      suppress output for setting url of a submodule\n\n";

pub(super) const BRANCH: &str = "usage: git submodule set-branch [-q|--quiet] (-d|--default) <path>
   or: git submodule set-branch [-q|--quiet] (-b|--branch) <branch> <path>

    -d, --[no-]default    set the default tracking branch to master
    -b, --[no-]branch <branch>
                          set the default tracking branch\n\n";

pub(super) fn run(
    ctx: &mut Context<'_>,
    args: &[OsString],
    action: &[u8],
    quiet: bool,
    helper: bool,
) -> Result<ExitStatus> {
    let super::options::Arguments { quiet, default_branch, branch, operands, .. } =
        match super::options::parse(ctx, action, args, helper, quiet, false)? {
            Ok(options) => options,
            Err(status) => return Ok(status),
        };
    let url = action == b"set-url";
    let (path, value) = match (url, operands.as_slice()) {
        (true, [path, new]) => (path.as_bytes(), Some(new.as_bytes())),
        (false, _) if default_branch && branch.is_some() => {
            return Err(Error::invalid("options '--branch' and '--default' cannot be used together"));
        }
        (false, _) if !default_branch && branch.is_none() => {
            return Err(Error::invalid("--branch or --default required"));
        }
        (false, [path]) => (path.as_bytes(), branch.as_deref()),
        _ => {
            eprint!("{}", if url { URL } else { BRANCH });
            return Ok(ExitStatus::Usage);
        }
    };
    // The operand is a literal manifest key, not a path relative to the caller.
    let root = ctx.root()?;
    let file = root.join(".gitmodules");
    let unmapped = || {
        Error::invalid(format!(
            "no submodule mapping found in .gitmodules for path '{}'",
            String::from_utf8_lossy(path)
        ))
    };
    let stamp = Stamp::get(&file)?.ok_or_else(unmapped)?;
    let (bytes, permissions) = mapping::contents(root)?.ok_or_else(unmapped)?;
    let manifest = mapping::parse(&bytes)?;
    let modules = mapping::by_path(&manifest)?;
    let module = modules.get(path).ok_or_else(unmapped)?;
    mapping::directory(root, path)?;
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
