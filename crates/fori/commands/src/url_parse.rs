//! Extract normalized Git URL components without contacting the remote.
use crate::{ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut iter = args.iter().map(|a| a.as_bytes());
    let mut component = None;
    let mut urls = Vec::new();
    while let Some(arg) = iter.next() {
        match arg {
            b"--" => {
                urls.extend(iter);
                break;
            }
            b"-c" | b"--component" => {
                let Some(c) = iter.next() else { return Ok(ExitStatus::Usage) };
                component = Some(c);
            }
            b"--no-component" => component = None,
            a if a.starts_with(b"-c") => component = a.strip_prefix(b"-c"),
            a if a.starts_with(b"--component=") => component = a.strip_prefix(b"--component="),
            a if a.starts_with(b"-") => return Err(Error::unsupported("url-parse option")),
            a => urls.push(a),
        }
    }
    if urls.is_empty() {
        // Usage from Git builtin/url-parse.c.
        eprintln!(
            "usage: git url-parse [-c <component>] [--] <url>...\n\n    -c, --[no-]component <component>\n                          which URL component to extract\n"
        );
        return Ok(ExitStatus::Usage);
    }
    if let Some(c) = component
        && !matches!(c, b"scheme" | b"host" | b"port" | b"user" | b"password" | b"path")
    {
        return Err(Error::invalid(format!("invalid git URL component '{}'", String::from_utf8_lossy(c))));
    }
    if urls.iter().any(|u| {
        u.iter().any(|b| !b.is_ascii() || b.is_ascii_control() || b"%<>\"{}|\\^`".contains(b))
            || (u.contains(&b':') && u.contains(&b' '))
    }) {
        return Err(Error::unsupported("escaped or non-ASCII Git URL"));
    }
    for url in urls {
        let parsed = parse(url)?;
        let Some(component) = component else { continue };
        let part = match component {
            b"scheme" => &parsed.scheme,
            b"host" => &parsed.host,
            b"port" => parsed.port,
            b"user" => parsed.user,
            b"password" => parsed.password,
            _ => &parsed.path,
        };
        ctx.out.write_all(part).and_then(|_| ctx.out.write_all(b"\n")).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

struct Url<'a> {
    scheme: Vec<u8>,
    host: Vec<u8>,
    port: &'a [u8],
    user: &'a [u8],
    password: &'a [u8],
    path: Vec<u8>,
}
fn separate(data: &[u8], at: usize) -> Result<(&[u8], &[u8])> {
    let (head, rest) = data.split_at_checked(at).ok_or_else(|| Error::invalid("invalid URL offset"))?;
    Ok((head, rest.get(1..).ok_or_else(|| Error::invalid("missing URL separator"))?))
}

fn parse(url: &[u8]) -> Result<Url<'_>> {
    let text = String::from_utf8_lossy(url);
    let invalid = |why: &str| Error::invalid(format!("invalid git URL '{text}': {why}"));
    if url.iter().find(|&&b| matches!(b, b':' | b'/')) != Some(&b':') {
        let advice = if url.starts_with(b"/") {
            format!("'file://{text}'")
        } else {
            "a 'file://' URL with an absolute path".to_string()
        };
        return Err(Error::invalid(format!("'{text}' is not a URL; if you meant a local repository, use {advice}")));
    }
    let (scheme, rest, scp) = if let Some(i) = url.windows(3).position(|s| s == b"://") {
        let (scheme, tail) = separate(url, i)?;
        if !scheme.first().is_some_and(u8::is_ascii_alphabetic)
            || scheme.iter().any(|b| !b.is_ascii_alphanumeric() && !b"+.-".contains(b))
        {
            return Err(invalid("invalid scheme name or missing '://' suffix"));
        }
        (scheme.to_ascii_lowercase(), tail.strip_prefix(b"//").unwrap_or_default(), false)
    } else {
        (b"ssh".to_vec(), url, true)
    };
    let rest = rest.split(|&b| matches!(b, b'?' | b'#')).next().unwrap_or_default();
    let (authority, path) = if scp {
        let mut bracket = false;
        let cut = rest
            .iter()
            .position(|&b| match b {
                b'[' => {
                    bracket = true;
                    false
                }
                b']' => {
                    bracket = false;
                    false
                }
                b':' => !bracket,
                _ => false,
            })
            .ok_or_else(|| invalid("invalid characters in host name"))?;
        let (authority, path) = separate(rest, cut)?;
        (authority, path.strip_prefix(b"/").unwrap_or(path))
    } else if let Some(i) = rest.iter().position(|&b| b == b'/') {
        separate(rest, i)?
    } else {
        (rest, b"".as_slice())
    };
    let (user, password, mut addr) = if let Some(at) = authority.iter().position(|&b| b == b'@') {
        let (auth, host) = separate(authority, at)?;
        let (user, password) = if let Some(i) = auth.iter().position(|&b| b == b':') {
            separate(auth, i)?
        } else {
            (auth, b"".as_slice())
        };
        (user, password, host)
    } else {
        (b"".as_slice(), b"".as_slice(), authority)
    };
    if scp
        && let Some(inner) = addr.strip_prefix(b"[").and_then(|s| s.strip_suffix(b"]"))
        && inner.iter().filter(|&&b| b == b':').count() <= 1
    {
        addr = inner;
    }
    if addr.iter().any(|b| !b.is_ascii_alphanumeric() && !b".-_[:]".contains(b)) {
        return Err(invalid("invalid characters in host name"));
    }
    let (host, mut port) = if !addr.ends_with(b"]")
        && let Some(i) = addr.iter().rposition(|&b| b == b':')
    {
        separate(addr, i)?
    } else {
        (addr, b"".as_slice())
    };
    if host.is_empty() && scheme != b"file" {
        return Err(invalid("missing host and scheme is not 'file:'"));
    }
    if !port.is_empty() {
        while let Some(tail) = port.strip_prefix(b"0") {
            port = tail;
        }
        if !port.iter().all(u8::is_ascii_digit)
            || std::str::from_utf8(port).ok().and_then(|s| s.parse::<u16>().ok()).is_none()
        {
            return Err(invalid("invalid port number"));
        }
        if matches!((scheme.as_slice(), port), (b"http", b"80") | (b"https", b"443")) {
            port = b"";
        }
    }
    let mut parts = Vec::new();
    let mut segments = path.split(|&b| b == b'/').peekable();
    while let Some(segment) = segments.next() {
        match segment {
            b".." | b"." => {
                if segment == b".." && parts.pop().is_none() {
                    return Err(invalid("invalid '..' path segment"));
                }
                if segments.peek().is_none() {
                    parts.push(b"".as_slice());
                }
            }
            _ => parts.push(segment),
        }
    }
    let relative = matches!(scheme.as_slice(), b"git" | b"ssh" | b"git+ssh" | b"ssh+git")
        && parts.first().is_some_and(|p| p.starts_with(b"~"));
    let mut normalized = Vec::new();
    for (i, part) in parts.into_iter().enumerate() {
        if i != 0 || !relative {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(part);
    }
    Ok(Url { scheme, host: host.to_ascii_lowercase(), port, user, password, path: normalized })
}
