use crate::{Context, ExitStatus, blame};
use fori_core::Result;
use std::ffi::OsString;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let args: Vec<_> = std::iter::once(OsString::from("-c")).chain(args.iter().cloned()).collect();
    blame::run(ctx, &args)
}
