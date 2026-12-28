use crate::{
    Context, ExitStatus,
    transfer::config::{names, urls},
};
use fori_core::{Error, Result};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|arg| arg.as_bytes()).peekable();
    let verbose = args.next_if(|arg| matches!(*arg, b"-v" | b"--verbose")).is_some();
    match args.next() {
        None => show(ctx, verbose),
        Some(b"get-url") => {
            let mut push = false;
            let mut all = false;
            let mut name = None;
            let mut options = true;
            for arg in args {
                match arg {
                    b"--" if options => options = false,
                    b"--push" if options => push = true,
                    b"--all" if options => all = true,
                    [b'-', ..] if options => return Ok(ExitStatus::Usage),
                    _ if name.is_none() => name = Some(arg),
                    _ => return Ok(ExitStatus::Usage),
                }
            }
            let Some(name) = name else { return Ok(ExitStatus::Usage) };
            if !names(&ctx.repo.config).contains(name) {
                let _ = writeln!(io::stderr().lock(), "error: No such remote '{}'", String::from_utf8_lossy(name));
                return Ok(ExitStatus::NoMatch);
            }
            for url in urls(&ctx.repo.config, name, push, true)? {
                ctx.line(&url)?;
                if !all {
                    break;
                }
            }
            Ok(ExitStatus::Success)
        }
        Some(_) => Err(Error::unsupported("remote subcommand")),
    }
}

fn show(ctx: &mut Context<'_>, verbose: bool) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    let mut lines = Vec::new();
    for name in names(config) {
        if !verbose {
            lines.push(name.to_vec());
            continue;
        }
        let mut fetch = [name, b"\t"].concat();
        if let Some(url) = urls(config, name, false, false)?.first() {
            fetch.extend_from_slice(url);
            fetch.extend_from_slice(b" (fetch)");
            let key = [b"remote.", name, b".partialclonefilter"].concat();
            if let Some((_, _, Some(filter))) = config.entries().rev().find(|(_, k, _)| *k == key) {
                fetch.extend_from_slice(b" [");
                fetch.extend_from_slice(filter);
                fetch.push(b']');
            }
        }
        lines.push(fetch);
        for url in urls(config, name, true, false)? {
            lines.push([name, b"\t", &url, b" (push)"].concat());
        }
    }
    for line in lines {
        ctx.line(&line)?;
    }
    Ok(ExitStatus::Success)
}
