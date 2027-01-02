use std::io;

#[path = "error/invalid.rs"]
mod invalid;
pub(super) use invalid::invalid;

pub(super) fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, fori_core::Error::unsupported(message))
}
