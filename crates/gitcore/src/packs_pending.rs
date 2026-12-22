//! Placeholders for what the pack code needs from files that are not ported yet.

use crate::progress::{Progress, start_progress};
use crate::repository::Repository;

/// `start_delayed_progress()` of progress.c
pub fn start_delayed_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress(r, title, total)
}

/// `start_sparse_progress()` of progress.c
pub fn start_sparse_progress(r: &'static Repository, title: &str, total: u64) -> Progress {
    start_progress(r, title, total)
}
