//! Rust port of the Git client core.
//!
//! Each module corresponds to the upstream C file of the same name; see
//! `docs/porting-map.tsv` for the exact file and function mapping.

#[macro_use]
pub mod usage;
pub mod ctype;
pub mod hash;
pub mod hex;
pub mod reftable;
pub mod sigchain;
pub mod stdio;
#[macro_use]
pub mod strbuf;
pub mod wrapper;
