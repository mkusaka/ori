//! All child gitfiles and core.worktree entries are relative. Publish the
//! private root after checkout or a retryable child reference failure.
use super::{Error, ExitStatus, Request, Result, Source};
use crate::effects::claim::Claimed;
use fori_core::HashKind;
use std::io::Write;

pub(super) fn create<H: HashKind>(mut request: Request<'_>, peer: Source, out: &mut dyn Write) -> Result<ExitStatus> {
    if request.opts.active.is_empty() || request.opts.init.bare || request.opts.no_checkout {
        let destination = request.dest.clone();
        return super::create::<H>(request, peer, out, &destination, || Ok(()));
    }
    if request.opts.init.separate.is_some() || request.dest.exists() {
        return Err(Error::unsupported("recursive clone with separate gitdir or existing destination"));
    }
    let parent = request
        .dest
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| Error::unsupported("recursive clone into missing parent directory"))?;
    let private = Claimed::create(parent)?;
    let staging = private.checkout()?;
    let destination = std::mem::replace(&mut request.dest, staging.path().to_owned());
    let mut output = Vec::new();
    let status = super::create::<H>(request, peer, &mut output, &destination, || staging.publish(&destination))?;
    if status == ExitStatus::Success {
        out.write_all(&output).map_err(crate::output_error)?;
    }
    Ok(status)
}
