//! Direct add and clone share clone options, but not operands or checkout behavior.
use super::{add, fresh, options};
use crate::{
    Context, ExitStatus,
    clone::modules,
    options::{Argument, Flags, long_option, no_value},
    output_error,
};
use fori_core::{Error, Format, Result, Sha1, Sha256};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

const USAGE: &str = "usage: git submodule--helper clone [--prefix=<path>] [--quiet] [--reference <repository>] [--name <name>] [--depth <depth>] [--single-branch] [--filter <filter-spec>] --url <url> --path <path>

    --[no-]prefix <path>  alternative anchor for relative paths
    --[no-]path <path>    where the new submodule will be cloned to
    --[no-]name <string>  name of the new submodule
    --[no-]url <string>   url where to clone the submodule from
    --[no-]reference <repo>
                          reference repository
    --[no-]ref-storage-format <format>
                          specify the reference storage format to use
    --[no-]object-storage-format <format>
                          specify the object storage format to use
    --[no-]dissociate     use --reference only while cloning
    --[no-]depth <n>      depth for shallow clones
    -q, --[no-]quiet      suppress output for cloning a submodule
    --[no-]progress       force cloning progress
    --[no-]require-init   disallow cloning into non-empty directory
    --[no-]single-branch  clone only one branch, HEAD or --branch
    --[no-]filter <args>  object filtering\n\n";

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], add: bool) -> Result<ExitStatus> {
    const ADD: &[&[u8]] = &[
        b"branch",
        b"force",
        b"quiet",
        b"progress",
        b"reference",
        b"ref-format",
        b"object-storage-format",
        b"dissociate",
        b"name",
        b"depth",
    ];
    const CLONE: &[&[u8]] = &[
        b"prefix",
        b"path",
        b"name",
        b"url",
        b"reference",
        b"ref-format",
        b"object-storage-format",
        b"dissociate",
        b"depth",
        b"quiet",
        b"progress",
        b"require-init",
        b"single-branch",
        b"filter",
    ];
    let (help, names) = if add { (add::USAGE, ADD) } else { (USAGE, CLONE) };
    let usage = || {
        eprint!("{help}");
        Ok(ExitStatus::Usage)
    };
    // -branch consumes an attached branch name instead of suggesting --branch.
    let typos = if add { &ADD[1..] } else { CLONE };
    let mut flags = Flags::with_dash_operand(args);
    let mut policy = modules::Policy::default();
    let mut references = modules::References::default();
    let (mut path, mut name, mut url, mut refs, mut single) = (None, None, None, None, None);
    let mut storage = b"files".as_slice();
    let (mut quiet, mut extra, mut force, mut branch) = (false, false, false, None);
    loop {
        if flags.path_typo(typos) || flags.path_typo(&[b"ref-storage-format"]) {
            return Ok(ExitStatus::Usage);
        }
        let long = match flags.next_with_end_of_options() {
            None => break,
            Some(Argument::Operand(arg)) => {
                if add && url.is_none() {
                    url = Some(arg.as_bytes());
                } else if add && path.is_none() {
                    path = Some(arg.as_bytes());
                } else {
                    extra = true;
                }
                continue;
            }
            Some(Argument::Flag(arg)) => match arg {
                b"h" | b"--help" | b"--help-all" => {
                    if arg == b"--help-all" {
                        let all = help.replace("    --[no-]object-storage", "    --[no-]ref-format <format>\n                          alias of --ref-storage-format\n    --[no-]object-storage");
                        ctx.out.write_all(all.as_bytes()).map_err(output_error)?;
                    } else {
                        ctx.out.write_all(help.as_bytes()).map_err(output_error)?;
                    }
                    return Ok(ExitStatus::Success);
                }
                b"b" if add => {
                    let Some(value) = flags.value() else {
                        eprintln!("error: switch `b' requires a value");
                        return Ok(ExitStatus::Usage);
                    };
                    branch = Some(value);
                    continue;
                }
                b"f" if add => {
                    force = true;
                    continue;
                }
                b"q" => {
                    quiet = true;
                    continue;
                }
                [b'-', b'-', long @ ..] => long,
                _ => {
                    eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(arg));
                    return usage();
                }
            },
        };
        // The hidden alias counts only once when abbreviating --ref-.
        let names: &[&[u8]] = if long.strip_prefix(b"no-").unwrap_or(long).starts_with(b"ref-s") {
            &[b"ref-storage-format"]
        } else {
            names
        };
        let Some((key, on)) = long_option(long, names)? else { return usage() };
        let attached = long.splitn(2, |&b| b == b'=').nth(1);
        let boolean =
            matches!(key, b"force" | b"dissociate" | b"quiet" | b"progress" | b"require-init" | b"single-branch");
        let value = if !on || boolean {
            if attached.is_some() {
                return no_value(key, on);
            }
            None
        } else {
            let Some(value) = attached.or_else(|| flags.value()) else {
                eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(key));
                return Ok(ExitStatus::Usage);
            };
            Some(value)
        };
        match key {
            b"branch" => branch = value,
            b"force" => force = on,
            b"path" => path = value,
            b"name" => name = value,
            b"url" => url = value,
            // Git anchors this helper at the worktree root; Fresh always requires an empty target.
            b"prefix" | b"require-init" => (),
            b"reference" => {
                // add takes a string, clone takes a string list.
                if add || value.is_none() {
                    references.paths.clear();
                }
                if let Some(raw) = value {
                    references.paths.push(PathBuf::from(OsStr::from_bytes(raw)));
                }
            }
            b"ref-format" | b"ref-storage-format" => refs = value,
            b"object-storage-format" => storage = value.unwrap_or(b"files"),
            b"dissociate" => references.dissociate = on,
            b"depth" => {
                let Some(n) = options::integer("option `depth'", value.unwrap_or(b"0")) else {
                    return Ok(ExitStatus::Usage);
                };
                policy.depth = std::num::NonZeroU32::new(n.max(0) as u32);
            }
            b"quiet" => quiet = on,
            b"progress" => policy.progress = on,
            b"single-branch" => single = Some(on),
            b"filter" => options::filter(&mut policy.filter, value)?,
            _ => return usage(),
        }
    }
    if add && (extra || url.is_none()) {
        return usage();
    }
    policy.refs = refs.map(options::refs).transpose()?;
    super::check_object_storage(storage)?;
    if add && let Some(url) = url {
        return add::Options { name, branch, force, quiet, clone: policy, references }.register(ctx, url, path);
    }
    let (Some(path), Some(url)) = (path.filter(|p| !p.is_empty()), url) else { return usage() };
    if extra {
        return usage();
    }
    let name = name.ok_or_else(|| Error::unsupported("submodule helper clone without a name"))?;
    // Git runs the child clone from the superproject root, even when invoked below it.
    if !ctx.repo.layout.prefix.is_empty() {
        for path in &mut references.paths {
            if path.is_relative() && !path.as_os_str().is_empty() {
                *path = ctx.root()?.join(&*path);
            }
        }
    }
    policy.single = single.unwrap_or(policy.depth.is_some());
    match ctx.repo.layout.format {
        Format::Sha1 => fresh::helper_clone::<Sha1>(ctx, path, name, url, quiet, policy, &references),
        Format::Sha256 => fresh::helper_clone::<Sha256>(ctx, path, name, url, quiet, policy, &references),
    }
}
