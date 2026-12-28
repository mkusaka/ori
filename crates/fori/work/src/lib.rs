//! The worktree: scan, filters, checkout.
#![forbid(unsafe_code)]
mod clean;
mod convert;
mod filter;
mod paths;
mod process;
mod scan;
pub use clean::{Cleaned, Cleaner};
mod tracked;
pub use paths::Paths;
pub use scan::{Scan, Untracked, scan};
pub use tracked::FileStat;
