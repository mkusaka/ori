//! Discovery, configuration, attributes, ignore rules.
#![forbid(unsafe_code)]
mod attributes;
mod config;
mod hooks;
pub use hooks::Hooks;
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
pub use config::{Config, Scope, Source};
pub use parse::parse;
