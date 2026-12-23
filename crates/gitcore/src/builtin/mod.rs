//! The commands that are built into `git`, one module per file of builtin/.

pub mod check_ref_format;
pub mod checkout_index;
pub mod checkout_worker;
pub mod column;
pub mod config;
pub mod credential;
pub mod diff;
pub mod fsmonitor_daemon;
pub mod get_tar_commit_id;
pub mod hook;
pub mod init_db;
pub mod interpret_trailers;
pub mod mailinfo;
pub mod mailsplit;
pub mod pack_refs;
pub mod read_tree;
pub mod reflog;
pub mod refs;
pub mod show_ref;
pub mod stripspace;
pub mod symbolic_ref;
pub mod update_ref;
pub mod url_parse;
