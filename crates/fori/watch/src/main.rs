//! One per-user watcher, independent of any repository's lifetime.
#![forbid(unsafe_code)]

mod journal;
mod roots;
mod suffix;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(test)]
mod tests;

use fori_core::watch::{Query, check_peer, private_dir, reader};
use roots::Roots;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixListener,
    },
    time::Duration,
};

fn serve(listener: &UnixListener, idle: Duration) -> io::Result<()> {
    let mut roots = None;
    let timeout = Timespec::try_from(idle).map_err(io::Error::other)?;
    loop {
        let mut wait = [PollFd::new(listener, PollFlags::IN)];
        if poll(&mut wait, Some(&timeout))? == 0 {
            return Ok(());
        }
        let (mut client, _) = listener.accept()?;
        if check_peer(&client).is_err() {
            continue;
        }
        let Ok(q) = Query::read(&mut reader(&client)) else { continue };
        // Never let one client observe a suffix from a broken stream, even
        // when it was another root that first detected the break.
        let result = (|| {
            if roots.is_none() {
                roots = Some(Roots::new()?);
            }
            roots.as_mut().ok_or_else(roots::gap)?.answer(q, &mut client)
        })();
        if let Err(e) = result {
            roots = None;
            eprintln!("fori-watch: {e}");
        }
    }
}

fn main() -> io::Result<()> {
    let dir = private_dir()?;
    let guard = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(dir.join("owner"))?;
    if let Err(e) = guard.try_lock() {
        return match e {
            std::fs::TryLockError::WouldBlock => Ok(()),
            std::fs::TryLockError::Error(e) => Err(e),
        };
    }
    let socket = dir.join("socket");
    // After a crash the lock has been released by the kernel. Never unlink
    // anything before winning it, or anything other than our socket.
    if fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket()) {
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    let bound = fs::symlink_metadata(&socket)?;
    let result = serve(&listener, Duration::from_secs(300));
    if bound.file_type().is_socket()
        && fs::symlink_metadata(&socket).is_ok_and(|current| {
            current.file_type().is_socket() && (current.dev(), current.ino()) == (bound.dev(), bound.ino())
        })
    {
        let _ = fs::remove_file(socket);
    }
    result
}
