//! Resolve the transport before applying protocol policy or launching a child.
mod proxy;
use crate::process::{Service, Ssh, Upload, Version};
use crate::session::Negotiated;
use fori_core::{Error, Result};
pub use proxy::Git;
use std::process::Command;
use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Endpoint {
    Local(PathBuf),
    File(PathBuf),
    External { command: OsString, parameters: Option<OsString> },
    Git(Git),
    Http,
    Https,
    Ssh { host: OsString, port: Option<u16>, path: OsString },
}

pub(crate) fn decode(bytes: &[u8]) -> Result<OsString> {
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if let (b'%', [a, b, tail @ ..]) = (b, tail)
            && let (Some(hi), Some(lo)) = (char::from(*a).to_digit(16), char::from(*b).to_digit(16))
        {
            decoded.push(((hi << 4) | lo) as u8);
            rest = tail;
        } else {
            decoded.push(b);
        }
    }
    if decoded.contains(&0) {
        return Err(Error::invalid("NUL in remote URL"));
    }
    Ok(OsString::from_vec(decoded))
}

fn split(bytes: &[u8], sep: u8) -> Option<(&[u8], &[u8])> {
    let mut parts = bytes.splitn(2, |&b| b == sep);
    Some((parts.next()?, parts.next()?))
}

fn host_part(input: &[u8]) -> Result<(OsString, &[u8])> {
    let mut host = Vec::new();
    let mut rest = input;
    if let Some(open) = input.iter().take_while(|&&b| b != b':').position(|&b| b == b'[') {
        let (user, bracketed) = input.split_at(open);
        if !user.is_empty() && !user.ends_with(b"@") {
            return Err(Error::invalid("invalid bracketed SSH host"));
        }
        let Some((addr, tail)) = bracketed.split_first().and_then(|(_, b)| split(b, b']')) else {
            return Err(Error::invalid("unterminated SSH host"));
        };
        host.extend_from_slice(user);
        host.extend_from_slice(addr);
        rest = tail;
    }
    let (name, after) = split(rest, b':').unwrap_or((rest, &[]));
    host.extend_from_slice(name);
    Ok((OsString::from_vec(host), after))
}

// Git connect.c:get_host_and_port. A bare IPv6 literal has no port;
// brackets can surround just the address or the whole user@address.
fn ssh_target(authority: &[u8], path: OsString) -> Result<Endpoint> {
    let (user, server) = if authority.starts_with(b"[") {
        (&[][..], authority)
    } else {
        authority
            .iter()
            .rposition(|&b| b == b'@')
            .and_then(|i| authority.split_at_checked(i + 1))
            .unwrap_or((&[], authority))
    };
    let (host, port) = if !server.starts_with(b"[") && server.iter().filter(|&&b| b == b':').nth(1).is_some() {
        (OsStr::from_bytes(server).to_owned(), &[][..])
    } else {
        host_part(server)?
    };
    let host = if user.is_empty() { host } else { OsString::from_vec([user, host.as_bytes()].concat()) };
    let port = if port.is_empty() {
        None
    } else {
        Some(
            std::str::from_utf8(port)
                .ok()
                .and_then(|p| p.parse().ok())
                .ok_or_else(|| Error::invalid("invalid SSH port"))?,
        )
    };
    let path = match path.as_bytes() {
        [b'/', tail @ ..] if tail.starts_with(b"~") => OsStr::from_bytes(tail).to_owned(),
        _ => path,
    };
    Ok(Endpoint::Ssh { host, port, path })
}

impl Endpoint {
    pub fn parse(url: &[u8]) -> Result<Self> {
        if url.is_empty() || url.contains(&0) {
            return Err(Error::invalid("invalid remote URL"));
        }
        let Some((scheme, tail)) = split(url, b':').filter(|(s, _)| !s.contains(&b'/')) else {
            return Ok(Self::Local(PathBuf::from(OsStr::from_bytes(url))));
        };
        if let Some(command) = url.strip_prefix(b"ext::") {
            return Ok(Self::External { command: OsStr::from_bytes(command).to_owned(), parameters: None });
        }
        if tail.starts_with(b":") && !scheme.contains(&b'[') {
            return Err(Error::unsupported("remote helpers"));
        }
        let Some(uri) = tail.strip_prefix(b"//") else {
            let (host, path) = host_part(url)?;
            return ssh_target(host.as_bytes(), OsStr::from_bytes(path).to_owned());
        };
        match scheme {
            b"https" => return Ok(Self::Https),
            b"http" => return Ok(Self::Http),
            b"git" | b"file" | b"ssh" | b"git+ssh" | b"ssh+git" => {}
            _ => return Err(Error::unsupported("remote URL scheme")),
        }
        let slash = uri.iter().position(|&c| c == b'/').ok_or_else(|| Error::invalid("missing repository path"))?;
        let (authority, path) = uri.split_at(slash);
        let path = decode(path)?;
        if scheme == b"git" {
            return Git::new(decode(authority)?, path).map(Self::Git);
        }
        if scheme == b"file" {
            return Ok(Self::File(path.into()));
        }
        ssh_target(decode(authority)?.as_bytes(), path)
    }

