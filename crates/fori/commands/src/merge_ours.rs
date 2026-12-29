use crate::{Context, ExitStatus, diff_tree};
use fori_core::Result;
use std::ffi::OsString;

pub(crate) fn run(ctx: &mut Context<'_>, _: &[OsString]) -> Result<ExitStatus> {
    // A strategy only signals whether HEAD can be kept. It must not refresh
    // the worktree or examine any of the other heads.
    let args = ["--cached", "--quiet", "HEAD", "--"].map(OsString::from);
    match diff_tree::index(ctx, &args)? {
        ExitStatus::Failure => Ok(ExitStatus::NoMatch),
        status => Ok(status),
    }
}
