//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

pub mod endpoint;
pub mod packet;
pub use smol::block_on;
pub mod process;
pub mod protocol;
pub mod session;

mod error;
use error::{invalid, unsupported};
