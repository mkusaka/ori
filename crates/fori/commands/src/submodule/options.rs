//! The submodule script checks syntax before passing the last option values to the helper.
use super::{Context, Error, ExitStatus, Result, output_error};
use std::io::Write;

pub(super) fn helper_usage(ctx: &mut Context<'_>, arg: &[u8], usage: &str, flags: &[&[u8]]) -> Result<ExitStatus> {
    if arg == b"-h" {
        ctx.out.write_all(usage.as_bytes()).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if let Some(long) = arg.strip_prefix(b"--") {
        let key = long.split(|&c| c == b'=').next().unwrap_or_default();
        if key.len() < long.len() && flags.contains(&key) {
            eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(key));
            return Ok(ExitStatus::Usage);
        }
        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
    } else if let Some(&flag) = arg.get(1) {
        eprintln!("error: unknown switch `{}'", char::from(flag));
    }
    std::io::stderr().write_all(usage.as_bytes()).map_err(output_error)?;
    Ok(ExitStatus::Usage)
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

pub(super) fn refs(value: &[u8]) -> Result<fori_repo::RefStorage> {
    crate::init::storage(value).map_err(|err| {
        if matches!(err.reason(), fori_core::Reason::Invalid(_)) {
            Error::invalid(format!("unknown ref storage format '{}'", String::from_utf8_lossy(value)))
        } else {
            err
        }
    })
}
