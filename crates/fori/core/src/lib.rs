//! IDs, hashes, paths, errors; files, locks and child processes. What every other crate of fori stands on.
#![forbid(unsafe_code)]

pub mod child;
mod error;
mod files;
mod hash;
mod object;
mod path;

pub use files::{ClosedLock, FileMode, Lock, TempFile, broken_pipe};
pub use path::RepoPath;

pub use error::{Error, Reason, Result};
pub use hash::{FileDigest, Format, HashKind, Hex, Id, ObjectDigest, Sha1, Sha256};
pub use object::{ObjectHasher, ObjectKind, hash_object};

/// Check delayed errors before publication. Never retry close on a reused descriptor.
pub fn close(file: std::fs::File) -> std::io::Result<()> {
    nix::unistd::close(file).map_err(Into::into)
}

/// Git's ordinary fsync, not macOS F_FULLFSYNC.
pub fn fsync(file: &std::fs::File) -> std::io::Result<()> {
    rustix::fs::fsync(file).map_err(Into::into)
}

pub fn threads(work: usize) -> usize {
    if work < 2 {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get().min(work))
}
