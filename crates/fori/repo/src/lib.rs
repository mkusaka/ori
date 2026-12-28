//! Discovery, configuration, attributes, ignore rules.
#![forbid(unsafe_code)]
mod attributes;
mod child;
mod config;
mod date;
mod hooks;
mod identity;
mod policies;
mod storage;
pub use hooks::Hooks;
pub use policies::{Abbrev, CachePolicy, Conversion, Driver, Policies, SafeCrlf, UntrackedPolicy};
pub use storage::Storage;
mod rules;
pub use attributes::{Attribute, Attributes, Resolved};
pub use rules::{Ignore, IgnoreMatch};
mod includes;
mod wildmatch;
pub use wildmatch::Pattern;
mod discover;
mod parameters;
pub use discover::{DiscoverOptions, Layout, RefStorage, Repository};
mod parse;
mod pathspec;
pub use config::{Config, Scope, Source};
pub use parse::parse;
pub use pathspec::Pathspec;
