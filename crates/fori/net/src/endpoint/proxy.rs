//! Configured git:// proxy transport. The proxy is a single executable;
//! neither the host nor the path is ever interpreted by a shell.
use super::{Service, Upload};
use crate::{packet::Packet, process::Version};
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
    authority: OsString,
    path: OsString,
    proxy: Option<OsString>,
}

impl Git {
    pub(super) fn new(authority: OsString, path: OsString) -> Result<Self> {
        let raw = authority.as_bytes();
        let mut parts = raw.splitn(2, |&b| b == b':');
        let host = parts.next().unwrap_or_default();
        if host.is_empty()
            || host.starts_with(b"-")
            || raw.iter().chain(path.as_bytes()).any(|&b| matches!(b, b'\r' | b'\n' | 0))
        {
            return Err(Error::invalid("invalid git transport address"));
        }
        if !host.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
            return Err(Error::unsupported("git proxy hostname syntax"));
        }
        if let Some(port) = parts.next()
            && (port.is_empty() || !port.iter().all(u8::is_ascii_digit))
        {
            return Err(Error::invalid("invalid git proxy port"));
        }
        Ok(Self { authority, path, proxy: None })
    }

    pub fn authority(&self) -> &[u8] {
        self.authority.as_bytes()
    }

    pub fn set_proxy(&mut self, command: OsString) -> Result<()> {
        if command.is_empty() {
            return Err(Error::unsupported("direct git transport"));
        }
        self.proxy = Some(command);
        Ok(())
    }

    pub(super) fn open(&self, cwd: &Path, service: Service<'_>) -> io::Result<Upload> {
        let executable = self.proxy.as_ref().ok_or_else(|| crate::unsupported("direct git transport"))?;
        let mut parts = self.authority().splitn(2, |&b| b == b':');
        let host = OsStr::from_bytes(parts.next().unwrap_or_default());
        let port = OsStr::from_bytes(parts.next().unwrap_or(b"9418"));
        let override_host = std::env::var_os("GIT_OVERRIDE_VIRTUAL_HOST");
        let target = override_host.as_deref().unwrap_or(&self.authority).as_bytes();
        if target.iter().chain(service.program().as_bytes()).any(|&b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(crate::invalid("invalid git service request"));
        }
        // Git connect.c:git_connect_git puts protocol parameters after a second NUL.
        let version = match service.version() {
            Version::V0 => b"".as_slice(),
            Version::V1 => b"\0version=1\0",
            Version::V2 => b"\0version=2\0",
        };
        let request =
            [service.program().as_bytes(), b" ", self.path.as_bytes(), b"\0host=", target, b"\0", version].concat();
        let mut wire = Vec::new();
        Packet::Data(&request).encode(&mut wire)?;
        let mut command = Command::new(executable);
        command.current_dir(cwd).arg(host).arg(port);
        let mut upload = Upload::spawn(command)?;
        upload.input.write_all(&wire)?;
        Ok(upload)
    }
}
