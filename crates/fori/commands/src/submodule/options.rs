//! The submodule script checks syntax before passing the last option values to the helper.
use super::{Context, Error, ExitStatus, Result, output_error};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(super) const DEINIT: &str = "usage: git submodule deinit [--quiet] [-f | --force] [--all | [--] [<path>...]]

    -q, --[no-]quiet      suppress submodule status output
    -f, --[no-]force      remove submodule working trees even if they contain local changes
    --[no-]all            unregister all submodules\n\n";

#[derive(Default)]
pub(super) struct Arguments {
    pub quiet: bool,
    pub cached: bool,
    pub recursive: bool,
    pub all: bool,
    pub force: bool,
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
    let (help, names): (&str, &[&str]) = match action {
        b"init" => (
            "usage: git submodule init [<options>] [<path>]\n\n    -q, --[no-]quiet      suppress output for initializing a submodule\n\n",
            &["quiet"],
        ),
        b"deinit" => (DEINIT, &["quiet", "force", "all"]),
        b"status" => (super::status::USAGE, &["super-prefix", "quiet", "cached", "recursive"]),
        b"sync" => (
            "usage: git submodule sync [--quiet] [--recursive] [<path>]

    -q, --[no-]quiet      suppress output of synchronizing submodule url
    --[no-]recursive      recurse into nested submodules\n\n",
            &["super-prefix", "quiet", "recursive"],
        ),
        b"foreach" => (super::foreach::USAGE, &["super-prefix", "quiet", "recursive"]),
        _ => return usage().map(Err),
    };
    let mut parsed = Arguments { quiet, cached, ..Default::default() };
    let mut iter = args.iter();
    // The script stops at the first operand. Direct helpers intermix flags until --.
    while let Some(arg) = iter.next() {
        let bytes = arg.as_bytes();
        if bytes == b"--" && (helper || action != b"foreach") {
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
                b"--recursive" if names.contains(&"recursive") => parsed.recursive = true,
                _ => return usage().map(Err),
            }
            continue;
        }
        if matches!(bytes, b"--help" | b"--help-all") {
            if bytes == b"--help-all" && names.contains(&"super-prefix") {
                let full = help.replace("\n\n    -q", "\n\n    --[no-]super-prefix <prefix>\n                          prefixed path to initial superproject\n    -q");
                ctx.out.write_all(full.as_bytes()).map_err(output_error)?;
            } else {
                ctx.out.write_all(help.as_bytes()).map_err(output_error)?;
            }
            return Ok(Err(ExitStatus::Success));
        }
        let Some(long) = bytes.strip_prefix(b"--") else {
            for &flag in &bytes[1..] {
                match flag {
                    b'q' => parsed.quiet = true,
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
        let mut parts = long.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next();
        let negative = matches!(key, b"n" | b"no") || key.starts_with(b"no-");
        let prefix = if negative { key.strip_prefix(b"no-").unwrap_or_default() } else { key };
        // Git reports the last two matching options, in declaration order.
        let mut matches = names
            .iter()
            .rev()
            .copied()
            .filter(|n| (negative || !prefix.is_empty()) && n.as_bytes().starts_with(prefix));
        let Some(name) = matches.next() else {
            eprint!("error: unknown option `{}'\n{help}", String::from_utf8_lossy(long));
            return Ok(Err(ExitStatus::Usage));
        };
        if let Some(previous) = if key == b"no-" { Some(name) } else { matches.next() } {
            let no = if negative { "no-" } else { "" };
            eprint!(
                "error: ambiguous option: {} (could be --{no}{previous} or --{no}{name})\n{help}",
                String::from_utf8_lossy(key)
            );
            return Ok(Err(ExitStatus::Usage));
        }
        if name == "super-prefix" && !negative {
            let Some(value) = value.or_else(|| iter.next().map(|v| v.as_bytes())) else {
                eprintln!("error: option `super-prefix' requires a value");
                return Ok(Err(ExitStatus::Usage));
            };
            parsed.super_prefix = value.to_vec();
        } else if value.is_some() {
            let no = if negative { "no-" } else { "" };
            eprintln!("error: option `{no}{name}' takes no value");
            return Ok(Err(ExitStatus::Usage));
        } else {
            match name {
                "quiet" => parsed.quiet = !negative,
                "force" => parsed.force = !negative,
                "all" => parsed.all = !negative,
                "cached" => parsed.cached = !negative,
                "recursive" => parsed.recursive = !negative,
                "super-prefix" => parsed.super_prefix.clear(),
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
