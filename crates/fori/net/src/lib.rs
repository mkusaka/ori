//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

#[cfg(feature = "http")]
mod body;
pub mod endpoint;
#[cfg(feature = "http")]
pub mod http;
pub mod packet;
pub mod process;
pub mod protocol;
#[cfg(feature = "http")]
pub mod runtime;
pub mod session;
#[cfg(feature = "http")]
pub mod tls;

mod error;
use error::{invalid, unsupported};
