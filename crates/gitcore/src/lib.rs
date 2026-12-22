//! Rust port of the Git client core.
//!
//! Each module corresponds to the upstream C file of the same name; see
//! `docs/porting-map.tsv` for the exact file and function mapping.

#[macro_use]
pub mod usage;
pub mod ctype;
pub mod diff_delta;
pub mod diffcore_delta;
pub mod ewah;
pub mod git_zlib;
pub mod hash;
pub mod hex;
pub mod kwset;
pub mod patch_delta;
pub mod regex;
pub mod sigchain;
pub mod stdio;
#[macro_use]
pub mod strbuf;
pub mod wrapper;
pub mod xdiff;
pub mod xdiff_interface;
