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
#[macro_use]
pub mod path;

pub mod abspath;
pub mod base85;
pub mod color;
pub mod column;
pub mod command_list;
pub mod cstdlib;
pub mod ctype;
pub mod date;
pub mod hash;
pub mod help;
pub mod hex;
pub mod json_writer;
pub mod levenshtein;
pub mod linear_assignment;
pub mod parse;
pub mod parse_options;
pub mod parse_options_cb;
pub mod prio_queue;
pub mod quote;
pub mod sigchain;
pub mod string_list;
mod unicode_width;
pub mod url;
pub mod urlmatch;
pub mod utf8;
pub mod varint;
pub mod versioncmp;
pub mod wildmatch;
pub mod wrapper;
pub mod ws;
