//! Original Rust implementation of a subset of the Git repository format.
//! Unsupported operations are errors, never delegated to another Git binary.

pub mod attributes;
pub mod error;
pub mod hash;
pub mod ignore;
pub mod object;
pub mod oid;
pub mod pack;
pub mod pathspec;
pub mod refs;
pub mod repo;
pub mod wildmatch;

pub use error::{Error, Result};
pub use oid::ObjectId;
