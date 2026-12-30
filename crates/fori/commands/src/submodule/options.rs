//! The submodule script checks syntax before passing the last option values to the helper.
use super::{Context, Error, ExitStatus, Result, output_error};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) const DEINIT: &str = "usage: git submodule deinit [--quiet] [-f | --force] [--all | [--] [<path>...]]

    -q, --[no-]quiet      suppress submodule status output
    -f, --[no-]force      remove submodule working trees even if they contain local changes
    --[no-]all            unregister all submodules\n\n";

// The helper starts its clone at the superproject root even when selection uses a prefix.
pub(super) fn anchor_references(ctx: &Context<'_>, references: &mut crate::clone::modules::References) -> Result<()> {
    if !ctx.repo.layout.prefix.is_empty() {
        for path in &mut references.paths {
            if path.is_relative() && !path.as_os_str().is_empty() {
                *path = ctx.root()?.join(&*path);
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Arguments {
    pub quiet: bool,
    pub cached: bool,
    pub recursive: bool,
    pub all: bool,
    pub force: bool,
    pub default_branch: bool,
    pub branch: Option<Vec<u8>>,
    pub super_prefix: Vec<u8>,
    pub operands: Vec<OsString>,
}

pub(super) fn parse(
    ctx: &mut Context<'_>,
    action: &[u8],
    args: &[OsString],
    helper: bool,
    quiet: bool,
    cached: bool,
) -> Result<std::result::Result<Arguments, ExitStatus>> {
    let (help, names): (&str, &[&'static [u8]]) = match action {
        b"set-url" => (super::edit::URL, &[b"quiet"]),
        b"set-branch" => (super::edit::BRANCH, &[b"quiet", b"default", b"branch"]),
        b"init" => (
            "usage: git submodule init [<options>] [<path>]\n\n    -q, --[no-]quiet      suppress output for initializing a submodule\n\n",
            &[b"quiet"],
        ),
        b"deinit" => (DEINIT, &[b"quiet", b"force", b"all"]),
        b"status" => (super::status::USAGE, &[b"super-prefix", b"quiet", b"cached", b"recursive"]),
        b"sync" => (
            "usage: git submodule sync [--quiet] [--recursive] [<path>]

    -q, --[no-]quiet      suppress output of synchronizing submodule url
    --[no-]recursive      recurse into nested submodules\n\n",
            &[b"super-prefix", b"quiet", b"recursive"],
        ),
        b"foreach" => (super::foreach::USAGE, &[b"super-prefix", b"quiet", b"recursive"]),
        _ => return usage().map(Err),
    };
    let mut parsed = Arguments { quiet, cached, ..Default::default() };
    let mut iter = args.iter();
    // The script stops at the first operand. Direct helpers intermix flags until --.
    while let Some(arg) = iter.next() {
        let bytes = arg.as_bytes();
        if bytes == b"--" && (helper || action != b"foreach") || helper && bytes == b"--end-of-options" {
            break;
        }
        if !bytes.starts_with(b"-") || (helper && bytes == b"-") {
            parsed.operands.push(arg.clone());
            if !helper {
                break;
            }
            continue;
        }
        if !helper {
            match bytes {
                b"-q" | b"--quiet" => parsed.quiet = true,
                b"-f" | b"--force" if action == b"deinit" => parsed.force = true,
                b"--all" if action == b"deinit" => parsed.all = true,
                b"--cached" if action == b"status" => parsed.cached = true,
                b"--recursive" if names.contains(&b"recursive".as_slice()) => parsed.recursive = true,
                b"-d" | b"--default" if action == b"set-branch" => parsed.default_branch = true,
                b"-b" | b"--branch" if action == b"set-branch" => {
                    let Some(value) = iter.next().filter(|v| !v.is_empty()) else { return usage().map(Err) };
                    parsed.branch = Some(value.as_bytes().to_vec());
                }
                [b'-', b'b', value @ ..] if action == b"set-branch" => parsed.branch = Some(value.to_vec()),
                a if action == b"set-branch"
                    && let Some(value) = a.strip_prefix(b"--branch=") =>
                {
                    parsed.branch = Some(value.to_vec());
                }
                _ => return usage().map(Err),
            }
            continue;
        }
        if matches!(bytes, b"--help" | b"--help-all") {
            if bytes == b"--help-all" && action == b"set-branch" {
                let full = help.replace("    -d,", "    -q, --[no-]quiet      no-op (backward compatibility)\n    -d,");
                ctx.out.write_all(full.as_bytes()).map_err(output_error)?;
            } else if bytes == b"--help-all" && names.contains(&b"super-prefix".as_slice()) {
                let full = help.replace("\n\n    -q", "\n\n    --[no-]super-prefix <prefix>\n                          prefixed path to initial superproject\n    -q");
                ctx.out.write_all(full.as_bytes()).map_err(output_error)?;
            } else {
                ctx.out.write_all(help.as_bytes()).map_err(output_error)?;
            }
            return Ok(Err(ExitStatus::Success));
        }
        let Some(long) = bytes.strip_prefix(b"--") else {
            // -branch is -b with the attached value 'ranch', not a typo.
            if !(action == b"set-branch" && bytes.starts_with(b"-b")) && crate::options::short_typo(bytes, names) {
                return Ok(Err(ExitStatus::Usage));
            }
            let mut cluster = bytes[1..].iter();
            while let Some(&flag) = cluster.next() {
                match flag {
                    b'q' => parsed.quiet = true,
                    b'd' if action == b"set-branch" => parsed.default_branch = true,
                    b'b' if action == b"set-branch" => {
                        let value = cluster.as_slice();
                        let Some(value) =
                            (!value.is_empty()).then_some(value).or_else(|| iter.next().map(|v| v.as_bytes()))
                        else {
                            eprintln!("error: switch `b' requires a value");
                            return Ok(Err(ExitStatus::Usage));
                        };
                        parsed.branch = Some(value.to_vec());
                        break;
                    }
                    b'f' if action == b"deinit" => parsed.force = true,
                    b'h' => {
                        ctx.out.write_all(help.as_bytes()).map_err(output_error)?;
                        return Ok(Err(ExitStatus::Success));
                    }
                    _ => {
                        eprint!("error: unknown switch `{}'\n{help}", char::from(flag));
                        return Ok(Err(ExitStatus::Usage));
                    }
                }
            }
            continue;
        };
        // A bare negation is ambiguous even in the single-option helpers.
        let candidates = if long == b"no-" && names.len() == 1 { &[names[0], names[0]][..] } else { names };
        let Some((name, on)) = crate::options::long_option(long, candidates)? else {
            eprint!("{help}");
            return Ok(Err(ExitStatus::Usage));
        };
        let value = long.splitn(2, |&b| b == b'=').nth(1);
        if matches!(name, b"super-prefix" | b"branch") && on {
            let Some(value) = value.or_else(|| iter.next().map(|v| v.as_bytes())) else {
                eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                return Ok(Err(ExitStatus::Usage));
            };
            if name == b"branch" {
                parsed.branch = Some(value.to_vec());
            } else {
                parsed.super_prefix = value.to_vec();
            }
        } else if value.is_some() {
            return crate::options::no_value(name, on).map(Err);
        } else {
            match name {
                b"quiet" => parsed.quiet = on,
                b"force" => parsed.force = on,
                b"all" => parsed.all = on,
                b"cached" => parsed.cached = on,
                b"recursive" => parsed.recursive = on,
                b"default" => parsed.default_branch = on,
                b"branch" => parsed.branch = None,
                b"super-prefix" => parsed.super_prefix.clear(),
                _ => return usage().map(Err),
            }
        }
    }
    parsed.operands.extend(iter.cloned());
    Ok(Ok(parsed))
}

pub(super) fn usage() -> Result<ExitStatus> {
    eprintln!("usage: git submodule [--quiet] [--cached]
   or: git submodule [--quiet] add [-b <branch>] [-f|--force] [--name <name>] [--reference <repository>] [--] <repository> [<path>]
   or: git submodule [--quiet] status [--cached] [--recursive] [--] [<path>...]
   or: git submodule [--quiet] init [--] [<path>...]
   or: git submodule [--quiet] deinit [-f|--force] (--all| [--] <path>...)
   or: git submodule [--quiet] update [--init [--filter=<filter-spec>]] [--remote] [-N|--no-fetch] [-f|--force] [--checkout|--merge|--rebase] [--[no-]recommend-shallow] [--reference <repository>] [--recursive] [--[no-]single-branch] [--] [<path>...]
   or: git submodule [--quiet] set-branch (--default|--branch <branch>) [--] <path>
   or: git submodule [--quiet] set-url [--] <path> <newurl>
   or: git submodule [--quiet] summary [--cached|--files] [--summary-limit <n>] [commit] [--] [<path>...]
   or: git submodule [--quiet] foreach [--recursive] <command>
   or: git submodule [--quiet] sync [--recursive] [--] [<path>...]
   or: git submodule [--quiet] absorbgitdirs [--] [<path>...]");
    Ok(ExitStatus::Failure)
}

pub(super) fn integer(label: &str, value: &[u8]) -> Option<i32> {
    match fori_repo::config_integer(value) {
        Ok(n) => match i32::try_from(n) {
            Ok(n) => return Some(n),
            Err(_) => eprintln!(
                "error: value {} for {label} not in range [-2147483648,2147483647]",
                String::from_utf8_lossy(value)
            ),
        },
        Err(_) if value.is_empty() => eprintln!("error: {label} expects a numerical value"),
        Err(_) => eprintln!("error: {label} expects an integer value with an optional k/m/g suffix"),
    }
    None
}

pub(super) fn filter(current: &mut Option<fori_net::protocol::BlobFilter>, value: Option<&[u8]>) -> Result<()> {
    let Some(value) = value else {
        *current = None;
        return Ok(());
    };
    if value == b"auto" {
        return Err(Error::invalid("'auto' filter not supported by this command"));
    }
    let next = crate::transfer::receive::blob_filter(value)?;
    *current = Some(match *current {
        Some(previous) => previous.combine(next)?,
        None => next,
    });
    Ok(())
}

pub(super) fn refs(value: &[u8]) -> Result<fori_repo::RefStorage> {
    crate::init::storage(value).map_err(|err| {
        if matches!(err.reason(), fori_core::Reason::Invalid(_)) {
            Error::invalid(format!("unknown ref storage format '{}'", String::from_utf8_lossy(value)))
        } else {
            err
        }
    })
}
