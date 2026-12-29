use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, ctx.out, args)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Strip,
    Remove,
    Comment,
}

fn execute(config: &Config, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let mut mode = Mode::Strip;
    for arg in args {
        mode = match arg.as_bytes() {
            b"-s" | b"--strip-comments" if mode != Mode::Comment => Mode::Remove,
            b"-c" | b"--comment-lines" if mode != Mode::Remove => Mode::Comment,
            _ => return Ok(ExitStatus::Usage),
        };
    }
    let mut prefix: &[u8] = b"#";
    if mode != Mode::Strip {
        for (source, key, value) in config.entries() {
            if matches!(key, b"core.commentchar" | b"core.commentstring") {
                let key = String::from_utf8_lossy(key);
                let value = value.ok_or_else(|| Error::invalid(format!("missing value for '{key}'")))?;
                if value.is_empty() || value.contains(&b'\n') {
                    let reason =
                        if value.is_empty() { "must have at least one character" } else { "cannot contain newline" };
                    if source.scope == fori_repo::Scope::Command {
                        eprintln!("error: {key} {reason}");
                        return Err(Error::invalid(format!("unable to parse '{key}' from command-line config")));
                    }
                    return Err(Error::invalid(format!("{key} {reason}")));
                }
                if !value.eq_ignore_ascii_case(b"auto") {
                    prefix = value;
                }
            }
        }
    }
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    let mut written = false;
    let mut blank = false;
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        if mode == Mode::Comment {
            out.write_all(prefix).map_err(output_error)?;
            if !matches!(line.first(), Some(b'\n' | b'\t')) {
                out.write_all(b" ").map_err(output_error)?;
            }
            if !line.ends_with(b"\n") {
                line.push(b'\n');
            }
        } else {
            if mode == Mode::Remove && line.starts_with(prefix) {
                continue;
            }
            while matches!(line.last(), Some(b'\n' | b'\t' | b' ' | b'\r')) {
                line.pop();
            }
            if line.is_empty() {
                blank = written;
                continue;
            }
            if blank {
                out.write_all(b"\n").map_err(output_error)?;
                blank = false;
            }
            line.push(b'\n');
            written = true;
        }
        out.write_all(&line).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
