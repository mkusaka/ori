//! Unix domain sockets with paths of any length. Ported from unix-socket.c.

use crate::usage::{errno, set_errno};
use crate::wrapper::{chdir, close, getcwd, unlink};
use std::mem::size_of;

const DEFAULT_UNIX_STREAM_LISTEN_BACKLOG: i32 = 5;

/// Restores the working directory, which was left for a path that is too long
/// for the kernel.
struct SockaddrContext {
    orig_dir: Option<Vec<u8>>,
}

impl Drop for SockaddrContext {
    fn drop(&mut self) {
        let Some(orig_dir) = &self.orig_dir else { return };
        // If we fail, we can't just return an error, since we have moved the cwd
        // of the whole process, which could confuse calling code.  We are better
        // off to just die.
        let err = errno();
        if chdir(orig_dir) < 0 {
            die!("unable to restore original working directory");
        }
        set_errno(err);
    }
}

fn sockaddr_init(mut path: &[u8], disallow_chdir: bool) -> Option<(libc::sockaddr_un, SockaddrContext)> {
    // SAFETY: all zeros is a valid address of an unspecified family.
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let mut ctx = SockaddrContext { orig_dir: None };
    if path.len() >= sa.sun_path.len() {
        let slash = path.iter().rposition(|&c| c == b'/').filter(|_| !disallow_chdir);
        let Some((dir, name)) = slash.map(|slash| (&path[..slash], &path[slash + 1..])) else {
            set_errno(libc::ENAMETOOLONG);
            return None;
        };
        if name.len() >= sa.sun_path.len() {
            set_errno(libc::ENAMETOOLONG);
            return None;
        }
        let cwd = getcwd()?;
        if chdir(dir) < 0 {
            return None;
        }
        ctx.orig_dir = Some(cwd);
        path = name;
    }
    sa.sun_family = libc::AF_UNIX as _;
    for (to, &c) in sa.sun_path.iter_mut().zip(path) {
        *to = c as _;
    }
    Some((sa, ctx))
}

/// Applies `f`, which gets the socket and its address, to a new socket.
fn with_socket(path: &[u8], disallow_chdir: bool, f: impl FnOnce(i32, *const libc::sockaddr) -> bool) -> i32 {
    let Some((sa, _ctx)) = sockaddr_init(path, disallow_chdir) else { return -1 };
    // SAFETY: takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd >= 0 && !f(fd, (&raw const sa).cast()) {
        let err = errno();
        close(fd);
        set_errno(err);
        return -1;
    }
    fd
}

const SOCKADDR_LEN: libc::socklen_t = size_of::<libc::sockaddr_un>() as _;

/// Returns the descriptor, or -1 with errno set.
pub fn unix_stream_connect(path: &[u8], disallow_chdir: bool) -> i32 {
    // SAFETY: the address is SOCKADDR_LEN bytes long and lives during the call.
    with_socket(path, disallow_chdir, |fd, sa| unsafe { libc::connect(fd, sa, SOCKADDR_LEN) } >= 0)
}

#[derive(Clone, Copy, Default)]
pub struct UnixStreamListenOpts {
    pub listen_backlog_size: i32,
    pub disallow_chdir: bool,
}

/// Replaces `path`; returns the descriptor, or -1 with errno set.
pub fn unix_stream_listen(path: &[u8], opts: &UnixStreamListenOpts) -> i32 {
    unlink(path);
    with_socket(path, opts.disallow_chdir, |fd, sa| {
        let backlog = match opts.listen_backlog_size {
            ..=0 => DEFAULT_UNIX_STREAM_LISTEN_BACKLOG,
            n => n,
        };
        // SAFETY: as in unix_stream_connect().
        unsafe { libc::bind(fd, sa, SOCKADDR_LEN) >= 0 && libc::listen(fd, backlog) >= 0 }
    })
}
