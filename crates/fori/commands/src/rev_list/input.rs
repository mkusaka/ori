//! Revision input has its own --not state and option terminator. Paths
//! join the command-line pathspec only after all revisions are consumed.
use crate::{Context, revision};
use fori_core::{Error, Format, Result, Sha1, Sha256};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read},
    os::unix::ffi::OsStrExt,
};

pub(super) fn dashed(ctx: &Context<'_>, name: &[u8]) -> Result<OsString> {
    let id = match ctx.repo.layout.format {
        Format::Sha1 => revision::resolve::<Sha1>(ctx, name)?.id.to_string(),
        Format::Sha256 => revision::resolve::<Sha256>(ctx, name)?.id.to_string(),
    };
    Ok(id.into())
}

fn pseudo(arg: &[u8]) -> Result<()> {
    match arg {
        b"--not"
        | b"--all"
        | b"--branches"
        | b"--remotes"
        | b"--tags"
        | b"--reflog"
        | b"--no-walk"
        | b"--no-walk=sorted"
        | b"--no-walk=unsorted"
        | b"--do-walk" => return Ok(()),
        b"--glob" | b"--exclude" | b"--exclude-hidden" => {
            return Err(Error::invalid(format!("Option '{}' requires a value", arg.escape_ascii())));
        }
        b"--bisect" | b"--alternate-refs" | b"--single-worktree" => return Err(Error::refused_option("--stdin", arg)),
        _ if [
            b"--glob=".as_slice(),
            b"--exclude=",
            b"--exclude-hidden=",
            b"--branches=",
            b"--tags=",
            b"--remotes=",
        ]
        .iter()
        .any(|prefix| arg.starts_with(prefix)) =>
        {
            return Ok(());
        }
        _ if arg.starts_with(b"--no-walk=") => eprintln!("error: invalid argument to --no-walk"),
        _ => (),
    }
    Err(Error::invalid(format!("invalid option '{}' in --stdin mode", arg.escape_ascii())))
}

pub(crate) fn read(ctx: &Context<'_>, walk: &mut Vec<OsString>) -> Result<Vec<OsString>> {
    let inverted = walk.iter().filter(|word| *word == "--not").count() % 2 != 0;
    if inverted {
        walk.push("--not".into());
    }
    let mut negative = false;
    let mut paths = Vec::new();
    let mut path_mode = false;
    let mut literal = false;
    let mut reader = io::stdin().lock().take((16 << 20) + 1);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        if reader.limit() == 0 || walk.len().saturating_add(paths.len()) >= 262_144 {
            return Err(Error::invalid("revision input too large"));
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.contains(&0) {
            return Err(Error::invalid("NUL in revision input"));
        }
        if path_mode {
            paths.push(OsStr::from_bytes(line).to_owned());
            continue;
        }
        if line.is_empty() {
            break;
        }
        if line == b"--" {
            path_mode = true;
            continue;
        }
        if line.starts_with(b"-") {
            if literal {
                walk.push(dashed(ctx, line)?);
                continue;
            }
            if line == b"--end-of-options" {
                literal = true;
                continue;
            }
            pseudo(line)?;
            negative ^= line == b"--not";
        }
        walk.push(OsStr::from_bytes(line).to_owned());
    }
    if inverted != negative {
        walk.push("--not".into());
    }
    Ok(paths)
}

pub(crate) fn append_paths(args: &mut Vec<OsString>, paths: &[OsString]) {
    if !paths.is_empty() {
        if !args.iter().any(|a| a == "--") {
            args.push("--".into());
        }
        args.extend_from_slice(paths);
    }
}
