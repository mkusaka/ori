//! Command-visible transitions. Keep constructors and lock ownership inside the effect.
pub(crate) mod claim;
pub(crate) mod clean;
pub(crate) mod driver;
pub(crate) mod gitlink;
pub(crate) mod hooks;
pub(crate) mod index;
pub(crate) mod message;
pub(crate) mod refs;
pub(crate) mod remove_link;
pub(crate) mod sequence;
pub(crate) mod state;
