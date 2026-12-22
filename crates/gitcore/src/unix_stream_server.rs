//! Creation of the socket of a server while no other one is alive. Ported from
//! unix-stream-server.c.

use crate::lockfile::LockFile;
use crate::repository::the_repository;
use crate::unix_socket::{UnixStreamListenOpts, unix_stream_connect, unix_stream_listen};
use crate::usage::{errno, set_errno};
use crate::wrapper::{Stat, close, lstat, unlink};

const DEFAULT_LOCK_TIMEOUT: i64 = 100;

/// `struct unix_ss_socket`. Unlinks and closes the socket when dropped.
pub struct UnixSsSocket {
    pub path_socket: Vec<u8>,
    pub st_socket: Option<Stat>,
    pub fd_socket: i32,
}

/// Try to connect to the socket: another server may be alive.
fn is_another_server_alive(path: &[u8], opts: &UnixStreamListenOpts) -> bool {
    let fd = unix_stream_connect(path, opts.disallow_chdir);
    if fd >= 0 {
        close(fd);
    }
    fd >= 0
}

/// `unix_ss_create()`. Creates and binds the socket at `path` while holding the
/// lock at "<path>.lock". The error is -2 if another server is listening, and -1
/// otherwise, with errno set.
pub fn unix_ss_create(path: &[u8], opts: &UnixStreamListenOpts, timeout_ms: i64) -> Result<UnixSsSocket, i32> {
    let timeout_ms = if timeout_ms < 0 { DEFAULT_LOCK_TIMEOUT } else { timeout_ms };
    let mut lock = LockFile::new();
    if lock.hold_timeout(the_repository(), path, 0, timeout_ms) < 0 {
        return Err(-1);
    }
    // If another server is listening on "<path>" give up.  We do not want to
    // create a socket and steal future connections from them.
    if is_another_server_alive(path, opts) {
        lock.rollback();
        set_errno(libc::EADDRINUSE);
        return Err(-2);
    }
    let fd_socket = unix_stream_listen(path, opts);
    if fd_socket < 0 {
        let err = errno();
        lock.rollback();
        set_errno(err);
        return Err(-1);
    }
    let server_socket = UnixSsSocket { path_socket: path.to_vec(), st_socket: lstat(path), fd_socket };
    // Always rollback (just delete) "<path>.lock" because we already created
    // "<path>" as a socket and do not want to commit the lock to do the atomic
    // rename trick.
    lock.rollback();
    Ok(server_socket)
}

impl UnixSsSocket {
    /// `unix_ss_was_stolen()`: whether the path is no longer our socket.
    pub fn was_stolen(&self) -> bool {
        let (Some(now), Some(st)) = (lstat(&self.path_socket), &self.st_socket) else { return true };
        now.st_ino != st.st_ino || now.st_dev != st.st_dev || now.st_mode & libc::S_IFMT != libc::S_IFSOCK
    }
}

impl Drop for UnixSsSocket {
    fn drop(&mut self) {
        if !self.was_stolen() {
            unlink(&self.path_socket);
        }
        close(self.fd_socket);
    }
}
