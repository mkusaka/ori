//! Original Rust implementation of a subset of the Git repository format.
//! Unsupported operations are errors, never delegated to another Git binary.

pub mod date;
pub mod diff;
pub mod error;
pub mod hash;
pub mod ident;
pub mod index;
pub mod object;
pub mod oid;
pub mod pack;
pub mod packfile;
pub mod refs;
pub mod repo;

pub use error::{Error, Result};
pub use oid::ObjectId;
