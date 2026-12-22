//! File copies. Ported from copy.c.

use crate::path::adjust_shared_perm;
use crate::repository::Repository;
use crate::usage::b;
use crate::wrapper::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CopyError {
    Read,
    Write,
}

pub fn copy_fd(ifd: i32, ofd: i32) -> Result<(), CopyError> {
    let mut buffer = [0u8; 8192];
    loop {
        match usize::try_from(xread(ifd, &mut buffer)) {
            Ok(0) => return Ok(()),
            Ok(len) if write_in_full(ofd, &buffer[..len]) => {}
            Ok(_) => return Err(CopyError::Write),
            Err(_) => return Err(CopyError::Read),
        }
    }
}

fn copy_times(dst: &[u8], src: &[u8]) -> bool {
    let Some(st) = stat(src) else { return false };
    let times = libc::utimbuf { actime: st.st_atime, modtime: st.st_mtime };
    let path = cstr(dst);
    // SAFETY: both arguments are valid for the call.
    unsafe { libc::utime(path.as_ptr(), &times) == 0 }
}

/// Creates `dst`, which must not exist yet. Of `mode` only the execute bits
/// count. On failure returns false with `errno` set.
pub fn copy_file(repo: &'static Repository, dst: &[u8], src: &[u8], mode: u32) -> bool {
    let mode = if mode & 0o111 != 0 { 0o777 } else { 0o666 };
    let fdi = open(src, libc::O_RDONLY, 0);
    if fdi < 0 {
        return false;
    }
    let fdo = open(dst, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, mode);
    if fdo < 0 {
        let saved = crate::usage::errno();
        close(fdi);
        crate::usage::set_errno(saved);
        return false;
    }
    let status = copy_fd(fdi, fdo);
    match status {
        Err(CopyError::Read) => _ = error_errno!("copy-fd: read returned"),
        Err(CopyError::Write) => _ = error_errno!("copy-fd: write returned"),
        Ok(()) => {}
    }
    close(fdi);
    if close(fdo) != 0 {
        error_errno!("{}: close error", b(dst));
        return false;
    }
    status.is_ok() && adjust_shared_perm(repo, dst) == 0
}

pub fn copy_file_with_time(repo: &'static Repository, dst: &[u8], src: &[u8], mode: u32) -> bool {
    copy_file(repo, dst, src, mode) && copy_times(dst, src)
}
