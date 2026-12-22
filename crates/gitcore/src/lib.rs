//! Rust port of the Git client core.
//!
//! Each module corresponds to the upstream C file of the same name; see
//! `docs/porting-map.tsv` for the exact file and function mapping.

// Modules that define macros come first.
#[macro_use]
pub mod usage;
#[macro_use]
pub mod stdio;
#[macro_use]
pub mod strbuf;

pub mod abspath;
pub mod command_list;
pub mod ctype;
pub mod hash;
pub mod help;
pub mod hex;
pub mod parse;
pub mod parse_options;
pub mod parse_options_cb;
pub mod sigchain;
pub mod string_list;
pub mod wrapper;
