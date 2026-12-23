//! What upstream links with libcurl: http.c and the programs on top of it. It is not part of
//! `gitcore` because `git` itself must start without loading libcurl.

mod curl;
mod expat;
pub mod http;
pub mod http_fetch;
pub mod http_push;
pub mod http_walker;
pub mod imap_send;
#[cfg_attr(any(target_os = "linux", feature = "openssl"), path = "openssl.rs")]
#[cfg_attr(not(any(target_os = "linux", feature = "openssl")), path = "no_openssl.rs")]
mod openssl;
pub mod remote_curl;
