//! Resolve the transport before applying protocol policy or launching a child.
mod proxy;
#[cfg(test)]
mod ssh_tests;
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
    Helper { name: String, address: OsString },
    Git(Git),
    Http,
    Https,
    Ssh { host: OsString, port: Option<String>, path: OsString },
}

pub fn decode(bytes: &[u8]) -> Result<OsString> {
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = memchr::memchr(b'%', rest) {
        decoded.extend_from_slice(&rest[..at]);
        rest = &rest[at + 1..];
        if let [a, b, tail @ ..] = rest
            && let (Some(hi), Some(lo)) = (char::from(*a).to_digit(16), char::from(*b).to_digit(16))
        {
            decoded.push(((hi << 4) | lo) as u8);
            rest = tail;
        } else {
            decoded.push(b'%');
        }
    }
    decoded.extend_from_slice(rest);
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
fn ssh_target(authority: OsString, path: OsString) -> Result<Endpoint> {
    let bytes = authority.as_bytes();
    let (user, server) = if bytes.starts_with(b"[") {
        (&[][..], bytes)
    } else {
        let start = memchr::memrchr(b'@', bytes).map_or(0, |i| i + 1);
        bytes.split_at(start)
    };
    // Both URI decoding and scp-style parsing already own the authority.
    let (host, port) = if memchr::memchr2(b'[', b':', server).is_none()
        || !server.starts_with(b"[") && server.iter().filter(|&&b| b == b':').nth(1).is_some()
    {
        (authority, &[][..])
    } else {
        let (host, port) = host_part(server)?;
        let host = if user.is_empty() { host } else { OsString::from_vec([user, host.as_bytes()].concat()) };
        (host, port)
    };
    let port = if port.is_empty() {
        None
    } else {
        // SSH receives the validated original spelling, including leading zeros.
        Some(
            std::str::from_utf8(port)
                .ok()
                .filter(|p| p.parse::<u16>().is_ok())
                .ok_or_else(|| Error::invalid("invalid SSH port"))?
                .to_owned(),
        )
    };
    let path = if path.as_bytes().starts_with(b"/~") {
        let mut bytes = path.into_vec();
        bytes.remove(0);
        OsString::from_vec(bytes)
    } else {
        path
    };
    Ok(Endpoint::Ssh { host, port, path })
}

impl Endpoint {
    pub fn parse(url: &[u8]) -> Result<Self> {
        match Self::parse_user(url)? {
            Self::Helper { .. } => Err(Error::unsupported("remote helpers")),
            endpoint => Ok(endpoint),
        }
    }

    /// Git url.c:is_urlschemechar also permits an initial digit for older helpers.
    pub fn valid_scheme(scheme: &[u8]) -> bool {
        scheme.first().is_some_and(u8::is_ascii_alphanumeric)
            && scheme.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    }

    fn helper(scheme: &[u8], address: &[u8]) -> Result<Self> {
        // A case-insensitive executable lookup must not turn another spelling into a built-in helper.
        const RESERVED: &[&[u8]] =
            &[b"http", b"https", b"ftp", b"ftps", b"file", b"ssh", b"git", b"git+ssh", b"ssh+git", b"fd", b"ext"];
        if address.is_empty()
            || address.starts_with(b"-")
            || address.iter().any(u8::is_ascii_control)
            || !Self::valid_scheme(scheme)
            || RESERVED.iter().any(|reserved| scheme.eq_ignore_ascii_case(reserved))
        {
            return Err(Error::unsupported("remote helper name or address"));
        }
        Ok(Self::Helper {
            name: String::from_utf8_lossy(scheme).into_owned(),
            address: OsStr::from_bytes(address).to_owned(),
        })
    }

    /// Explicit user transports still require a separate protocol permission check.
    pub fn parse_user(url: &[u8]) -> Result<Self> {
        if url.is_empty() || url.contains(&0) {
            return Err(Error::invalid("invalid remote URL"));
        }
        let Some((scheme, tail)) = split(url, b':').filter(|(s, _)| !s.contains(&b'/')) else {
            return Ok(Self::Local(PathBuf::from(OsStr::from_bytes(url))));
        };
        if let Some(command) = url.strip_prefix(b"ext::") {
            return Ok(Self::External { command: OsStr::from_bytes(command).to_owned(), parameters: None });
        }
        if let Some(address) = tail.strip_prefix(b":")
            && !scheme.contains(&b'[')
        {
            return Self::helper(scheme, address);
        }
        let Some(uri) = tail.strip_prefix(b"//") else {
            let (host, path) = host_part(url)?;
            return ssh_target(host, OsStr::from_bytes(path).to_owned());
        };
        match scheme {
            b"https" => return Ok(Self::Https),
            b"http" => return Ok(Self::Http),
            b"git" | b"file" | b"ssh" | b"git+ssh" | b"ssh+git" => {}
            _ if scheme.eq_ignore_ascii_case(b"rsync") => return Err(Error::unsupported("remote URL scheme")),
            // Unlike name::address, an external URL is passed verbatim, including the scheme.
            _ => return Self::helper(scheme, url),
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
        ssh_target(decode(authority)?, path)
    }

    pub fn protocol(&self) -> &str {
        match self {
            Self::Local(_) | Self::File(_) => "file",
            Self::Ssh { .. } => "ssh",
            Self::External { .. } => "ext",
            Self::Helper { name, .. } => name,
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
        let standard = Service::Push(version);
        let service = match command {
            Some(program) if program != standard.program() => Service::Custom(version, program),
            _ => standard,
        };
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
        let mut upload = match self {
            Self::Local(path) | Self::File(path) => {
                let mut command = if let Service::Custom(_, program) = service {
                    Upload::custom_service(program)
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
            Self::Ssh { host, port, path } => ssh.service(host, port.as_deref(), path, service, cwd)?,
            Self::External { command, parameters } => {
                Upload::external(cwd, command, service.program(), parameters.as_deref())?
            }
            Self::Helper { .. } => return Err(crate::unsupported("remote helper requires policy check")),
            Self::Git(git) => git.open(cwd, service, ssh.family)?,
            Self::Http | Self::Https => return Err(crate::unsupported("HTTP transport requires configured session")),
        };
        // A commandless receive-pack sends no report. Close both pipes before waiting for it.
        if matches!(service, Service::Push(_)) && matches!(self, Self::Local(_) | Self::File(_) | Self::Ssh { .. }) {
            upload.flush_echo = false;
        }
        Negotiated::start(upload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_urls_require_user_policy() -> Result<()> {
        let url = b"sample-2://[::1]/a%2Fb/\xff";
        let helper = Endpoint::Helper { name: "sample-2".into(), address: OsStr::from_bytes(url).to_owned() };
        assert_eq!(Endpoint::parse_user(url)?, helper);
        assert_eq!(Endpoint::parse_user(&[b"sample-2::".as_slice(), url].concat())?, helper);
        assert!(Endpoint::parse(url).is_err());
        for url in [
            b"ext://command".as_slice(),
            b"fd://1",
            b"ftp://host",
            b"ftps://host",
            b"rsync://host",
            b"-option://host",
            b"a_b://host",
            b"sample://host/\n",
            b"sample://host/\0",
        ] {
            assert!(Endpoint::parse_user(url).is_err());
        }
        Ok(())
    }

    #[test]
    fn helper_scheme_spelling() -> Result<()> {
        for name in ["a", "0", "Bridge", "git-2.1", "3Bridge.test+v2"] {
            for (separator, stripped) in [("::", true), ("://", false)] {
                let url = format!("{name}{separator}repo");
                let endpoint = Endpoint::parse_user(url.as_bytes())?;
                assert_eq!(endpoint.protocol(), name);
                let Endpoint::Helper { address, .. } = endpoint else { panic!() };
                assert_eq!(address, OsStr::new(if stripped { "repo" } else { &url }));
                assert!(Endpoint::parse(url.as_bytes()).is_err());
            }
        }
        for name in ["", "+cmd", "-cmd", ".cmd", "a_b", "a b", "a@b", "a%2Fb", "é", "a\nb", "a\\b"] {
            assert!(Endpoint::parse_user(format!("{name}::repo").as_bytes()).is_err());
        }
        for name in ["HTTP", "Https", "fTP", "Ftps", "FILE", "Ssh", "Git", "git+Ssh", "SSH+Git", "Fd", "EXT"] {
            for separator in ["::", "://"] {
                assert!(Endpoint::parse_user(format!("{name}{separator}repo").as_bytes()).is_err());
            }
        }
        Ok(())
    }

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
            Endpoint::Ssh { host: "myhost".into(), port: Some("123".into()), path: "src".into() }
        );
        for url in [b"ssh://user@::1/~me".as_slice(), b"ssh://[user@::1]:/~me", b"user@[::1]:/~me"] {
            assert_eq!(
                Endpoint::parse(url)?,
                Endpoint::Ssh { host: "user@::1".into(), port: None, path: "~me".into() }
            );
        }
        assert_eq!(
            Endpoint::parse(b"ssh://user@[::1]:0022/~me/a%20b")?,
            Endpoint::Ssh { host: "user@::1".into(), port: Some("0022".into()), path: "~me/a b".into() }
        );
        assert_eq!(Endpoint::parse(b"https://host/repo")?.protocol(), "https");
        for url in [b"unknown::foo".as_slice(), b"-bad::foo", b"http::foo", b"ssh://h:99999/x", b"file:///a%00b"] {
            assert!(Endpoint::parse(url).is_err());
        }
        Ok(())
    }
}
