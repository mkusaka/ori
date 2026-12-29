//! Branch setup follows the submitted ref, not proc-receive's tracking destinations.
use super::{Context, Decision, Error, HashKind, Options, Result, Row};
use crate::config::{
    self,
    LocalPair::{Append, Check, Single},
};

pub(super) fn rebase(config: &fori_repo::Config) -> Result<bool> {
    // An explicit push destination counts as a remote, even when it is a local path.
    let mut enabled = false;
    for value in config.all("branch.autosetuprebase") {
        enabled = match value {
            Some(b"never" | b"local") => false,
            Some(b"remote" | b"always") => true,
            None => return Err(Error::invalid("missing value for 'branch.autosetuprebase'")),
            _ => return Err(Error::invalid("malformed value for branch.autosetuprebase")),
        };
    }
    Ok(enabled)
}

pub(super) fn branches<'a, H: HashKind>(
    rows: &[Row<'a, H>],
    head: &'a [u8],
    plan: &'a super::Plan<H>,
) -> Vec<(&'a [u8], &'a [u8])> {
    rows.iter()
        .filter_map(|row| {
            if row.refusal.is_some() || matches!(row.decision, Decision::Reject(_)) || row.change.new.is_null() {
                return None;
            }
            let local = if row.source == b"HEAD" {
                head
            } else {
                plan.symbolic.get(row.source).map_or(row.source, Vec::as_slice)
            };
            Some((local.strip_prefix(b"refs/heads/")?, row.change.name.strip_prefix(b"refs/heads/")?))
        })
        .collect()
}

pub(super) fn install(
    ctx: &Context<'_>,
    opts: &Options<'_>,
    remote: &[u8],
    branches: &[(&[u8], &[u8])],
    rebase: bool,
    receipts: &mut super::Receipts,
) -> Result<()> {
    if branches.is_empty() {
        return Ok(());
    }
    if !opts.dry {
        // Validate the entire accepted set before publishing any branch for this destination.
        let keys: Vec<_> = branches
            .iter()
            .map(|&(branch, target)| {
                let key = |suffix: &[u8]| [b"branch.".as_slice(), branch, suffix].concat();
                (key(b".remote"), key(b".merge"), key(b".rebase"), [b"refs/heads/".as_slice(), target].concat())
            })
            .collect();
        let mut changes = vec![Check(b"branch.autosetuprebase")];
        if !opts.set_upstream {
            changes.push(Check(b"push.autosetupremote"));
        }
        for (origin, merge, mode, target) in &keys {
            // Git branch.c still appends after an unset warns about multiple values.
            changes.extend([Single(origin, Some(remote)), Single(merge, None), Append(merge, target)]);
            if rebase {
                changes.push(Single(mode, Some(b"true")));
            }
        }
        if opts.multiple {
            receipts.upstream.publish(ctx, &changes)?;
        } else {
            config::set_local_checked(ctx, &changes)?;
        }
    }
    if opts.quiet {
        return Ok(());
    }
    let out = &mut receipts.output;
    for &(branch, target) in branches {
        if opts.dry {
            out.extend_from_slice(
                &[b"Would set upstream of '".as_slice(), branch, b"' to '", target, b"' of '", remote, b"'\n"].concat(),
            );
        } else {
            let end = if rebase { b"' by rebasing.\n".as_slice() } else { b"'.\n" };
            out.extend_from_slice(
                &[b"branch '".as_slice(), branch, b"' set up to track '", remote, b"/", target, end].concat(),
            );
        }
    }
    Ok(())
}
