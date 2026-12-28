//! IDs, hashes, paths, errors; files, locks and child processes. What every other crate of fori stands on.
#![forbid(unsafe_code)]

mod error;
mod hash;
mod object;

pub use error::{Error, Reason, Result};
pub use hash::{FileDigest, Format, HashKind, Hex, Id, ObjectDigest, Sha1, Sha256};
pub use object::{ObjectHasher, ObjectKind, hash_object};
