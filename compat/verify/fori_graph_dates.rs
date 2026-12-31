//! Commit-graph generation and corrected-date round trips at the decoded word boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/history/src/graph/parents.rs"]
mod parents;
#[path = "../../crates/fori/history/src/graph/dates.rs"]
mod dates;
mod graph_generation;
mod graph_frames;
mod graph_path;
mod graph_overflow;
mod graph_words;
use graph_words::check;
