//! Revisions, commit-graph, reachability.
#![forbid(unsafe_code)]

mod graph;
mod parse;
mod peel;
pub use graph::{Filter, Graph, GraphCheck, GraphImage};
pub use peel::{Peel, peel, peel_with};
mod reach;
pub use reach::Counts;
mod table;
#[cfg(test)]
mod tests;
mod walk;
pub use parse::{Commit, Header, Tag, encode_commit};
pub use table::{History, Overrides, Parsed, Position};
pub use walk::{Need, Options, Order, Page, Parents, Walk};
