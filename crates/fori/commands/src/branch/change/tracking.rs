use crate::{Context, ExitStatus, config, revision, transfer::refspec::Spec};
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
    config.branch_values(name, suffix).next_back()?
}

pub(super) fn mappings<'a>(
    config: &'a Config,
    remote: Option<&[u8]>,
    name: &[u8],
) -> Result<Option<(&'a [u8], Vec<u8>)>> {
    let mut found: Option<(&[u8], Vec<u8>)> = None;
    let mut ambiguous = Vec::new();
    for (owner, value) in config.remote_fields(b".fetch") {
        if remote.is_some_and(|r| r != owner) {
            continue;
        }
        let spec = Spec::fetch(value.ok_or_else(|| Error::invalid("empty remote fetch refspec"))?)?;
        let Some(dst) = spec.destination else { continue };
        let spec =
            if remote.is_none() { Spec { source: dst, destination: Some(spec.source), mode: spec.mode } } else { spec };
        let Some(expanded) = spec.mapped(name)? else { continue };
        if let Some((previous, _)) = &found
            && *previous != owner
        {
            if ambiguous.is_empty() {
                ambiguous.push(*previous);
            }
            if !ambiguous.contains(&owner) {
                ambiguous.push(owner);
            }
        }
        found = Some((owner, expanded));
    }
    if !ambiguous.is_empty() {
        let name = String::from_utf8_lossy(name);
        let mut msg = format!("not tracking: ambiguous information for ref '{name}'");
        if config.boolean("advice.ambiguousfetchrefspec", true)? {
            msg.push_str(&format!("\nhint: There are multiple remotes whose fetch refspecs map to the remote\nhint: tracking ref '{name}':"));
            for owner in ambiguous {
                msg.push_str("\nhint:   ");
                msg.push_str(&String::from_utf8_lossy(owner));
            }
            msg.push_str(concat!(
                "\nhint:\nhint: This is typically a configuration error.\nhint:\n",
                "hint: To support setting up tracking branches, ensure that\n",
                "hint: different remotes' fetch refspecs map into different\n",
                "hint: tracking namespaces."
            ));
        }
        return Err(Error::invalid(msg));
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
    let full = revision::resolve::<H>(ctx, start)?.name;
    resolved(config, name, start, requested, full.as_deref())
}

pub(super) fn resolved(
    config: &Config,
    name: &[u8],
    start: &[u8],
    requested: Mode,
    full: Option<&[u8]>,
) -> Result<Option<Tracking>> {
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
    let Some(full) = full else {
        return if matches!(requested, Mode::Direct | Mode::Inherit) { Err(invalid()) } else { Ok(None) };
    };
    let local = full.strip_prefix(b"refs/heads/");
    let (remote, merge) = if mode == Mode::Inherit {
        let Some(branch) = local else { return Ok(None) };
        let Some(remote) = field(config, branch, b".remote") else { return Ok(None) };
        let Some(merge) = field(config, branch, b".merge") else { return Ok(None) };
        (remote, merge.to_vec())
    } else if let Some((remote, merge)) = mappings(config, None, full)? {
        if mode == Mode::Simple && merge.strip_prefix(b"refs/heads/") != Some(name) {
            return Ok(None);
        }
        (remote, merge)
    } else if local.is_some() && matches!(mode, Mode::Direct | Mode::Always) {
        (b".".as_slice(), full.to_vec())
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

fn locked(ctx: &Context<'_>) {
    let path = ctx.repo.layout.common_dir.join("config");
    eprintln!(
        "error: could not lock config file {}: File exists",
        path.strip_prefix(&ctx.cwd).unwrap_or(&path).display()
    );
}

impl Tracking {
    pub(crate) fn install_branch(self, ctx: &mut Context<'_>, name: &[u8], quiet: bool) -> Result<ExitStatus> {
        let branch = self.merge.strip_prefix(b"refs/heads/").unwrap_or(&self.merge);
        let upstream =
            if self.remote == b"." { branch.to_vec() } else { [self.remote.as_slice(), b"/", branch].concat() };
        match self.install(ctx, name, quiet) {
            Ok(()) => Ok(ExitStatus::Success),
            Err(e) if matches!(e.reason(), fori_core::Reason::Locked(_)) => {
                locked(ctx);
                eprintln!("error: unable to write upstream branch configuration");
                eprintln!(
                    "hint:\nhint: After fixing the error cause you may try to fix up\nhint: the remote tracking information by invoking:\nhint:   git branch --set-upstream-to={}",
                    String::from_utf8_lossy(&upstream)
                );
                Ok(ExitStatus::Failure)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn install(self, ctx: &mut Context<'_>, name: &[u8], quiet: bool) -> Result<()> {
        let key = |suffix: &[u8]| [b"branch.".as_slice(), name, suffix].concat();
        let remote = key(b".remote");
        let merge = key(b".merge");
        let rebase = key(b".rebase");
        use config::LocalPair::{Append, Single};
        // Git warns on a multivalued merge key, then appends the new upstream.
        let mut changes = vec![Single(&remote, Some(&self.remote)), Single(&merge, None), Append(&merge, &self.merge)];
        if self.rebase {
            changes.push(Single(&rebase, Some(b"true")));
        }
        config::set_local_checked(ctx, &changes)?;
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
    if opts.names.len() > 1 {
        return Err(Error::invalid(if opts.unset {
            "too many arguments to unset upstream"
        } else {
            "too many arguments to set new upstream"
        }));
    }
    if opts.delete || opts.force || opts.track != Mode::Auto {
        return Ok(ExitStatus::Usage);
    }
    let full = match opts.names.first() {
        Some(short) => super::local_name(ctx, store, short)?,
        None => store.resolve(RefName::new(b"HEAD")?)?.name,
    };
    let short = full.strip_prefix(b"refs/heads/").ok_or_else(|| {
        let operation = opts.upstream.map_or_else(
            || "unset upstream of HEAD".to_owned(),
            |target| format!("set upstream of HEAD to {}", String::from_utf8_lossy(target)),
        );
        Error::invalid(format!("could not {operation} when it does not point to any branch"))
    })?;
    if let Some(target) = opts.upstream {
        let advice = ctx.repo.config.boolean("advice.setupstreamfailure", true)?;
        if store.read(RefName::new(&full)?)?.is_none() {
            if opts.names.is_empty() || super::in_use(ctx, store, &full)?.is_some() {
                return Err(Error::invalid(format!("no commit on branch '{}' yet", String::from_utf8_lossy(short))));
            }
            let remote = [b"refs/remotes/".as_slice(), target, b"/", short].concat();
            if let Ok(remote) = RefName::new(&remote)
                && store.read(remote)?.is_some()
            {
                let mut message = "--set-upstream-to takes a single <remote>/<branch> argument".to_owned();
                if advice {
                    message.push_str(&format!("\nhint: Did you mean to use: git branch --set-upstream-to={}/{}?\nhint: Disable this message with \"git config set --global advice.setUpstreamFailure false\"", String::from_utf8_lossy(target), String::from_utf8_lossy(short)));
                }
                return Err(Error::invalid(message));
            }
            return Err(Error::invalid(format!("branch '{}' does not exist", String::from_utf8_lossy(short))));
        }
        let planned = plan::<H>(ctx, short, target, Mode::Direct).map_err(|e| {
            if !matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision") { return e; }
            let mut message = format!("the requested upstream branch '{}' does not exist", String::from_utf8_lossy(target));
            if advice {
                message.push_str(concat!("\nhint:\nhint: If you are planning on basing your work on an upstream\n",
                    "hint: branch that already exists at the remote, you may need to\nhint: run \"git fetch\" to retrieve it.\nhint:\n",
                    "hint: If you are planning to push out a new local branch that\nhint: will track its remote counterpart, you may want to use\n",
                    "hint: \"git push -u\" to set the upstream config as you push.\nhint: Disable this message with \"git config set --global advice.setUpstreamFailure false\""));
            }
            Error::invalid(message)
        })?;
        if let Some(plan) = planned {
            return plan.install_branch(ctx, short, opts.quiet);
        }
    } else {
        if field(&ctx.repo.config, short, b".merge").is_none() {
            return Err(Error::invalid(format!(
                "branch '{}' has no upstream information",
                String::from_utf8_lossy(short)
            )));
        }
        let remote = [b"branch.".as_slice(), short, b".remote"].concat();
        let merge = [b"branch.".as_slice(), short, b".merge"].concat();
        use config::LocalPair::ReplaceAll;
        config::set_local_checked(ctx, &[ReplaceAll(&remote, None), ReplaceAll(&merge, None)]).map_err(|e| {
            if matches!(e.reason(), fori_core::Reason::Locked(_)) {
                locked(ctx);
                Error::invalid(format!("could not unset '{}'", String::from_utf8_lossy(&remote)))
            } else {
                e
            }
        })?;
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
