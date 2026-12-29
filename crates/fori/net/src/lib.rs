//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

#[cfg(feature = "plain-http")]
mod body;
pub mod endpoint;
#[cfg(feature = "plain-http")]
pub mod http;
#[path = "http/frames.rs"]
pub mod http_frames;
#[cfg(feature = "plain-http")]
#[path = "http/rpc.rs"]
pub mod http_rpc;
#[path = "http/settings.rs"]
pub mod http_settings;
pub mod packet;
pub mod process;
pub mod protocol;
#[cfg(feature = "plain-http")]
pub mod runtime;
pub mod session;
#[cfg(feature = "http")]
pub mod tls;

mod error;
use error::{invalid, unsupported};
