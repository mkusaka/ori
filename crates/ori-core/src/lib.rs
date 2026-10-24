//! Original Rust implementation of a subset of the Git repository format.
//! Unsupported operations are errors, never delegated to another Git binary.

pub mod hash;
pub mod object;
pub mod pack;
pub mod refs;
pub mod repo;

pub type Result<T> = std::result::Result<T, String>;
