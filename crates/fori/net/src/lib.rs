//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

pub mod packet;
pub mod process;
pub mod protocol;
pub mod session;

mod error;
use error::{invalid, unsupported};
