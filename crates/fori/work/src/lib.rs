//! The worktree: scan, filters, checkout.
#![forbid(unsafe_code)]
mod cache;
pub mod checkout;
pub use cache::{CacheUpdate, status_scan};
mod clean;
mod convert;
pub use convert::{CheckoutEol, eol_attr, eol_info};
mod encoding;
mod filter;
pub use filter::SmudgeFilters;
pub use process::FilterMeta;
mod literal;
mod pages;
mod paths;
pub use literal::{Literal, ignored_directory, literal};
pub use pages::{FactsPage, Observation, Selection, scan_pages};
mod process;
mod scan;
mod selection;
pub use selection::ScanPlan;
mod snapshot;
pub use clean::{Cleaned, Cleaner, ObservedRead, compare_racy};
pub use snapshot::SnapshotAttributes;
mod tracked;
pub use paths::Paths;
mod watch_scope;
pub use watch_scope::{watch_include, watch_reports};

pub use scan::{
    Ignored, Listing, Scan, ScanScope, Untracked, list_untracked, open_beneath, scan, scan_listing, scan_scoped,
    scan_scoped_with_ignore, scan_with_empty, scan_with_ignore, watch_root,
};
pub use tracked::{FileStat, MATERIALIZED_SPARSE_DIRECTORY};
