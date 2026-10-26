//! Packfile parsing, writing, and index formats.
//!
//! This module is deliberately independent of repository I/O so pack streams
//! can be consumed from the wire or composed by higher-level commands.

pub mod bitmap;
mod crc;
pub mod delta;
pub mod index;
pub mod midx;
pub mod parser;
pub mod reverse_index;
pub mod writer;

pub use delta::{apply_delta, encode_delta};
pub use index::{IndexEntry, PackIndex};
pub use midx::{MidxPack, MultiPackIndex, PackLocation};
pub use parser::{BaseObject, PackParser, ParsedObject, ParsedPack};
pub use reverse_index::write_reverse_index;
pub use writer::{PackInputObject, PackWriteOptions, PackWriter, WrittenPack};
