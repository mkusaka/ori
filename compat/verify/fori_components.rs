//! F82: restarting component validation at a cached directory boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/components.rs"]
mod components;
#[path = "../../crates/fori/index/src/layout/prefix.rs"]
mod prefix;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
mod component_check;
mod row_validation;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/layout/header.rs"]
mod header;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/layout/scan.rs"]
mod scan;
mod plain_validation;
mod plain_driver;
#[path = "../../crates/fori/index/src/layout/arena.rs"]
mod arena;
mod v4_validation;
use stat::StatData;
use components::walk;
use component_check::find;
