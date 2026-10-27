//! Original Rust implementation of a subset of the Git repository format.
//! Unsupported operations are errors, never delegated to another Git binary.

pub mod attributes;
pub mod blame;
pub mod commit;
mod commit_graph;
pub mod config;
pub mod date;
pub mod diff;
pub mod error;
pub mod fsync;
pub mod hash;
pub mod ident;
pub mod ignore;
pub mod index;
mod mapped_file;
pub mod merge;
pub mod merge_file;
pub mod object;
pub mod oid;
pub mod pack;
pub mod packfile;
pub mod pathspec;
pub mod refs;
pub mod repo;
pub mod rerere;
pub mod revision;
pub mod sequencer;
pub mod status;
pub mod transport;
pub mod tree_diff;
pub mod walk;
pub mod whitespace;
pub mod wildmatch;
pub mod worktree;

pub use error::{Error, Result};
pub use oid::ObjectId;
