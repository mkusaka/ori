//! Parse existing-worktree commands and select registrations by suffix or path.
use super::{Context, Error, ExitStatus, Registration, Result, output_error};
use crate::options::{Argument, Flags, long_option};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

pub(super) fn lookup<'a>(ctx: &Context<'_>, trees: &'a [Registration], name: &OsStr) -> Result<&'a Registration> {
    let fold = ctx.repo.config.boolean("core.ignorecase", false)?;
    let equal = |a: &[u8], b: &[u8]| if fold { a.eq_ignore_ascii_case(b) } else { a == b };
    // Path::ends_with removes trailing slashes and internal `.` components.
    // Only a literal suffix may select a different checkout outside the cwd.
    let suffix = name.as_bytes();
    let mut matches = trees.iter().filter(|wt| {
        let path = wt.root.as_os_str().as_bytes();
        let Some(start) = path.len().checked_sub(suffix.len()) else { return false };
        !suffix.is_empty() && (start == 0 || path[start - 1] == b'/') && equal(&path[start..], suffix)
    });
    if let Some(wt) = matches.next()
        && matches.next().is_none()
    {
        return Ok(wt);
    }
    let missing = || Error::invalid(format!("'{}' is not a working tree", name.to_string_lossy()));
    let full = ctx.cwd.join(name);
    let absolute = match full.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = full.parent().ok_or_else(missing)?.canonicalize().map_err(|_| missing())?;
            parent.join(full.file_name().ok_or_else(missing)?)
        }
        Err(_) => return Err(missing()),
    };
    let mut exact = trees.iter().filter(|wt| equal(wt.root.as_os_str().as_bytes(), absolute.as_os_str().as_bytes()));
    let wt = exact.next().ok_or_else(missing)?;
    if exact.next().is_some() {
        return Err(Error::invalid("ambiguous worktree registration"));
    }
    Ok(wt)
}

pub(super) struct Selection<'a> {
    pub(super) paths: Vec<&'a OsStr>,
    pub(super) force: u8,
    pub(super) relative: Option<bool>,
    pub(super) reason: &'a [u8],
}

pub(super) fn parse<'a>(
    ctx: &mut Context<'_>,
    cmd: &[u8],
    args: &'a [OsString],
) -> Result<std::result::Result<Selection<'a>, ExitStatus>> {
    let options: &[&[u8]] = match cmd {
        b"lock" => &[b"reason"],
        b"move" => &[b"force", b"relative-paths"],
        b"remove" => &[b"force"],
        b"repair" => &[b"relative-paths"],
        _ => &[],
    };
    let usage = match cmd {
        b"repair" => {
            "usage: git worktree repair [<path>...]\n\n    --[no-]relative-paths use relative paths for worktrees\n\n"
        }
        b"lock" => {
            "usage: git worktree lock [--reason <string>] <worktree>\n\n    --[no-]reason <string>\n                          reason for locking\n\n"
        }
        b"unlock" => "usage: git worktree unlock <worktree>\n\n",
        b"move" => {
            "usage: git worktree move <worktree> <new-path>\n\n    -f, --[no-]force      force move even if worktree is dirty or locked\n    --[no-]relative-paths use relative paths for worktrees\n\n"
        }
        b"remove" => {
            "usage: git worktree remove [-f] <worktree>\n\n    -f, --[no-]force      force removal even if worktree is dirty or locked\n\n"
        }
        _ => return Err(Error::unsupported("worktree subcommand")),
    };
    let bad = || {
        eprint!("{usage}");
        Ok(Err(ExitStatus::Usage))
    };
    let mut force = 0u8;
    let mut relative = None;
    let mut reason = b"".as_slice();
    let mut paths = Vec::new();
    let mut flags = Flags::with_dash_operand(args);
    while let Some(arg) = flags.next_with_end_of_options() {
        match arg {
            Argument::Operand(path) => paths.push(path.as_os_str()),
            Argument::Flag(b"f") if matches!(cmd, b"move" | b"remove") => force = force.saturating_add(1),
            Argument::Flag(b"h" | b"--help" | b"--help-all") => {
                ctx.out.write_all(usage.as_bytes()).map_err(output_error)?;
                return Ok(Err(ExitStatus::Success));
            }
            Argument::Flag([b'-', b'-', long @ ..]) => {
                let mut parts = long.splitn(2, |&b| b == b'=');
                let name = parts.next().unwrap_or_default();
                let value = parts.next();
                if long == b"no-"
                    && let [only] = options
                {
                    let only = String::from_utf8_lossy(only);
                    eprintln!("error: ambiguous option: no- (could be --no-{only} or --no-{only})");
                    return bad();
                }
                let key = name.strip_prefix(b"no-").unwrap_or(name);
                if value.is_some() && !options.iter().any(|opt| opt.starts_with(key)) {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
                    return bad();
                }
                let Some((option, positive)) = long_option(long, options)? else { return bad() };
                if option == b"reason" && positive {
                    let Some(text) = value.or_else(|| flags.value()) else {
                        eprintln!("error: option `reason' requires a value");
                        return Ok(Err(ExitStatus::Usage));
                    };
                    reason = text;
                    continue;
                }
                if value.is_some() {
                    let prefix = if positive { "" } else { "no-" };
                    eprintln!("error: option `{prefix}{}' takes no value", String::from_utf8_lossy(option));
                    return Ok(Err(ExitStatus::Usage));
                }
                match option {
                    b"force" => force = if positive { force.saturating_add(1) } else { 0 },
                    b"relative-paths" => relative = Some(positive),
                    b"reason" => reason = b"(null)",
                    _ => return bad(),
                }
            }
            Argument::Flag(flag) => {
                eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                return bad();
            }
        }
    }
    if cmd != b"repair" && paths.len() != if cmd == b"move" { 2 } else { 1 } {
        return bad();
    }
    Ok(Ok(Selection { paths, force, relative, reason }))
}
