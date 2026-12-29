//! Direct and proxied git:// transport. The proxy is a single executable;
//! neither the host nor the path is ever interpreted by a shell.
use super::{Service, Upload};
use crate::{
    packet::Packet,
    process::{Family, Version},
};
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Git {
    authority: String,
    host: std::ops::Range<usize>,
    port: u16,
    path: OsString,
    proxy: Option<(OsString, Option<OsString>)>,
    pub verbose: bool,
}

impl Git {
    pub(super) fn new(authority: OsString, path: OsString) -> Result<Self> {
        if authority.as_bytes().iter().chain(path.as_bytes()).any(u8::is_ascii_control) {
            return Err(Error::invalid(
                "newline is forbidden in git:// hosts and repo paths, as are other control characters",
            ));
        }
        let invalid = || Error::invalid("invalid git transport address");
        let authority = authority.into_string().map_err(|_| invalid())?;
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (addr, suffix) = rest.split_once(']').ok_or_else(invalid)?;
            addr.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
            let port = if suffix.is_empty() { "" } else { suffix.strip_prefix(':').ok_or_else(invalid)? };
            (1..1 + addr.len(), port)
        } else if authority.parse::<std::net::Ipv6Addr>().is_ok() {
            (0..authority.len(), "")
        } else {
            let (host, port) = authority.split_once(':').unwrap_or((&authority, ""));
            if host.is_empty()
                || host.starts_with('-')
                || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            {
                return Err(invalid());
            }
            (0..host.len(), port)
        };
        let port = if port.is_empty() {
            9418
        } else {
            port.parse::<u16>().map_err(|_| Error::invalid("invalid git transport port"))?
        };
        Ok(Self { authority, host, port, path, proxy: None, verbose: false })
    }

    pub fn authority(&self) -> &[u8] {
        self.authority.as_bytes()
    }

    pub fn set_proxy(&mut self, command: OsString, parameters: Option<OsString>) {
        self.proxy = (!command.is_empty()).then_some((command, parameters));
    }

    pub(super) fn open(&self, cwd: &Path, service: Service<'_>, family: Option<Family>) -> io::Result<Upload> {
        let host = &self.authority[self.host.clone()];
        let override_host = std::env::var_os("GIT_OVERRIDE_VIRTUAL_HOST");
        let target = override_host.as_deref().unwrap_or_else(|| OsStr::new(&self.authority)).as_bytes();
        if target.iter().chain(service.program().as_bytes()).any(u8::is_ascii_control) {
            return Err(crate::invalid("invalid git service request"));
        }
        // Git connect.c:git_connect_git puts protocol parameters after a second NUL.
        let version = match service.version() {
            Version::V0 => b"".as_slice(),
            Version::V1 => b"\0version=1\0",
            Version::V2 => b"\0version=2\0",
        };
        let path = self.path.as_bytes();
        let path = if path.starts_with(b"/~") { &path[1..] } else { path };
        let request = [service.program().as_bytes(), b" ", path, b"\0host=", target, b"\0", version].concat();
        let mut wire = Vec::new();
        Packet::Data(&request).encode(&mut wire)?;
        let mut upload = if let Some((executable, parameters)) = &self.proxy {
            let mut command = Command::new(executable);
            command.current_dir(cwd).arg(host).arg(self.port.to_string());
            Upload::spawn_inherited(command, parameters.as_deref())?
        } else {
            Upload::daemon(host, self.port, family, self.verbose)?
        };
        upload.input.write_all(&wire)?;
        crate::packet::sent(&wire);
        Ok(upload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::Endpoint;

    #[test]
    fn daemon_address() -> Result<()> {
        let Endpoint::Git(git) = Endpoint::parse(b"git://[::1]:1234/repo")? else { panic!() };
        assert_eq!(&git.authority[git.host], "::1");
        assert_eq!(git.port, 1234);
        for url in [
            b"git://host:65536/repo".as_slice(),
            b"git://[::1]x/repo",
            b"git://host%0a/repo",
            b"git://host/r%09epo",
            b"git://host/repo%7f",
        ] {
            assert!(Endpoint::parse(url).is_err());
        }
        Ok(())
    }

    #[test]
    fn daemon_request() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use std::{io::Read, net::TcpListener};
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let git = Git::new(address.to_string().into(), "/repo".into())?;
        let mut client = git.open(Path::new("."), Service::Fetch(Version::V2), Some(Family::V4))?;
        let (mut peer, _) = listener.accept()?;
        let mut request = Vec::new();
        Packet::Data(format!("git-upload-pack /repo\0host={address}\0\0version=2\0").as_bytes())
            .encode(&mut request)?;
        let mut received = vec![0; request.len()];
        peer.read_exact(&mut received)?;
        assert_eq!(received, request);
        peer.write_all(b"0000")?;
        let mut response = [0; 4];
        client.output.read_exact(&mut response)?;
        assert_eq!(&response, b"0000");
        client.finish()?;
        Ok(())
    }
}
