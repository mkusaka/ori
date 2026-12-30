//! A diagnostic describes the spelling seen by connect.c, not a usable endpoint.
//! In particular, an invalid port can be part of the displayed host.
use crate::{Context, ExitStatus, transfer};
use fori_core::{Error, Result};
use std::os::unix::ffi::OsStrExt;

pub(super) fn run(ctx: &mut Context<'_>, url: &[u8]) -> Result<ExitStatus> {
    transfer::version(&ctx.repo.config)?;
    let decoded;
    let (protocol, address, separator) = if let Some(i) = url.windows(3).position(|s| s == b"://") {
        let protocol = match &url[..i] {
            b"ssh" | b"git+ssh" | b"ssh+git" => "ssh",
            b"git" => "git",
            b"file" => "file",
            _ => return Err(Error::invalid("unsupported protocol")),
        };
        // Decode once, before locating the path: even its leading slash can be escaped.
        decoded = decode(&url[i + 3..])?;
        (protocol, decoded.as_bytes(), Some(b'/'))
    } else if url.iter().take_while(|&&b| b != b'/').any(|&b| b == b':') {
        ("ssh", url, Some(b':'))
    } else {
        ("file", url, None)
    };
    let end = brackets(address).map_or(0, |(_, close)| close);
    let split = match separator {
        Some(sep) => end + address[end..].iter().position(|&b| b == sep).ok_or_else(no_path)?,
        None if address.is_empty() => return Err(no_path()),
        None => end,
    };
    let (authority, mut path) = address.split_at(split);
    if separator == Some(b':') {
        path = &path[1..];
    }
    if protocol != "file" && path.get(1) == Some(&b'~') {
        path = &path[1..];
    }
    let mut out = [b"Diag: url=".as_slice(), url, b"\nDiag: protocol=", protocol.as_bytes()].concat();
    if protocol == "ssh" {
        if path.starts_with(b"-") {
            return Err(Error::invalid("strange pathname blocked"));
        }
        if !transfer::allowed(&ctx.repo.config, "ssh", true)? {
            return Err(Error::invalid("transport 'ssh' not allowed"));
        }
        let (host, port) = ssh_host(authority);
        out.extend_from_slice(b"\nDiag: userandhost=");
        out.extend_from_slice(&host);
        out.extend_from_slice(b"\nDiag: port=");
        out.extend_from_slice(port.unwrap_or(b"NONE"));
    } else {
        out.extend_from_slice(b"\nDiag: hostandport=");
        out.extend_from_slice(authority);
    }
    out.extend_from_slice(b"\nDiag: path=");
    out.extend_from_slice(path);
    out.push(b'\n');
    ctx.out.write_all(&out).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn no_path() -> Error {
    Error::invalid("no path specified; see 'git help pull' for valid url syntax")
}

fn decode(address: &[u8]) -> Result<std::ffi::OsString> {
    // Git's URL display leaves %00 literal. Never pass a NUL through the endpoint decoder.
    if !address.windows(3).any(|w| w == b"%00") {
        return fori_net::endpoint::decode(address);
    }
    let mut escaped = Vec::with_capacity(address.len());
    for (i, &b) in address.iter().enumerate() {
        escaped.push(b);
        if address[i..].starts_with(b"%00") {
            escaped.extend_from_slice(b"25");
        }
    }
    fori_net::endpoint::decode(&escaped)
}

fn brackets(address: &[u8]) -> Option<(usize, usize)> {
    let start = address.windows(2).position(|s| s == b"@[").map_or(0, |i| i + 1);
    let inner = address[start..].strip_prefix(b"[")?;
    Some((start, start + 1 + inner.iter().position(|&b| b == b']')?))
}

fn ssh_host(authority: &[u8]) -> (Vec<u8>, Option<&[u8]>) {
    if let Some((open, close)) = brackets(authority) {
        let user = &authority[..open];
        let address = &authority[open + 1..close];
        let (_, port) = split_port(&authority[close + 1..]);
        // Git tries a second split on the unwrapped host if there was no outer port.
        if port.is_none()
            && !user.contains(&b':')
            && let (name, Some(inner)) = split_port(address)
        {
            return ([user, name].concat(), Some(inner));
        }
        ([user, address].concat(), port)
    } else {
        let (host, port) = split_port(authority);
        (host.to_vec(), port)
    }
}

fn split_port(host: &[u8]) -> (&[u8], Option<&[u8]>) {
    let Some(colon) = host.iter().position(|&b| b == b':') else { return (host, None) };
    let port = &host[colon + 1..];
    if port.is_empty() {
        return (&host[..colon], None);
    }
    let number = std::str::from_utf8(port)
        .ok()
        .and_then(|s| s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']).parse::<i32>().ok());
    if number.is_some_and(|n| (0..=65535).contains(&n)) { (&host[..colon], Some(port)) } else { (host, None) }
}
