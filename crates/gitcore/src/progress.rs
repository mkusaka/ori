//! Progress meters. To be ported from progress.c.

use crate::repository::Repository;

/// `struct progress`
pub struct Progress {}

/// `start_progress()`
pub fn start_progress(_r: &'static Repository, title: &str, _total: u64) -> Progress {
    die!("not ported: the progress meter '{}'", title)
}

impl Progress {
    /// `display_progress()`
    pub fn display(&mut self, _n: u64) {}

    /// `stop_progress()`
    pub fn stop(self) {}
}
