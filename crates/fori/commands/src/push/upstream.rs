//! Branch setup follows the submitted ref, not proc-receive's tracking destinations.
use super::{Context, Decision, Error, HashKind, Options, Result, Row};
use crate::config::{self, Matcher, Outcome, Request};
use std::collections::HashSet;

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
    out: &mut Vec<u8>,
) -> Result<()> {
    if branches.is_empty() {
        return Ok(());
    }
    let mut existing = HashSet::new();
    if !opts.dry && !opts.multiple {
        for (source, key, _) in ctx.repo.config.entries() {
            if source.scope == fori_repo::Scope::Local
                && let Some(key) = key.strip_prefix(b"branch.")
                && let Some(at) = key.iter().rposition(|&b| b == b'.')
            {
                existing.insert(&key[..at]);
            }
        }
    }
    for &(branch, target) in branches {
        if opts.dry {
            if !opts.quiet {
                out.extend_from_slice(
                    &[b"Would set upstream of '".as_slice(), branch, b"' to '", target, b"' of '", remote, b"'\n"]
                        .concat(),
                );
            }
            continue;
        }
        let section = [b"branch.".as_slice(), branch].concat();
        let merge = [b"refs/heads/".as_slice(), target].concat();
        // The first setup is one locked edit. A hook or competing writer may
        // have created the section since discovery. Never replace it on conflict.
        if !opts.multiple && existing.insert(branch) {
            let fields: &[(&[u8], &[Vec<u8>])] =
                &[(b"remote", &[remote.to_vec()]), (b"merge", &[merge]), (b"rebase", &[b"true".to_vec()])];
            let fields = if rebase { fields } else { &fields[..2] };
            config::edit_local(ctx, Request::AddSection { name: &section, fields })?;
        } else {
            // Multiple destinations can already have written this branch in this process.
            let key = |suffix: &[u8]| [section.as_slice(), suffix].concat();
            let set = |key: &[u8], value: &[u8], merge: bool| -> Result<()> {
                let pair =
                    |append| Request::Pair { key, value: Some(value), matcher: Matcher::Any, all: false, append };
                if config::edit_local(ctx, pair(false))? == Outcome::Multiple {
                    eprintln!("warning: {} has multiple values", String::from_utf8_lossy(key));
                    // Git branch.c appends the new merge even if the old list could not be unset.
                    if merge {
                        config::edit_local(ctx, pair(true))?;
                    }
                }
                Ok(())
            };
            set(&key(b".remote"), remote, false)?;
            set(&key(b".merge"), &merge, true)?;
            if rebase {
                set(&key(b".rebase"), b"true", false)?;
            }
        }
        if !opts.quiet {
            let end = if rebase { b"' by rebasing.\n".as_slice() } else { b"'.\n" };
            out.extend_from_slice(
                &[b"branch '".as_slice(), branch, b"' set up to track '", remote, b"/", target, end].concat(),
            );
        }
    }
    Ok(())
}
