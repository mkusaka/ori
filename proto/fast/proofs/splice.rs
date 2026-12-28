//! verus --crate-type=lib proofs/splice.rs: the source file is the one that the prototype is built from.
#![feature(proc_macro_hygiene)]
#[path = "../src/splice.rs"]
mod splice;
