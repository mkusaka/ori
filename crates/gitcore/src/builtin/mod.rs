//! The commands that are built into `git`, one module per file of builtin/.

pub mod check_ref_format;
pub mod checkout_index;
pub mod checkout_worker;
pub mod column;
pub mod commit_graph;
pub mod config;
pub mod credential;
pub mod diff;
pub mod fsmonitor_daemon;
pub mod get_tar_commit_id;
pub mod hook;
pub mod index_pack;
pub mod init_db;
pub mod interpret_trailers;
pub mod mailinfo;
pub mod mailsplit;
pub mod multi_pack_index;
pub mod pack_redundant;
pub mod read_tree;
pub mod stripspace;
pub mod unpack_objects;
pub mod update_server_info;
pub mod url_parse;
pub mod verify_pack;