    pub fn protocol(&self) -> &'static str {
        match self {
            Self::Local(_) | Self::File(_) => "file",
            Self::Ssh { .. } => "ssh",
            Self::External { .. } => "ext",
            Self::Git(_) => "git",
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub fn open(&self, cwd: &Path, ssh: &Ssh, version: Version) -> io::Result<Negotiated> {
        self.connect(cwd, ssh, Service::Fetch(version))
    }

    /// Only the client's configured upload command is shell text. The
    /// repository argument is passed separately or quoted by the SSH driver.
    pub fn open_upload(&self, cwd: &Path, ssh: &Ssh, version: Version, command: &OsStr) -> io::Result<Negotiated> {
        self.connect(cwd, ssh, Service::Custom(version, command))
    }

    pub fn open_push(&self, cwd: &Path, ssh: &Ssh) -> io::Result<Negotiated> {
        self.open_push_version(cwd, ssh, Version::V0, None)
    }

    pub fn open_push_version(
        &self,
        cwd: &Path,
        ssh: &Ssh,
        version: Version,
        command: Option<&OsStr>,
    ) -> io::Result<Negotiated> {
        let service = command.map_or(Service::Push(version), |program| Service::Custom(version, program));
        self.connect(cwd, ssh, service)
    }

    fn connect(&self, cwd: &Path, ssh: &Ssh, service: Service<'_>) -> io::Result<Negotiated> {
        self.connect_at_depth(cwd, ssh, service, None)
    }

    /// Propagate the recursion bound to local promisor servers without
    /// changing the environment of this process or unrelated operations.
    pub fn open_lazy(
        &self,
        cwd: &Path,
        ssh: &Ssh,
        version: Version,
        upload: Option<&OsStr>,
        depth: u8,
    ) -> io::Result<Negotiated> {
        let service = upload.map_or(Service::Fetch(version), |program| Service::Custom(version, program));
        self.connect_at_depth(cwd, ssh, service, Some(depth))
    }

    fn connect_at_depth(
        &self,
        cwd: &Path,
        ssh: &Ssh,
        service: Service<'_>,
        depth: Option<u8>,
    ) -> io::Result<Negotiated> {
        let upload = match self {
            Self::Local(path) | Self::File(path) => {
                let mut command = if let Service::Custom(_, program) = service {
                    let mut script = program.to_owned();
                    script.push(" \"$@\"");
                    let mut shell = Command::new("/bin/sh");
                    shell.arg("-c").arg(script).arg(program);
                    shell
                } else {
                    Command::new(service.program())
                };
                fori_core::child::prepare_path(&mut command);
                command.current_dir(cwd);
                if let Some(depth) = depth {
                    command.env("GIT_INTERNAL_LAZY_FETCH_DEPTH", depth.to_string());
                }
                Upload::local_version(command, path, service.version())?
            }
            Self::Ssh { host, port, path } => ssh.service(host, *port, path, service, cwd)?,
            Self::External { command, parameters } => {
                Upload::external(cwd, command, service.program(), parameters.as_deref())?
            }
            Self::Git(git) => git.open(cwd, service, ssh.family)?,
            Self::Http | Self::Https => return Err(crate::unsupported("HTTP transport requires configured session")),
        };
        Negotiated::start(upload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() -> Result<()> {
        assert_eq!(Endpoint::parse(b"./a:b")?, Endpoint::Local("./a:b".into()));
        assert_eq!(Endpoint::parse(b"file:///a%20b")?, Endpoint::File("/a b".into()));
        assert_eq!(
            Endpoint::parse(b"host:dir/%20")?,
            Endpoint::Ssh { host: "host".into(), port: None, path: "dir/%20".into() }
        );
        assert_eq!(
            Endpoint::parse(b"[myhost:123]:src")?,
            Endpoint::Ssh { host: "myhost".into(), port: Some(123), path: "src".into() }
        );
        for url in [b"ssh://user@::1/~me".as_slice(), b"ssh://[user@::1]:/~me", b"user@[::1]:/~me"] {
            assert_eq!(
                Endpoint::parse(url)?,
                Endpoint::Ssh { host: "user@::1".into(), port: None, path: "~me".into() }
            );
        }
        assert_eq!(
            Endpoint::parse(b"ssh://user@[::1]:22/~me/a%20b")?,
            Endpoint::Ssh { host: "user@::1".into(), port: Some(22), path: "~me/a b".into() }
        );
        assert_eq!(Endpoint::parse(b"https://host/repo")?.protocol(), "https");
        for url in [b"unknown::foo".as_slice(), b"ssh://h:99999/x", b"file:///a%00b"] {
            assert!(Endpoint::parse(url).is_err());
        }
        Ok(())
    }
}
