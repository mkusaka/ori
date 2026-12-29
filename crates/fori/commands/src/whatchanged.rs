use crate::{Context, ExitStatus, log};
use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    // Unlike other builtins, the deprecated command yields to a configured alias.
    if ctx
        .repo
        .config
        .entries()
        .any(|(_, key, _)| matches!(key, b"alias.whatchanged" | b"alias..whatchanged" | b"alias.whatchanged.command"))
    {
        return Err(Error::unsupported("whatchanged alias override"));
    }
    let mut enabled = false;
    let mut format = false;
    let mut forwarded = vec![OsString::from("--no-merges")];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                forwarded.push(arg.clone());
                forwarded.extend_from_slice(args.as_slice());
                break;
            }
            b"--i-still-use-this" => {
                enabled = true;
                continue;
            }
            b"--no-i-still-use-this" => {
                enabled = false;
                continue;
            }
            b"-p"
            | b"--patch"
            | b"-s"
            | b"--no-patch"
            | b"--raw"
            | b"--stat"
            | b"--shortstat"
            | b"--numstat"
            | b"--name-only"
            | b"--name-status"
            | [b'-', b'U', ..] => format = true,
            _ => (),
        }
        forwarded.push(arg.clone());
    }
    if !enabled {
        return Err(Error::invalid("refusing to run without --i-still-use-this"));
    }
    if !format {
        forwarded.insert(0, OsString::from("--raw"));
    }
    log::run(ctx, &forwarded)
}
