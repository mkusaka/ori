//! Git's line protocol over a private local socket. Authenticate both ends
//! before sending any fields, even with an explicitly supplied socket name.
use super::Credential;
use crate::{ExitStatus, Standalone, output_error};
use fori_core::{Error, Result, watch};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

mod daemon;
pub(crate) use daemon::serve;

fn default_path() -> Result<PathBuf> {
    let home = env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(old) = home.as_ref().map(|h| h.join(".git-credential-cache"))
        && old.is_dir()
    {
        return Ok(old.join("socket"));
    }
    let base = env::var_os("XDG_CACHE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".cache")))
        .ok_or_else(|| Error::invalid("unable to find a suitable socket path; use --socket"))?;
    Ok(base.join("git/credential/socket"))
}

// A relative spelling avoids the small sockaddr_un limit in deeply nested
// worktrees. Never change process-wide cwd to connect to a socket.
fn address<'a>(socket: &'a Path, cwd: &Path) -> &'a Path {
    socket.strip_prefix(cwd).unwrap_or(socket)
}

fn directory(socket: &Path) -> Result<&Path> {
    let parent = socket
        .parent()
        .filter(|_| socket.is_absolute())
        .ok_or_else(|| Error::invalid("socket directory must be an absolute path"))?;
    DirBuilder::new().recursive(true).mode(0o700).create(parent).map_err(|e| Error::io("create", parent, e))?;
    let meta = fs::metadata(parent).map_err(|e| Error::io("stat", parent, e))?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(Error::invalid("credential cache directory is not private"));
    }
    Ok(parent)
}

fn spawn(socket: &Path) -> Result<()> {
    let parent = directory(socket)?;
    let exe = env::current_exe().map_err(|e| Error::io("find", "fori", e))?;
    let mut daemon = Command::new(exe)
        .arg("credential-cache--daemon")
        .arg(socket)
        .current_dir(parent)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io("spawn", socket, e))?;
    let mut ok = [0; 3];
    if let Some(mut ready) = daemon.stdout.take()
        && ready.read_exact(&mut ok).is_ok()
        && &ok == b"ok\n"
    {
        return Ok(());
    }
    let _ = fori_core::child::wait(&mut daemon);
    Err(Error::invalid("credential cache daemon did not start"))
}

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut args = args.iter().map(|a| a.as_bytes());
    let mut socket = None;
    let mut op = None;
    let mut timeout = 900i32;
    while let Some(a) = args.next() {
        if a == b"--socket" || a.starts_with(b"--socket=") {
            let Some(v) = a.strip_prefix(b"--socket=").or_else(|| args.next()) else { return Ok(ExitStatus::Usage) };
            socket = Some(Path::new(OsStr::from_bytes(v)).to_owned());
        } else if a == b"--timeout" || a.starts_with(b"--timeout=") {
            let Some(t) = a
                .strip_prefix(b"--timeout=")
                .or_else(|| args.next())
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| s.parse().ok())
            else {
                return Ok(ExitStatus::Usage);
            };
            timeout = t;
        } else if a.starts_with(b"-") || op.replace(a).is_some() {
            return Ok(ExitStatus::Usage);
        }
    }
    let Some(op) = op else { return Ok(ExitStatus::Usage) };
    if op == b"capability" {
        ctx.out.write_all(b"version 0\ncapability authtype\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if !matches!(op, b"store" | b"get" | b"erase" | b"exit") {
        return Ok(ExitStatus::Success);
    }
    let path = match socket {
        Some(p) => p,
        None => default_path()?,
    };
    if !path.is_absolute() {
        return Err(Error::invalid("socket directory must be an absolute path"));
    }
    let addr = address(&path, &ctx.cwd);
    let mut data = Vec::new();
    if op != b"exit" {
        io::stdin()
            .lock()
            .take(super::LIMIT + 1)
            .read_to_end(&mut data)
            .map_err(|e| Error::io("read", "credential", e))?;
        if data.len() as u64 > super::LIMIT {
            return Err(Error::invalid("credential record too long"));
        }
    }
    let mut stream = match UnixStream::connect(addr) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            if op != b"store" {
                return Ok(ExitStatus::Success);
            }
            let startup = spawn(&path);
            match UnixStream::connect(addr) {
                Ok(s) => s,
                Err(e) => {
                    startup?;
                    return Err(Error::io("connect", &path, e));
                }
            }
        }
        Err(e) => return Err(Error::io("connect", &path, e)),
    };
    let relay = || -> io::Result<()> {
        watch::check_peer(&stream)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(b"action=")?;
        stream.write_all(op)?;
        write!(stream, "\ntimeout={timeout}\n")?;
        stream.write_all(&data)?;
        stream.shutdown(Shutdown::Write)?;
        io::copy(&mut stream.take(super::LIMIT + 1024), ctx.out)?;
        Ok(())
    };
    relay().map_err(|e| Error::io("relay", &path, e))?;
    Ok(ExitStatus::Success)
}
