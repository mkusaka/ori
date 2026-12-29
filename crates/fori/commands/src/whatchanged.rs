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
    let mut root = ctx.repo.config.boolean("log.showroot", true)?;
    // A combined diff explicitly asks for merge commits. Keep any
    // caller-supplied parent limit, but do not inject the default one.
    let combined = args.iter().take_while(|s| *s != "--").any(|s| matches!(s.as_bytes(), b"-c" | b"--cc"));
    let mut forwarded = Vec::new();
    if !combined {
        forwarded.push(OsString::from("--no-merges"));
    }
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
            b"--root" => root = true,
            b"--no-root" => root = false,
            b"-p"
            | b"--patch"
            | b"--patch-with-stat"
            | b"--patch-with-raw"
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
        // Diagnostic from Git builtin/log.c and usage.c (you_still_use_that).
        eprintln!(
            "'git whatchanged' will be removed soon.\n\n\
hint: You can replace 'git whatchanged <opts>' with:\n\
hint:\tgit log <opts> --raw --no-merges\n\
hint: Or make an alias:\n\
hint:\tgit config set --global alias.whatchanged 'log --raw --no-merges'\n\n\
If you need a replacement:\n\n\
- Read https://git-scm.com/docs/BreakingChanges.html.\n\n\
- Check what others on the mailing list suggest as a replacement:\n  https://lore.kernel.org/git/?q=git%20whatchanged\n\n\
- Send an email to <git@vger.kernel.org> asking for help, only if\n  suggestions by others do not work for you.\n"
        );
        return Err(Error::invalid("refusing to run without --i-still-use-this"));
    }
    // Unlike log, whatchanged suppresses the heading too when there is
    // no root comparison. Exclude the entry before applying count limits.
    if !root {
        forwarded.insert(0, OsString::from("--min-parents=1"));
    }
    if !format {
        forwarded.insert(0, OsString::from("--raw"));
    }
    if forwarded.iter().take_while(|s| *s != "--").any(|s| s == "-g" || s == "--walk-reflogs") {
        return log::run(ctx, &forwarded);
    }
    log::dispatch(ctx, &forwarded, log::Mode::WhatChanged)
}
