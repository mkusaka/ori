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
pub mod alias;
pub mod alloc;
pub mod base85;
pub mod blob;
pub mod builtin;
pub mod cache_entry;
pub mod cache_tree;
pub mod chdir_notify;
pub mod color;
pub mod column;
pub mod command_list;
pub mod commit;
pub mod commit_graph;
pub mod commit_slab;
pub mod common_init;
pub mod config;
pub mod copy;
pub mod cstdlib;
pub mod ctype;
pub mod date;
pub mod diff_delta;
pub mod diffcore_delta;
pub mod dir;
pub mod environment;
pub mod ewah;
pub mod exec_cmd;
pub mod fsmonitor;
pub mod fsmonitor_ipc;
pub mod fsmonitor_path_utils;
pub mod fsmonitor_settings;
pub mod git;
pub mod git_zlib;
pub mod hash;
pub mod help;
pub mod hex;
pub mod hook;
pub mod ident;
pub mod json_writer;
pub mod kwset;
pub mod levenshtein;
pub mod linear_assignment;
pub mod lockfile;
pub mod loose;
pub mod mmap;
pub mod name_hash;
pub mod object;
pub mod object_file;
pub mod object_name;
pub mod odb;
pub mod oid_array;
pub mod oidset;
pub mod oidtree;
pub mod packfile;
pub mod pager;
pub mod parse;
pub mod parse_options;
pub mod parse_options_cb;
pub mod patch_delta;
pub mod pathspec;
pub mod pkt_line;
pub mod precompose_utf8;
pub mod preload_index;
pub mod prio_queue;
pub mod procinfo;
pub mod progress;
pub mod promisor_remote;
pub mod quote;
pub mod read_cache;
pub mod refs;
pub mod reftable;
pub mod regex;
pub mod replace_object;
pub mod repository;
pub mod resolve_undo;
pub mod run_command;
pub mod setup;
pub mod shallow;
pub mod sigchain;
pub mod sparse_index;
pub mod split_index;
pub mod statinfo;
pub mod string_list;
pub mod sub_process;
pub mod symlinks;
pub mod tag;
pub mod tempfile;
pub mod thread_utils;
pub mod trace2;
pub mod tree;
pub mod tree_walk;
mod unicode_width;
pub mod url;
pub mod urlmatch;
pub mod utf8;
pub mod varint;
pub mod version;
pub mod versioncmp;
pub mod wildmatch;
pub mod wrapper;
pub mod write_or_die;
pub mod ws;
pub mod xdiff;
pub mod xdiff_interface;
