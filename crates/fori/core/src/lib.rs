//! IDs, hashes, paths, errors; files, locks and child processes. What every other crate of fori stands on.
#![forbid(unsafe_code)]

pub mod child;
mod error;
mod files;
mod hash;
mod object;
mod path;
mod sync;
pub mod trace;
pub mod watch;

pub use files::{
    ClosedLock, Directory, FileMode, Guard as ClosedTemp, Lock, TempFile, broken_pipe, check_interrupt,
    directory_names, matches_bytes, open_parent, open_parent_nofollow, open_regular, pin_verified_file,
    retry_checked_unlink, verify_file,
};
pub use path::{RepoPath, hfs_alias, ntfs_alias, unquote_into};
pub use sync::{FsyncMethod, fsync_with};

pub use error::{Error, Reason, Result};
pub use hash::{FileDigest, Format, HashKind, Hex, Id, ObjectDigest, Sha1, Sha256};
pub use object::{ObjectHasher, ObjectKind, hash_object};

/// Check delayed errors before publication. Never retry close on a reused descriptor.
pub fn close(file: std::fs::File) -> std::io::Result<()> {
    nix::unistd::close(file).map_err(Into::into)
}

/// Metadata waits benefit from more concurrency on Linux than on APFS.
pub fn file_threads(files: usize) -> usize {
    let limit = if cfg!(target_os = "linux") { 16 } else { 4 };
    (files / 512).clamp(1, limit)
}

#[test]
fn file_wait_limits() {
    assert_eq!(file_threads(0), 1);
    assert_eq!(file_threads(1000), 1);
    assert_eq!(file_threads(1024), 2);
    assert_eq!(file_threads(usize::MAX), if cfg!(target_os = "linux") { 16 } else { 4 });
}

pub fn threads(work: usize) -> usize {
    if work < 2 {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get().min(work))
}
