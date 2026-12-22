//! What upstream links with libcurl: http.c and, in the future, the programs on
//! top of it (remote-curl.c, http-push.c, http-fetch.c). It is not part of
//! `gitcore` because `git` itself must start without loading libcurl.

mod curl;
pub mod http;
mod pending;
