//! Comparing two series of patches. Ported from range-diff.c.

use crate::commit::clear_commit_marks;
use crate::diff::DiffOptions;
use crate::repository::the_repository;
use crate::revision::{ALL_REV_FLAGS, RevInfo, UNINTERESTING, setup_revisions};

pub const RANGE_DIFF_CREATION_FACTOR_DEFAULT: i32 = 60;
/// 4GB
pub const RANGE_DIFF_MAX_MEMORY_DEFAULT: usize = 4 << 30;

/// A much higher value than the default, when we KNOW we are comparing
/// the same series (e.g., used when format-patch calls range-diff).
pub const CREATION_FACTOR_FOR_THE_SAME_SERIES: i32 = 999;

/// `struct range_diff_options`
pub struct RangeDiffOptions<'a> {
    pub creation_factor: i32,
    pub dual_color: bool,
    pub left_only: bool,
    pub right_only: bool,
    pub include_merges: bool,
    pub max_memory: usize,
    pub diffopt: Option<&'a DiffOptions>,
    pub log_arg: &'a [Vec<u8>],
}

/// `show_range_diff()`: compares series of commits in `range1` and `range2`.
pub fn show_range_diff(_range1: &[u8], _range2: &[u8], _opts: &RangeDiffOptions<'_>) -> i32 {
    die!("not ported: range-diff");
}

/// `is_range_diff_range()`: whether the given argument is usable as a range
/// argument of `git range-diff`, e.g. A..B.
pub fn is_range_diff_range(arg: &[u8]) -> bool {
    let mut revs = RevInfo::new(the_repository(), None);
    let args = vec![Vec::new(), arg.to_vec(), b"--".to_vec()];
    if setup_revisions(args, &mut revs, None).len() != 1 {
        return false;
    }
    let negative = revs.pending.iter().filter(|entry| entry.item.has(UNINTERESTING)).count();
    let positive = revs.pending.len() - negative;
    for commit in revs.pending.iter().filter_map(|entry| entry.item.as_commit()) {
        clear_commit_marks(commit, ALL_REV_FLAGS);
    }
    negative > 0 && positive > 0
}
