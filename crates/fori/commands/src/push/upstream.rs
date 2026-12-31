//! Branch setup follows the submitted ref, not proc-receive's tracking destinations.
use super::{Context, Decision, Error, HashKind, Options, Result, Row};
use crate::config::{
    self,
    LocalPair::{Append, Check, Single},
};

/// Git reads each declaration before parsing options, including superseded values.
pub(super) fn defaults<'a, H: HashKind>(
    config: &'a fori_repo::Config,
    base: &std::path::Path,
    plumbing: bool,
) -> Result<Options<'a, H>> {
    use super::{Recursion, config::boolean};
    let mut opts = Options { plumbing, no_verify: plumbing, thin: !plumbing, ..Options::default() };
    for (index, entry @ (source, key, value)) in config.entries().enumerate() {
        crate::validate_advice_entry(config, base, index, entry, false)?;
        super::config::check_branch_default(source, key, value)?;
        let invalid = |message: &str| {
            let key = String::from_utf8_lossy(key);
            eprintln!("error: {message} for '{key}'");
            let origin = if source.scope == fori_repo::Scope::Command { "command-line config" } else { "config" };
            Error::invalid(format!("unable to parse '{key}' from {origin}"))
        };
        match key {
            b"push.gpgsign" => {
                let policy = super::signing(value).map_err(|_| invalid("invalid value"))?;
                // send-pack validates this setting but takes its final policy from the CLI.
                if !plumbing {
                    opts.signed = policy;
                }
            }
            _ if plumbing => (),
            b"color.push" => crate::validate_colour_bool(key, value)?,
            b"color.push.error" | b"color.push.reset" => crate::validate_colour_slot(config, base, index, entry)?,
            b"branch.autosetuprebase" => opts.rebase = matches!(value, Some(b"remote" | b"always")),
            // Git only sets AUTO_UPSTREAM, never clears it.
            b"push.autosetupremote" => opts.auto |= boolean(key, value)?,
            b"push.followtags" => opts.follow_tags = boolean(key, value)?,
            b"push.useforceifincludes" => opts.includes = boolean(key, value)?,
            b"push.recursesubmodules" => opts.recursion = super::children::parse("push.recursesubmodules", value)?,
            b"submodule.recurse" => {
                opts.recursion = if boolean(key, value)? { Recursion::Demand } else { Recursion::No };
            }
            b"push.pushoption" => match value {
                Some(b"") => opts.push_options.clear(),
                Some(value) => opts.push_options.push(value),
                None => return Err(invalid("missing value")),
            },
            _ => (),
        }
    }
    if !plumbing {
        opts.errors = crate::colour::Palette::stderr(
            config,
            config.raw("color.push"),
            [("error", "color.push.error"), ("reset", "color.push.reset")],
            false,
        )?;
    }
    Ok(opts)
}

#[test]
fn ordered_defaults_keep_plumbing_separate() -> Result<()> {
    use super::{Recursion, Signing};
    use fori_core::Sha1;
    use fori_repo::{Config, Scope, Source};
    let mut config = Config::default();
    config.parse(
        Source { scope: Scope::Local, file: None },
        b"[push]\nautoSetupRemote\nfollowTags\ngpgSign = if-asked\npushOption = old\nrecurseSubmodules = only\n",
    )?;
    config.parse(
        Source { scope: Scope::Command, file: None },
        b"[submodule]\nrecurse\n[push]\nautoSetupRemote = false\nfollowTags = false\nuseForceIfIncludes\n\
          pushOption =\npushOption = new\n[branch]\nautoSetupRebase = remote\n",
    )?;
    let base = std::path::Path::new(".");
    let push = defaults::<Sha1>(&config, base, false)?;
    assert!(push.auto && !push.follow_tags && push.includes && push.rebase);
    assert!(push.recursion == Recursion::Demand && push.signed == Signing::IfAsked);
    assert_eq!(push.push_options, [b"new"]);
    let send = defaults::<Sha1>(&config, base, true)?;
    assert!(!send.auto && !send.follow_tags && !send.includes && send.push_options.is_empty());
    assert!(send.recursion == Recursion::No && send.signed == Signing::Off);
    Ok(())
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

pub(super) fn missing_destination() -> Error {
    // Git builtin/push.c: no implicit remote could be selected.
    Error::invalid(
        "No configured push destination.
Either specify the URL from the command-line or configure a remote repository using

    git remote add <name> <url>

and then push using the remote name

    git push <name>

To push to multiple remotes at once, configure a remote group using

    git config remotes.<groupname> \"<remote1> <remote2>\"

and then push using the group name

    git push <groupname>
",
    )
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
            if opts.rebase {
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
            let end = if opts.rebase { b"' by rebasing.\n".as_slice() } else { b"'.\n" };
            out.extend_from_slice(
                &[b"branch '".as_slice(), branch, b"' set up to track '", remote, b"/", target, end].concat(),
            );
        }
    }
    Ok(())
}
