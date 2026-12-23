//! The commands that are built into `git`, one module per file of builtin/.

pub mod archive;
pub mod check_ref_format;
pub mod checkout_index;
pub mod checkout_worker;
pub mod column;
pub mod config;
pub mod credential;
pub mod credential_cache;
pub mod credential_cache_daemon;
pub mod credential_store;
pub mod diff;
pub mod fsmonitor_daemon;
pub mod get_tar_commit_id;
pub mod grep;
pub mod hook;
pub mod init_db;
pub mod interpret_trailers;
pub mod mailinfo;
pub mod mailsplit;
pub mod prune_packed;
pub mod read_tree;
pub mod show_index;
pub mod stripspace;
pub mod upload_archive;
pub mod url_parse;
