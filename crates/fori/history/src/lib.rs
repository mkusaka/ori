//! Revisions, commit-graph, reachability.
#![forbid(unsafe_code)]

mod bitmap;
pub use bitmap::Bitmap;
mod closure;
pub use closure::walk_trees;
mod graph;
mod parse;
mod peel;
pub use graph::{BloomWrite, Filter, Graph, GraphCheck, GraphImage};
pub use peel::{Peel, peel, peel_for_cache, peel_with, peel_with_reader};
mod reach;
pub use reach::Counts;
mod table;
#[cfg(test)]
mod tests;
mod walk;
pub use parse::{Commit, Header, Tag, check_armor, detached_signature, encode_commit, has_signer};
pub use table::{History, Overrides, Parsed, Position};
pub use walk::{Need, ObjectEdge, Options, Order, Page, Parents, Walk, WalkBoundary};
