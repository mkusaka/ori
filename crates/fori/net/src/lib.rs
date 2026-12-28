//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

pub mod endpoint;
pub mod packet;
pub use smol::block_on;
#[cfg(feature = "http")]
mod body;
#[cfg(feature = "http")]
pub mod http;
pub mod process;
pub mod protocol;
#[cfg(feature = "http")]
pub mod runtime;
pub mod session;
#[cfg(feature = "http")]
pub mod tls;

mod error;
use error::{invalid, unsupported};
