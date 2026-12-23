//! What upstream links with libcurl: http.c and the programs on top of it. It is not part of
//! `gitcore` because `git` itself must start without loading libcurl.

mod curl;
mod expat;
pub mod http;
pub mod http_fetch;
pub mod http_push;
mod http_walker;
pub mod imap_send;
pub mod remote_curl;
