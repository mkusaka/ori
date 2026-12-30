//! The remote-helper `get`, `list` and `stateless-connect` commands. This is distinct from
//! the private binary protocol between fori and its HTTP process.
use crate::{Context, ExitStatus, Standalone, output_error, transfer};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, &ctx.cwd, ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, ctx.out, args)
}

fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let (url, named) = match args {
        [url] => (url, false),
        [name, url] => {
            let proxy = [b"remote.".as_slice(), name.as_bytes(), b".proxy"].concat();
            if config.entries().any(|(_, key, _)| key == proxy) {
                return Err(Error::unsupported("remote-specific HTTP proxy"));
            }
            (url, true)
        }
        [] => {
            eprintln!("error: remote-curl: usage: git remote-curl <remote> [<url>]");
            return Ok(ExitStatus::Failure);
        }
        _ => return Err(Error::unsupported("remote-http transport commands")),
    };
    let url = url.as_bytes();
    if !(url.starts_with(b"http://") || url.starts_with(b"https://")) || url.iter().any(u8::is_ascii_whitespace) {
        return Err(Error::unsupported("remote-http URL"));
    }
    transfer::check_url(config, url)?;
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    let mut refs = None;
    let mut object_format = false;
    loop {
        line.clear();
        input.by_ref().take(131073).read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))?;
        if line.is_empty() || line == b"\n" {
            return Ok(ExitStatus::Success);
        }
        if line.len() > 131072 || line.pop() != Some(b'\n') || line.iter().any(u8::is_ascii_control) {
            return Err(Error::invalid("invalid remote-http request"));
        }
        if line == b"capabilities" {
            let capabilities: &[u8] =
                if named { b"stateless-connect\nget\noption\nobject-format\n\n" } else { b"get\n\n" };
            out.write_all(capabilities).map_err(output_error)?;
        } else if named && matches!(line.as_slice(), b"option object-format" | b"option object-format true") {
            object_format = true;
            out.write_all(b"ok\n").map_err(output_error)?;
        } else if named && line.starts_with(b"option object-format ") {
            return Err(Error::invalid("invalid object-format option"));
        } else if named && line.starts_with(b"option ") {
            out.write_all(b"unsupported\n").map_err(output_error)?;
        } else if named
            && matches!(
                line.as_slice(),
                b"list" | b"stateless-connect git-upload-archive" | b"stateless-connect git-upload-pack"
            )
        {
            let version = transfer::version(config)?;
            let list = line == b"list";
            if refs.is_none() && (list || !matches!(version, fori_net::process::Version::V2)) {
                refs = Some(
                    transfer::http::authenticated(config, cwd, url)?
                        .list_refs(cwd, &transfer::anonymize(url), version)
                        .map_err(transfer::transport_error)?,
                );
            }
            let listing = refs.get_or_insert_default();
            if list {
                listing.write(out, object_format).map_err(output_error)?;
            } else {
                if !listing.legacy() {
                    if !matches!(version, fori_net::process::Version::V2) {
                        return Err(Error::invalid("unexpected protocol version"));
                    }
                    let settings = transfer::http::authenticated(config, cwd, url)?;
                    let target = transfer::anonymize(url);
                    let connected = if line.ends_with(b"git-upload-archive") {
                        settings.stateless_archive(cwd, &target, &mut input, out, listing)
                    } else {
                        settings.stateless_connect(cwd, &target, &mut input, out, listing)
                    }
                    .map_err(transfer::transport_error)?;
                    if connected {
                        return Ok(ExitStatus::Success);
                    }
                }
                out.write_all(b"fallback\n").map_err(output_error)?;
            }
        } else {
            // Bind each operation to the explicit command-line URL. A line
            // read from stdin cannot select another host or replace a file.
            let name = line
                .strip_prefix(b"get ")
                .and_then(|s| s.strip_prefix(url))
                .and_then(|s| s.strip_prefix(b" "))
                .ok_or_else(|| Error::invalid("expected get <same-url> <filename>"))?;
            if name.is_empty() || name.contains(&b'/') || matches!(name, b"." | b"..") {
                return Err(Error::invalid("expected a filename in the current directory"));
            }
            let file = cwd.join(OsStr::from_bytes(name));
            let options = transfer::http::authenticated(config, cwd, url)?;
            crate::effects::download::Download::get(options, cwd, url, &file)?;
            out.write_all(b"\n").map_err(output_error)?;
        }
        out.flush().map_err(output_error)?;
    }
}
