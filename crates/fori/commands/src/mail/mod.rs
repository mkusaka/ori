mod trailers;

use crate::{Context, ExitStatus, Standalone};
use fori_core::Result;
use std::ffi::OsString;

pub(crate) fn interpret(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    trailers::run(&ctx.repo.config, &ctx.cwd, ctx.out, args)
}
pub(crate) fn interpret_standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    trailers::run(&ctx.config, &ctx.cwd, ctx.out, args)
}
