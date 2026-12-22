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
#[macro_use]
pub mod trace;
#[macro_use]
pub mod advice;

pub mod abspath;
pub mod base85;
pub mod chdir_notify;
pub mod color;
pub mod column;
pub mod command_list;
pub mod config;
pub mod copy;
pub mod cstdlib;
pub mod ctype;
pub mod date;
pub mod dir;
pub mod environment;
pub mod exec_cmd;
pub mod hash;
pub mod help;
pub mod hex;
pub mod ident;
pub mod json_writer;
pub mod levenshtein;
pub mod linear_assignment;
pub mod lockfile;
pub mod object;
pub mod object_name;
pub mod odb;
pub mod parse;
pub mod parse_options;
pub mod parse_options_cb;
pub mod precompose_utf8;
pub mod prio_queue;
pub mod quote;
pub mod refs;
pub mod reftable;
pub mod regex;
pub mod repository;
pub mod run_command;
pub mod setup;
pub mod sigchain;
pub mod string_list;
pub mod symlinks;
pub mod tempfile;
pub mod trace2;
mod unicode_width;
pub mod url;
pub mod urlmatch;
pub mod utf8;
pub mod varint;
pub mod version;
pub mod versioncmp;
pub mod wildmatch;
pub mod wrapper;
pub mod ws;
