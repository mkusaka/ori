//! Only the server that bound this socket may remove it. Keep the accepted
//! connection alive through unlink so an exit reply also confirms cleanup.
use super::{Credential, address, directory};
use crate::{ExitStatus, Standalone};
use fori_core::{Error, Result, watch};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufReader, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Socket {
    path: PathBuf,
    dev: u64,
    ino: u64,
}
impl Drop for Socket {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.file_type().is_socket() && m.dev() == self.dev && m.ino() == self.ino)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn serve(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (path, debug) = match args {
        [path] => (Path::new(path), false),
        [debug, path] if debug == "--debug" => (Path::new(path), true),
        _ => return Ok(ExitStatus::Usage),
    };
    directory(path)?;
    let addr = address(path, &ctx.cwd);
    let listener = UnixListener::bind(addr).map_err(|e| Error::io("bind", path, e))?;
    let meta = fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))?;
    let guard = Socket { path: path.to_owned(), dev: meta.dev(), ino: meta.ino() };
    let null = File::options().write(true).open("/dev/null").map_err(|e| Error::io("open", "/dev/null", e))?;
    ctx.out.write_all(b"ok\n").and_then(|()| ctx.out.flush()).map_err(crate::output_error)?;
    rustix::stdio::dup2_stdout(&null).map_err(|e| Error::io("redirect", "stdout", e.into()))?;
    if !debug {
        rustix::stdio::dup2_stderr(&null).map_err(|e| Error::io("redirect", "stderr", e.into()))?;
    }
    let connection = listen(listener).map_err(|e| Error::io("serve", path, e))?;
    drop(guard);
    drop(connection);
    Ok(ExitStatus::Success)
}

struct Entry {
    value: Credential,
    until: Instant,
}
fn listen(listener: UnixListener) -> io::Result<Option<UnixStream>> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut idle = Instant::now();
    loop {
        let now = Instant::now();
        let before = entries.len();
        entries.retain(|e| e.until > now);
        if entries.len() != before {
            idle = now;
        }
        let wait = entries
            .iter()
            .map(|e| e.until.saturating_duration_since(now))
            .min()
            .unwrap_or_else(|| Duration::from_secs(30).saturating_sub(idle.elapsed()));
        if wait.is_zero() {
            return Ok(None);
        }
        let timeout = Timespec::try_from(wait).map_err(io::Error::other)?;
        if poll(&mut [PollFd::new(&listener, PollFlags::IN)], Some(&timeout))? == 0 {
            continue;
        }
        let (client, _) = listener.accept()?;
        if watch::check_peer(&client).is_err() {
            continue;
        }
        let count = entries.len();
        if let Ok(true) = request(&client, &mut entries) {
            return Ok(Some(client));
        }
        if entries.len() != count {
            idle = Instant::now();
        }
    }
}

fn request(mut client: &UnixStream, entries: &mut Vec<Entry>) -> Result<bool> {
    let mut input = BufReader::new(watch::reader(client));
    let mut action = Vec::new();
    let mut timeout = Vec::new();
    super::super::line(&mut input, &mut action)?;
    super::super::line(&mut input, &mut timeout)?;
    let Some(seconds) =
        timeout.strip_prefix(b"timeout=").and_then(|s| std::str::from_utf8(s).ok()).and_then(|s| s.parse::<i32>().ok())
    else {
        return Ok(false);
    };
    let c = Credential::read(&mut input)?;
    match action.as_slice() {
        b"action=exit" => return Ok(true),
        b"action=erase" => entries.retain(|e| !c.matches(&e.value, true)),
        b"action=store"
            if seconds >= 0
                && !c.meta.ephemeral
                && ((c.username.is_some() && c.password.is_some())
                    || c.credential.is_some()
                    || c.meta.auth.is_some()) =>
        {
            if let Some(until) = Instant::now().checked_add(Duration::from_secs(seconds as u64)) {
                entries.retain(|e| !c.matches(&e.value, false));
                entries.push(Entry { value: c, until });
            }
        }
        b"action=get" => {
            if let Some(e) = entries.iter().find(|e| c.matches(&e.value, false)) {
                let v = &e.value;
                let mut send = |key: &[u8], value: Option<&[u8]>| -> Result<()> {
                    if let Some(bytes) = value {
                        for data in [key, b"=", bytes, b"\n"] {
                            client.write_all(data).map_err(|e| Error::io("write", "credential socket", e))?;
                        }
                    }
                    Ok(())
                };
                send(b"capability[]", Some(b"authtype"))?;
                send(b"username", v.username.as_deref())?;
                send(b"password", v.password.as_deref())?;
                if c.meta.initial.auth {
                    send(b"authtype", v.meta.auth.as_deref())?;
                    send(b"credential", v.credential.as_deref())?;
                }
                if let Some(t) = v.meta.expiry {
                    send(b"password_expiry_utc", Some(t.to_string().as_bytes()))?;
                }
                send(b"oauth_refresh_token", v.meta.token.as_deref())?;
            }
        }
        _ => (),
    }
    Ok(false)
}
