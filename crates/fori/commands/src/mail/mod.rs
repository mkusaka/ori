mod info;
pub(crate) use info::{Mail, Options, QuotedCr, field as header_field};
pub(crate) use split::{maildir, messages};
mod mime;
pub(crate) use mime::latin1;
mod split;

pub(crate) fn mailinfo(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    info::run(Some(&ctx.repo), &ctx.repo.config, &ctx.cwd, ctx.out, args)
}
pub(crate) fn info_standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    info::run(None, &ctx.config, &ctx.cwd, ctx.out, args)
}
mod trailers;
pub(crate) use trailers::{
    Signoff, check_commit as check_commit_trailers, commit as commit_trailers, record as record_trailers,
};

pub(crate) fn mailsplit(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    split::run(Some(&ctx.repo), &ctx.cwd, ctx.out, args)
}
pub(crate) fn split_standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    split::run(None, &ctx.cwd, ctx.out, args)
}

use crate::{Context, ExitStatus, Standalone};
use fori_core::Result;
use std::ffi::OsString;

pub(crate) fn interpret(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    trailers::run(Some(&ctx.repo), &ctx.repo.config, &ctx.cwd, ctx.out, args)
}
pub(crate) fn interpret_standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    trailers::run(None, &ctx.config, &ctx.cwd, ctx.out, args)
}
