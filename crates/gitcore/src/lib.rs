//! Rust port of the Git client core.
//!
//! Each module corresponds to the upstream C file of the same name; see
//! `docs/porting-map.tsv` for the exact file and function mapping.

#[macro_use]
pub mod usage;
#[macro_use]
pub mod strbuf;
pub mod abspath;
pub mod ctype;
pub mod hash;
pub mod hex;
#[macro_use]
pub mod path;
pub mod quote;
pub mod sigchain;
pub mod stdio;
pub mod wrapper;
