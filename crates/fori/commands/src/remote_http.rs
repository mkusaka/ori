//! The remote-helper `get`, `list` and `stateless-connect` commands. This is distinct from
//! the private binary protocol between fori and its HTTP process.
use crate::{Context, ExitStatus, Standalone, output_error, transfer};
use fori_core::{Error, Result};
use fori_net::http_settings::IpFamily;
use fori_repo::{Config, Layout};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, Some(&ctx.repo.layout), &ctx.cwd, ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, None, &ctx.cwd, ctx.out, args)
}

// Git connect.c:check_ref with REF_NORMAL checks the suffix, not the full name.
fn normal_ref(name: &[u8]) -> bool {
    name.strip_prefix(b"refs/").is_some_and(|suffix| fori_refs::RefName::new(suffix).is_ok())
}

fn http_url(url: &[u8]) -> bool {
    url.starts_with(b"http://") || url.starts_with(b"https://")
}

fn execute(
    config: &Config,
    layout: Option<&Layout>,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    // remote-curl uses the first fetch URL only when no explicit URL was supplied.
    let resolved;
    let (remote, url) = match args {
        [name] => {
            let name = name.as_bytes();
            resolved = transfer::config::fetch_url(config, layout, Some(name))?;
            (name, resolved.as_slice())
        }
        [name, url] => (name.as_bytes(), url.as_bytes()),
        [] => {
            eprintln!("error: remote-curl: usage: git remote-curl <remote> [<url>]");
            return Ok(ExitStatus::Failure);
        }
        _ => return Err(Error::unsupported("remote-http transport commands")),
    };
    // A literal resource URL remains bound to the caller even when insteadOf redirects discovery.
    let resource = if args.len() == 1 && http_url(remote) { remote } else { url };
    if !http_url(url) || url.iter().any(u8::is_ascii_whitespace) || resource.iter().any(u8::is_ascii_whitespace) {
        return Err(Error::unsupported("remote-http URL"));
    }
    // Bind policy and credentials to the actual target, never to another URL's settings.
    let settings = |target: &[u8]| {
        transfer::authorized_endpoint(config, target)?;
        transfer::http::settings(config, target, Some(remote))
    };
    let mut initial = Some(settings(url)?);
    let mut authenticated = |target: &[u8], family| {
        let mut options =
            if target == url { initial.take().map_or_else(|| settings(url), Ok)? } else { settings(target)? };
        options.family = family;
        transfer::http::with_credentials(config, cwd, target, options)
    };
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    let mut refs: Option<(bool, fori_net::session::HttpRefs)> = None;
    let mut object_format = false;
    let mut verbose = false;
    let mut family = IpFamily::All;
    loop {
        line.clear();
        input.by_ref().take(131073).read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))?;
        if line.is_empty() || line == b"\n" {
            if let Some((_, listing)) = refs {
                listing.finish().map_err(transfer::transport_error)?;
            }
            return Ok(ExitStatus::Success);
        }
        if line.len() > 131072 || line.pop() != Some(b'\n') || line.iter().any(u8::is_ascii_control) {
            return Err(Error::invalid("invalid remote-http request"));
        }
        if line == b"capabilities" {
            out.write_all(b"stateless-connect\nget\noption\nobject-format\n\n").map_err(output_error)?;
        } else if let Some(option) = line.strip_prefix(b"option ") {
            let mut fields = option.splitn(2, |&b| b == b' ');
            let name = fields.next().unwrap_or_default();
            let value = fields.next().unwrap_or(b"true");
            let answer: &[u8] = match name {
                b"object-format" if value == b"true" => {
                    object_format = true;
                    b"ok\n"
                }
                b"object-format" => return Err(Error::invalid("invalid object-format option")),
                // In stateless mode the caller controls progress through the request packets.
                b"progress" if matches!(value, b"true" | b"false") => b"ok\n",
                b"progress" => b"error invalid value\n",
                b"family" => {
                    let selected = match value {
                        b"ipv4" => Some(IpFamily::V4),
                        b"ipv6" => Some(IpFamily::V6),
                        b"all" => Some(IpFamily::All),
                        _ => None,
                    };
                    if let Some(selected) = selected {
                        family = selected;
                        b"ok\n"
                    } else {
                        b"error invalid value\n"
                    }
                }
                b"verbosity" => {
                    match std::str::from_utf8(value).ok().and_then(|s| s.trim_start_matches(' ').parse::<i32>().ok()) {
                        Some(level) => {
                            verbose = level > 1;
                            b"ok\n"
                        }
                        None => b"error invalid value\n",
                    }
                }
                _ => b"unsupported\n",
            };
            out.write_all(answer).map_err(output_error)?;
        } else if matches!(
            line.as_slice(),
            b"list" | b"list for-push" | b"stateless-connect git-upload-archive" | b"stateless-connect git-upload-pack"
        ) {
            let version = transfer::version(config)?;
            let push = line == b"list for-push";
            let list = push || line == b"list";
            // Only the last service is cached. Never reuse receiver refs for upload negotiation.
            if let Some((_, previous)) = refs.take_if(|(previous, _)| *previous != push) {
                previous.finish().map_err(transfer::transport_error)?;
            }
            let listing = if let Some((_, listing)) = refs.take() {
                listing
            } else {
                let settings = authenticated(url, family)?;
                let target = transfer::anonymize(url);
                if push {
                    settings.list_for_push(cwd, &target, version, normal_ref)
                } else {
                    settings.list_refs(cwd, &target, version)
                }
                .map_err(transfer::transport_error)?
            };
            if list {
                listing.write(out, object_format).map_err(output_error)?;
            } else if listing.legacy() {
                out.write_all(b"fallback\n").map_err(output_error)?;
            } else {
                listing
                    .connect(line.ends_with(b"git-upload-archive"), verbose, family, &mut input, out)
                    .map_err(transfer::transport_error)?;
                return Ok(ExitStatus::Success);
            }
            refs = Some((push, listing));
        } else {
            // A line read from stdin cannot select another host or replace a file.
            let name = line
                .strip_prefix(b"get ")
                .and_then(|s| s.strip_prefix(resource))
                .and_then(|s| s.strip_prefix(b" "))
                .ok_or_else(|| Error::invalid("expected get <same-url> <filename>"))?;
            if name.is_empty() || name.contains(&b'/') || matches!(name, b"." | b"..") {
                return Err(Error::invalid("expected a filename in the current directory"));
            }
            if let Some((_, listing)) = refs.take() {
                listing.finish().map_err(transfer::transport_error)?;
            }
            let file = cwd.join(OsStr::from_bytes(name));
            let options = authenticated(resource, family)?;
            crate::effects::download::Download::get(options, cwd, resource, &file)?;
            out.write_all(b"\n").map_err(output_error)?;
        }
        out.flush().map_err(output_error)?;
    }
}
