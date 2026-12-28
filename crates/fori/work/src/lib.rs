//! The worktree: scan, filters, checkout.
#![forbid(unsafe_code)]
pub mod checkout;
mod clean;
mod convert;
pub use convert::CheckoutEol;
mod filter;
pub use filter::SmudgeFilters;
pub use process::FilterMeta;
mod literal;
mod pages;
mod paths;
pub use literal::{Literal, literal};
pub use pages::{FactsPage, Observation, Selection, scan_pages};
mod process;
mod scan;
mod snapshot;
pub use clean::{Cleaned, Cleaner};
pub use snapshot::SnapshotAttributes;
mod tracked;
pub use paths::Paths;
pub use scan::{Scan, Untracked, scan};
pub use tracked::FileStat;
