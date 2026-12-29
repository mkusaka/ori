//! Check both names against the sparse definition even if a skipped file
//! has reappeared or its destination is not yet tracked.
use super::{Context, ExitStatus, HashKind, Result, Snapshot, work_path};
use crate::{output_error, sparse_checkout::Rules};
use rustix::fs::{self, AtFlags, FileType};
use std::io::Write;

pub(super) fn check<H: HashKind>(
    ctx: &Context<'_>,
    from: &[u8],
    to: &[u8],
    keep_going: bool,
) -> Result<Option<ExitStatus>> {
    let Some(rules) = Rules::open(ctx)? else { return Ok(None) };
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if base.index.extension(b"sdir").is_some() || base.index.conflicts().next().is_some() {
        return Err(fori_core::Error::unsupported("move with sparse or unmerged index"));
    }
    let mut dest = to.to_vec();
    let directory = to.is_empty()
        || work_path::parent(ctx.root()?, to).is_ok_and(|p| {
            fs::statat(&p.dir, p.leaf, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Directory)
        })
        || !base.index.directory(to).is_empty();
    if directory {
        if !dest.is_empty() {
            dest.push(b'/');
        }
        dest.extend_from_slice(from.rsplit(|&b| b == b'/').next().unwrap_or_default());
    }
    let mut rejected = Vec::new();
    let mut consider = |path: &[u8]| {
        if !rules.includes(path) {
            rejected.extend_from_slice(path);
            rejected.push(b'\n');
        }
    };
    if base.index.cursor().get(from, 0)?.is_some() {
        consider(from);
        consider(&dest);
    } else {
        let len = dest.len();
        for pos in base.index.directory(from) {
            let slot = base.index.slot(pos).ok_or_else(|| fori_core::Error::corrupt("missing move source"))?;
            let entry = base.index.entry(slot)?;
            let Some(suffix) = entry.path.strip_prefix(from).filter(|s| s.starts_with(b"/")) else { continue };
            dest.truncate(len);
            dest.extend_from_slice(suffix);
            consider(entry.path);
            consider(&dest);
        }
    }
    if rejected.is_empty() {
        return Ok(None);
    }
    let advice = ctx.repo.config.boolean("advice.updatesparsepath", true)?;
    let mut err = std::io::stderr().lock();
    writeln!(err, "The following paths and/or pathspecs matched paths that exist\noutside of your sparse-checkout definition, so will not be\nupdated in the index:").map_err(output_error)?;
    err.write_all(&rejected).map_err(output_error)?;
    if advice {
        writeln!(err, "hint: If you intend to update such entries, try one of the following:\nhint: * Use the --sparse option.\nhint: * Disable or modify the sparsity rules.\nhint: Disable this message with \"git config set --global advice.updateSparsePath false\"").map_err(output_error)?;
    }
    Ok(Some(if keep_going { ExitStatus::Success } else { ExitStatus::Failure }))
}
