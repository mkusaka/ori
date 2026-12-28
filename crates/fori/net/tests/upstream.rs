#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used)] // Test assertions and fixture construction.
mod support;
#[cfg(feature = "http")]
use fori_net as trial;
#[cfg(not(feature = "http"))]
#[path = "../src/trial.rs"]
pub mod trial;
use fori_core::{Sha1, Sha256};
use hyper::Version;
use support::{bounded, git_http, local};
#[test]
fn local_sha1() {
    bounded(local::<Sha1>())
}
#[test]
fn local_sha256() {
    bounded(local::<Sha256>())
}
#[test]
fn http1() {
    bounded(git_http(Version::HTTP_11, None))
}
#[test]
fn http2() {
    bounded(git_http(Version::HTTP_2, None))
}
