//! I05 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source file.

#![feature(proc_macro_hygiene)]

#[path = "../../crates/gitcore/src/prio_queue/heap.rs"]
mod prio_queue_heap;
mod heap_laws;

pub use heap_laws::*;
