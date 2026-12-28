//! Transport primitives shared by the Git services.
#![forbid(unsafe_code)]

mod body;
pub mod http;
pub mod packet;
pub mod process;
pub mod protocol;
pub mod runtime;
pub mod tls;

use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, fori_core::Error::unsupported(message))
}
