//! All child gitfiles and core.worktree entries are relative. Publish the
//! private root after checkout, including hook and retryable child failures.
use super::{Error, ExitStatus, Request, Result, Source};
use crate::effects::claim::Claimed;
use fori_core::HashKind;
use std::{cell::Cell, io::Write};

pub(super) fn create<H: HashKind>(mut request: Request<'_>, peer: Source, out: &mut dyn Write) -> Result<ExitStatus> {
    let disputed = Cell::new(false);
    if request.opts.active.is_empty() || request.opts.init.bare || request.opts.no_checkout {
        let destination = request.dest.clone();
        return super::create::<H>(request, peer, out, &destination, &disputed);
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
    let mut output = Vec::new();
    let result = (|| {
        let mut staging = private.checkout()?;
        let destination = std::mem::replace(&mut request.dest, staging.path().to_owned());
        let result = super::create::<H>(request, peer, &mut output, &destination, &disputed);
        if disputed.get() {
            eprintln!("warning: retaining disputed clone at '{}'", staging.path().display());
            staging.retain();
            return result;
        }
        // Unsupported plans and interrupted operations still discard private state.
        let status = result?;
        if matches!(status, ExitStatus::Code(_)) {
            // A failing post-checkout hook can leave recovery files of its own.
            let published = staging.move_to(&destination);
            if published.is_err() {
                eprintln!("warning: retaining failed checkout at '{}'", staging.path().display());
            }
            staging.retain();
            published?;
        } else {
            staging.publish(&destination)?;
        }
        Ok(status)
    })();
    // Never sweep a retained checkout, a substituted directory or a peer sibling.
    private.release_container();
    let status = result?;
    if status == ExitStatus::Success {
        out.write_all(&output).map_err(crate::output_error)?;
    }
    Ok(status)
}
