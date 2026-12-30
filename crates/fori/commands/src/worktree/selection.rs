//! Commands that select one existing worktree by suffix or path.
use super::{Context, Error, ExitStatus, Registration, Result, output_error};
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

pub(super) struct RepairArgs<'a> {
    pub(super) paths: Vec<&'a OsStr>,
    pub(super) relative: bool,
}

pub(super) fn repair<'a>(
    ctx: &mut Context<'_>,
    args: &'a [OsString],
) -> Result<std::result::Result<RepairArgs<'a>, ExitStatus>> {
    const USAGE: &str =
        "usage: git worktree repair [<path>...]\n\n    --[no-]relative-paths use relative paths for worktrees\n\n";
    let mut relative = ctx.repo.config.boolean("worktree.userelativepaths", false)?;
    let mut paths = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                paths.extend(args.map(OsString::as_os_str));
                break;
            }
            b"-h" | b"--help" | b"--help-all" => {
                ctx.out.write_all(USAGE.as_bytes()).map_err(output_error)?;
                return Ok(Err(ExitStatus::Success));
            }
            [b'-', b'-', long @ ..] => {
                let key = long.split(|&b| b == b'=').next().unwrap_or_default();
                let option = if !key.is_empty() && b"relative-paths".starts_with(key) {
                    "relative-paths"
                } else if key == b"no-" {
                    eprint!(
                        "error: ambiguous option: no- (could be --no-relative-paths or --no-relative-paths)\n{USAGE}"
                    );
                    return Ok(Err(ExitStatus::Usage));
                } else if !key.is_empty() && b"no-relative-paths".starts_with(key) {
                    "no-relative-paths"
                } else {
                    eprint!("error: unknown option `{}'\n{USAGE}", String::from_utf8_lossy(long));
                    return Ok(Err(ExitStatus::Usage));
                };
                if key.len() != long.len() {
                    eprintln!("error: option `{option}' takes no value");
                    return Ok(Err(ExitStatus::Usage));
                }
                relative = option == "relative-paths";
            }
            [b'-', flag, ..] => {
                eprint!("error: unknown switch `{}'\n{USAGE}", char::from(*flag));
                return Ok(Err(ExitStatus::Usage));
            }
            _ => paths.push(arg.as_os_str()),
        }
    }
    Ok(Ok(RepairArgs { paths, relative }))
}

pub(super) struct Selection<'a> {
    pub(super) src: &'a OsStr,
    pub(super) dest: Option<&'a OsStr>,
    pub(super) force: u8,
    pub(super) relative: Option<bool>,
    pub(super) reason: &'a [u8],
}

pub(super) fn parse<'a>(
    ctx: &mut Context<'_>,
    cmd: &[u8],
    args: &'a [OsString],
) -> Result<std::result::Result<Selection<'a>, ExitStatus>> {
    let usage = match cmd {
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
    let mut names = Vec::new();
    let mut args = args.iter();
    let can_force = matches!(cmd, b"move" | b"remove");
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                names.extend(args.map(OsString::as_os_str));
                break;
            }
            b"-h" | b"--help-all" => {
                ctx.out.write_all(usage.as_bytes()).map_err(output_error)?;
                return Ok(Err(ExitStatus::Success));
            }
            [b'-', b'-', long @ ..] => {
                let mut parts = long.splitn(2, |&b| b == b'=');
                let name = parts.next().unwrap_or_default();
                let value = parts.next();
                let positive = !name.starts_with(b"no-");
                let key = name.strip_prefix(b"no-").unwrap_or(name);
                let matches = |option: &[u8]| !key.is_empty() && option.starts_with(key);
                if cmd == b"lock" && matches(b"reason") {
                    if positive {
                        let Some(text) = value.or_else(|| args.next().map(|s| s.as_bytes())) else {
                            eprintln!("error: option `reason' requires a value");
                            return Ok(Err(ExitStatus::Usage));
                        };
                        reason = text;
                        continue;
                    }
                    reason = b"(null)";
                } else if can_force && matches(b"force") {
                    force = if positive { force.saturating_add(1) } else { 0 };
                } else if cmd == b"move" && matches(b"relative-paths") {
                    relative = Some(positive);
                } else {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
                    return bad();
                }
                if value.is_some() {
                    eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(name));
                    return Ok(Err(ExitStatus::Usage));
                }
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                for &flag in flags {
                    if !can_force || flag != b'f' {
                        eprintln!("error: unknown switch `{}'", char::from(flag));
                        return bad();
                    }
                    force = force.saturating_add(1);
                }
            }
            _ => names.push(arg.as_os_str()),
        }
    }
    if names.len() != if cmd == b"move" { 2 } else { 1 } {
        return bad();
    }
    Ok(Ok(Selection { src: names[0], dest: names.get(1).copied(), force, relative, reason }))
}
