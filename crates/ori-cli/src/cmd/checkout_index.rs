use ori_core::Result;
use std::ffi::OsString;
pub fn run(args: &[OsString]) -> Result<()> {
    super::worktree::checkout_index(args)
}
