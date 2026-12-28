//! Revisions, commit-graph, reachability.
#![forbid(unsafe_code)]

mod parse;
mod reach;
pub use reach::Counts;
mod table;
#[cfg(test)]
mod tests;
mod walk;
pub use parse::{Commit, Header, Tag};
pub use table::{History, Overrides, Parsed, Position};
pub use walk::{Options, Order, Parents, Walk};
