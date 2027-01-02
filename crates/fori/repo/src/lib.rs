//! Discovery, configuration, attributes, ignore rules.
#![forbid(unsafe_code)]
mod attributes;
mod child;
pub use child::parameters as child_parameters;
mod config;
mod date;
pub use date::{local_zone, parse as parse_date, unit_seconds};
mod hooks;
mod identity;
pub fn hostname() -> Option<std::ffi::OsString> {
    nix::unistd::gethostname().ok()
}
mod policies;
mod storage;
pub use hooks::Hooks;
pub use policies::{Abbrev, CachePolicy, Conversion, Driver, Policies, SafeCrlf, UntrackedPolicy};
pub use storage::Storage;
mod rules;
pub use attributes::{Attribute, Attributes, Resolved};
pub use rules::{Ignore, IgnoreMatch, global};
mod includes;
mod wildmatch;
pub use wildmatch::Pattern;
mod discover;
mod parameters;
pub use discover::{DiscoverOptions, Layout, RefStorage, Repository, env_bool};
pub use parameters::command as command_config;
mod parse;
mod pathspec;
mod precompose;
pub use config::{
    Config, ConfigNumberError, Scope, Source, boolean as config_boolean, checked_integer as checked_config_integer,
    integer as config_integer, unsigned as config_unsigned,
};
pub use parse::parse;
pub use pathspec::{
    LiteralSet, PathMatch, Pathspec, PathspecDefaults, common_directory, directory_operand, matches_literal,
    matches_literal_entry,
};
pub use precompose::{Precompose, precompose_args};
