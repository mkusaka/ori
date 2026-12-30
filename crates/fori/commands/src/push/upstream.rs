//! Branch setup follows the submitted ref, not proc-receive's tracking destinations.
use super::{Context, Decision, Error, HashKind, Options, Result, Row};
use crate::config::{
    self,
    LocalPair::{Append, Check, Single},
};

#[derive(Default)]
pub(super) struct Defaults {
    pub auto: bool,
    pub rebase: bool,
    pub follow_tags: bool,
    pub includes: bool,
}

/// Git validates each occurrence, even with an explicit refspec or a later override.
pub(super) fn defaults(config: &fori_repo::Config, plumbing: bool) -> Result<Defaults> {
    let mut result = Defaults::default();
    for (_, key, value) in config.entries() {
        match key {
            b"push.default" => match value {
                Some(b"current" | b"simple" | b"upstream" | b"tracking" | b"nothing" | b"matching") => (),
                None => return Err(Error::invalid("missing value for 'push.default'")),
                _ => return Err(Error::invalid("malformed value for push.default")),
            },
            b"branch.autosetupmerge" if !matches!(value, Some(b"always" | b"inherit" | b"simple")) => {
                fori_repo::config_boolean(value)?;
            }
            b"branch.autosetuprebase" => {
                result.rebase = match value {
                    Some(b"never" | b"local") => false,
                    Some(b"remote" | b"always") => true,
                    None => return Err(Error::invalid("missing value for 'branch.autosetuprebase'")),
                    _ => return Err(Error::invalid("malformed value for branch.autosetuprebase")),
                };
            }
            // Unlike the other two flags, Git only sets AUTO_UPSTREAM, never clears it.
            b"push.autosetupremote" if !plumbing => result.auto |= fori_repo::config_boolean(value)?,
            b"push.followtags" if !plumbing => result.follow_tags = fori_repo::config_boolean(value)?,
            b"push.useforceifincludes" if !plumbing => result.includes = fori_repo::config_boolean(value)?,
            _ => (),
        }
    }
    Ok(result)
}

/// Compare names, not resolved URLs. With multiple remotes the fallback is
/// still called origin, even if there is no remote configured by that name.
pub(super) fn same_remote(config: &fori_repo::Config, branch: &[u8], destination: &[u8]) -> bool {
    if let Some(Some(name)) = config.branch_values(branch, b".remote").next_back() {
        return name == destination;
    }
    // Looking up an explicit destination also registers it as a remote.
    destination == b"origin" || crate::transfer::config::ordered_names(config).all(|name| name == destination)
}

pub(super) fn check_destination(config: &fori_repo::Config, name: &[u8]) -> Result<()> {
    // A direct local path is recorded verbatim, not its rewritten URL. Never
    // persist an anonymous network address, credential or helper command.
    if crate::transfer::config::ordered_names(config).any(|remote| remote == name) {
        return Ok(());
    }
    use fori_net::endpoint::Endpoint;
    if !name.iter().any(u8::is_ascii_control)
        && match Endpoint::parse_user(name)? {
            Endpoint::Local(_) => true,
            Endpoint::File(_) => name.starts_with(b"file:///"),
            _ => false,
        }
    {
        return Ok(());
    }
    Err(Error::unsupported("setting upstream for an anonymous network destination"))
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
    opts: &Options<'_, impl HashKind>,
    remote: &[u8],
    branches: &[(&[u8], &[u8])],
    rebase: bool,
    auto_setup: bool,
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
        if auto_setup {
            changes.extend([Check(b"push.autosetupremote"), Check(b"push.default")]);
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
