//! Commit-graph fanout and clipped OID lookup.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/history/src/graph/search.rs"]
mod search;
#[path = "../../crates/fori/history/src/graph/bounds.rs"]
mod bounds;
mod graph_order;
mod graph_views;
mod graph_lookup;
use search::row;
