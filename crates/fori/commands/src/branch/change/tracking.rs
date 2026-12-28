use crate::{Context, ExitStatus, config, refs::branch_name, revision, transfer::refspec::Spec};
use fori_core::{Error, HashKind, Result};
use fori_refs::{RefName, RefStore};
use fori_repo::Config;

#[derive(Default, Copy, Clone, PartialEq)]
pub(crate) enum Mode {
    #[default]
    Auto,
    None,
    Direct,
    Inherit,
    Always,
    Remote,
    Simple,
}

impl Mode {
    fn configured(self, config: &Config) -> Result<Self> {
        if self != Self::Auto {
            return Ok(self);
        }
        let key = "branch.autosetupmerge";
        Ok(match config.get(key) {
            Some(b"always") => Self::Always,
            Some(b"inherit") => Self::Inherit,
            Some(b"simple") => Self::Simple,
            _ if config.boolean(key, true)? => Self::Remote,
            _ => Self::None,
        })
    }
}

pub(crate) struct Tracking {
    remote: Vec<u8>,
    merge: Vec<u8>,
    rebase: bool,
    inherited: bool,
}

fn field<'a>(config: &'a Config, name: &[u8], suffix: &[u8]) -> Option<&'a [u8]> {
    let wanted = [b"branch.".as_slice(), name, suffix].concat();
    config.entries().rev().find(|(_, key, _)| *key == wanted)?.2
}

fn mappings<'a>(config: &'a Config, remote: Option<&[u8]>, name: &[u8]) -> Result<Option<(&'a [u8], Vec<u8>)>> {
    let mut found = None;
    for (_, key, value) in config.entries() {
        let Some(owner) = key.strip_prefix(b"remote.").and_then(|k| k.strip_suffix(b".fetch")) else { continue };
        if remote.is_some_and(|r| r != owner) {
            continue;
        }
        let spec = Spec::fetch(value.ok_or_else(|| Error::invalid("empty remote fetch refspec"))?)?;
        let Some(dst) = spec.destination else { continue };
        let spec =
            if remote.is_none() { Spec { source: dst, destination: Some(spec.source), mode: spec.mode } } else { spec };
        if !spec.matches(name) {
            continue;
        }
        let mut expanded = Vec::new();
        spec.expand(name, &mut expanded)?;
        if found.is_some_and(|(previous, _): (&[u8], Vec<u8>)| previous != owner) {
            return Err(Error::invalid("ambiguous tracking information"));
        }
        found = Some((owner, expanded));
    }
    Ok(found)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    name: &[u8],
    start: &[u8],
    requested: Mode,
) -> Result<Option<Tracking>> {
    let config = &ctx.repo.config;
    let mode = requested.configured(config)?;
    if mode == Mode::None {
        return Ok(None);
    }
    let invalid = || {
        Error::invalid(format!(
            "cannot set up tracking information; starting point '{}' is not a branch",
            String::from_utf8_lossy(start)
        ))
    };
    let Some(full) = revision::resolve::<H>(ctx, start)?.name else {
        return if matches!(requested, Mode::Direct | Mode::Inherit) { Err(invalid()) } else { Ok(None) };
    };
    let local = full.strip_prefix(b"refs/heads/");
    let (remote, merge) = if mode == Mode::Inherit {
        let Some(branch) = local else { return Ok(None) };
        let Some(remote) = field(config, branch, b".remote") else { return Ok(None) };
        let Some(merge) = field(config, branch, b".merge") else { return Ok(None) };
        (remote, merge.to_vec())
    } else if let Some((remote, merge)) = mappings(config, None, &full)? {
        if mode == Mode::Simple && merge.strip_prefix(b"refs/heads/") != Some(name) {
            return Ok(None);
        }
        (remote, merge)
    } else if local.is_some() && matches!(mode, Mode::Direct | Mode::Always) {
        (b".".as_slice(), full)
    } else if mode == Mode::Direct {
        return Err(invalid());
    } else {
        return Ok(None);
    };
    if remote == b"." && merge.strip_prefix(b"refs/heads/") == Some(name) {
        eprintln!("warning: not setting branch '{}' as its own upstream", String::from_utf8_lossy(name));
        return Ok(None);
    }
    let rebase = match config.get("branch.autosetuprebase") {
        None | Some(b"never") => false,
        Some(b"always") => true,
        Some(b"local") => remote == b".",
        Some(b"remote") => remote != b".",
        _ => return Err(Error::invalid("invalid branch.autosetuprebase value")),
    };
    Ok(Some(Tracking { remote: remote.to_vec(), merge, rebase, inherited: mode == Mode::Inherit }))
}

impl Tracking {
    pub(crate) fn install(self, ctx: &mut Context<'_>, name: &[u8], quiet: bool) -> Result<()> {
        let key = |suffix: &[u8]| [b"branch.".as_slice(), name, suffix].concat();
        config::set_local(ctx, &key(b".remote"), Some(&self.remote))?;
        config::set_local(ctx, &key(b".merge"), None)?;
        config::set_local(ctx, &key(b".merge"), Some(&self.merge))?;
        if self.rebase {
            config::set_local(ctx, &key(b".rebase"), Some(b"true"))?;
        }
        if !quiet {
            let mut msg = [b"branch '".as_slice(), name, b"' set up to track '"].concat();
            if self.remote != b"." || self.inherited {
                msg.extend_from_slice(&self.remote);
                msg.push(b'/');
            }
            msg.extend_from_slice(self.merge.strip_prefix(b"refs/heads/").unwrap_or(&self.merge));
            msg.extend_from_slice(if self.rebase { b"' by rebasing." } else { b"'." });
            ctx.line(&msg)?;
        }
        Ok(())
    }
}

pub(super) fn update<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    opts: &super::Options<'_>,
) -> Result<ExitStatus> {
    if opts.names.len() > 1 || opts.delete || opts.force || opts.track != Mode::Auto {
        return Ok(ExitStatus::Usage);
    }
    let full = match opts.names.first() {
        Some(short) => branch_name(ctx, short)?,
        None => store.resolve(RefName::new(b"HEAD")?)?.name,
    };
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| {
        Error::invalid("could not set upstream of HEAD to a branch when it does not point to any branch")
    })?;
    if store.read(RefName::new(&full)?)?.is_none() {
        return Err(Error::invalid("branch does not exist"));
    }
    if let Some(target) = opts.upstream {
        if let Some(plan) = plan::<H>(ctx, short, target, Mode::Direct)? {
            plan.install(ctx, short, opts.quiet)?;
        }
    } else {
        if field(&ctx.repo.config, short, b".merge").is_none() {
            return Err(Error::invalid("no upstream configured for branch"));
        }
        for suffix in [b".remote".as_slice(), b".merge"] {
            config::set_local(ctx, &[b"branch.".as_slice(), short, suffix].concat(), None)?;
        }
    }
    Ok(ExitStatus::Success)
}

pub(super) fn upstream<H: HashKind>(
    config: &Config,
    store: &dyn RefStore<H>,
    name: &[u8],
) -> Result<Option<fori_core::Id<H>>> {
    let Some(merge) = field(config, name, b".merge") else { return Ok(None) };
    let remote = field(config, name, b".remote").unwrap_or(b"origin");
    let target = if remote == b"." {
        merge.to_vec()
    } else if let Some((_, target)) = mappings(config, Some(remote), merge)? {
        target
    } else {
        return Ok(None);
    };
    Ok(store.resolve(RefName::new(&target)?)?.id)
}
