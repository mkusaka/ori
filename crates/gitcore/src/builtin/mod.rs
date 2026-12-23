//! The commands that are built into `git`, one module per file of builtin/.

pub mod cat_file;
pub mod check_ref_format;
pub mod column;
pub mod config;
pub mod credential;
pub mod diff;
pub mod get_tar_commit_id;
pub mod hash_object;
pub mod hook;
pub mod init_db;
pub mod interpret_trailers;
pub mod ls_tree;
pub mod mailinfo;
pub mod mailsplit;
pub mod mktag;
pub mod mktree;
pub mod prune_packed;
pub mod show_index;
pub mod stripspace;
pub mod unpack_file;
pub mod url_parse;
pub mod write_tree;
